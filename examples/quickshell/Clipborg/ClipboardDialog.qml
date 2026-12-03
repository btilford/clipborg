import QtQuick
import QtQuick.Controls
import Quickshell
import Quickshell.Io
import Quickshell.Wayland
import "command.js" as Cmd
import "shell.js" as Shell
import "preview.js" as Preview

// Clipboard-history dialog for the clipborg daemon: a fullscreen wlr-layershell
// overlay talking the clipborg IPC protocol over $XDG_RUNTIME_DIR/clipborg.sock.
// Search + flat/tree list + preview pane + actions + llm prompts + pin + delete +
// bulk delete — feature parity with `clipborg tui`.
//
// Drop-in usage (see ../README.md): put this module on QML_IMPORT_PATH and
// instantiate it from your shell, driving `shown` from your own state and
// closing on `closeRequested`:
//
//     ClipboardDialog {
//         shown: Clipboard.shown                        // your singleton
//         onCloseRequested: Clipboard.close()
//         targetScreen: Hyprland.focusedMonitor?.screen // optional
//         theme: Theme                                  // optional, see Theme.qml
//     }
//
// Compositor-agnostic: nothing here imports Quickshell.Hyprland. On multi-monitor
// setups pass `targetScreen` (any Quickshell screen object); null = default screen.
PanelWindow {
    id: root

    // ---- host-supplied interface ----
    /// Drive this from the host's own show/hide state.
    property bool shown: false
    /// Emitted whenever the dialog wants to go away (Escape, click-away, action taken).
    /// The dialog does not hide itself — the host owns `shown`.
    signal closeRequested
    /// Monitor to place the overlay on. Null = the compositor's default screen.
    property var targetScreen: null
    /// Design tokens. Defaults to the bundled Theme singleton; pass any object
    /// exposing the same keys (bg, surface, surfaceOpacity, fg, subtext, accent,
    /// radius, pad, fontSize, fontUi, fontMono, animMed) to restyle.
    property var theme: Theme
    /// App icon for the header wordmark, rendered immediately left of the name.
    /// Defaults to clipborg's icon from the icon theme (`assets/icons/install.sh`), shown
    /// only when installed. Set null for the wordmark alone, or pass any component.
    property Component brandIcon: defaultBrandIcon
    /// Optional decoration hooks — each is instantiated with `anchors.fill`
    /// inside the relevant item. Left null, the dialog renders undecorated.
    property Component boxEffect: null      // inside the dialog frame (`boxItem`)
    property Component boxUnderlay: null    // below the frame (reflections etc.)
    property Component highlightEffect: null // behind the selected row
    /// The dialog frame, exposed so a `boxUnderlay` can bind to it as a source item.
    readonly property alias boxItem: box

    visible: root.shown
    color: "transparent"
    screen: root.targetScreen

    WlrLayershell.layer: WlrLayer.Overlay
    // Exclusive, matching the other overlays (Session/Keymap/Launcher). Two earlier live tests
    // hung the whole session needing killall/logout. Real root cause (found the hard way): a
    // `property var data` below shadowed Item's built-in `data` default property, corrupting the
    // window's content tree so the layer surface never gained keyboard activation — Window.active
    // stayed false, every key (incl. Escape) was dropped, and the Exclusive grab held the physical
    // keyboard with nothing able to release it = system-wide lockout. Fixed by renaming that
    // property to clipData; the window now activates and `input` receives keys, so Escape (and
    // per-sub-mode Escape) is handled entirely in input's Keys.onPressed. An earlier window-scope
    // Escape Shortcut was removed — it hijacked Escape globally and closed the whole dialog even
    // when a sub-mode popup should have caught it.
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.Exclusive
    WlrLayershell.namespace: "quickshell-clipboard"

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    // The default `brandIcon`: the `icon` setting (dialog.json / `:set icon=`). "theme" —
    // the default — is clipborg's icon from the icon theme, so the dialog and the GPUI popup
    // show the same head; `iconPath(_, true)` returns "" when the theme has no such icon. Any
    // other variant is a file under assets/icons/, found relative to this module, so it
    // needs the repo checkout this module is imported from. Whatever doesn't resolve leaves
    // the Image at zero width and the Loader below hides it.
    Component {
        id: defaultBrandIcon
        Image {
            readonly property int size: root.theme.fontSize + 9
            source: root.brandSource
            // A missing file (no repo checkout next to the module) collapses it like an
            // empty source. Not `status !== Image.Error` in `width` directly: sourceSize
            // would then depend on width and every reload would loop.
            width: source.toString() !== "" && status !== Image.Error ? size : 0
            height: size
            sourceSize.width: size * 2
            sourceSize.height: size * 2
            fillMode: Image.PreserveAspectFit
            smooth: true
        }
    }

    readonly property string iconsDir: Qt.resolvedUrl("../../../assets/icons/")
    readonly property var brandFile: Cmd.iconFile(root.settings.values.icon)
    readonly property string brandSource: {
        const v = root.settings.values.icon;
        if (v === "theme")
            return Quickshell.iconPath("clipborg", true);
        if (!root.brandFile)
            return "";
        if (!root.brandFile.line)
            return root.iconsDir + root.brandFile.path;
        // Line art strokes in `currentColor`, which an <img>-style renderer paints black:
        // draw it in the accent instead, as the GPUI popup does.
        const svg = lineIconFile.loaded ? lineIconFile.text() : "";
        return svg.length ? "data:image/svg+xml;utf8," + encodeURIComponent(svg.replace(/currentColor/g, root.hexColor(root.theme.accent))) : "";
    }
    function hexColor(c) {
        const h = x => ("0" + Math.round(x * 255).toString(16)).slice(-2);
        return "#" + h(c.r) + h(c.g) + h(c.b);
    }
    FileView {
        id: lineIconFile
        readonly property bool loaded: path.length > 0 && text().length > 0
        path: root.brandFile && root.brandFile.line ? (root.iconsDir + root.brandFile.path).replace(/^file:\/\//, "") : ""
        printErrors: false
    }

    property string query: ""
    property var results: []

    // ---- what clipborg can do (the `config` op) ----
    //
    // Fetched once on connect. This is the *only* config the dialog reads, and it is
    // deliberately capability-only: what's switched on, not how anything looks. The
    // terminal's `[tui]` section — its tab bar, its glyph table — is none of our business,
    // and reading it is what would drag the two front-ends back into lockstep drift.
    //
    // Defaults are all-on so the dialog is fully functional in the window between opening
    // the socket and the answer landing.
    property var features: ({
        registers: true,
        pinning: true,
        actions: true,
        filters: true,
        llm: { enabled: true, harnesses: true, api: true, tmux: true, foreground: true, edit_before_send: true, backend_picker: true }
    })
    readonly property bool llmEnabled: root.features.llm && root.features.llm.enabled

    // ---- content-type tabs (Alt+[ / Alt+] / Alt+1-9, or click) ----
    //
    // The dialog's own tab bar. It is *not* a copy of the TUI's: presentation is each
    // front-end's own call, and the two genuinely differ — the terminal reaches nvim
    // registers through an `R` popup because they render nothing like a clipboard list,
    // while here they are a tab. What the two must agree on is `[features]`, which is why
    // the registers tab below is gated on the capability rather than hardcoded in.
    //
    // `categories` is a comma-list the daemon's `list` op matches with `category IN (...)`.
    // Some tabs span several: "images" means a pasted bitmap *and* a path to an image file,
    // which are different categories but the same thing to a user.
    //
    // The registers tab is the odd one out: nvim registers are not clipboard entries and
    // never will be, so it queries a different op entirely (see runQuery).
    readonly property var allTabs: [
        { label: "all",         categories: "",                 byHost: false, registers: false },
        { label: "📝 text",     categories: "text",             byHost: false, registers: false },
        { label: "💻 code",     categories: "code",             byHost: false, registers: false },
        { label: "🔗 urls",     categories: "url",              byHost: true,  registers: false },
        { label: "🖼 images",   categories: "image,image-path", byHost: false, registers: false },
        { label: "🗂 files",    categories: "files,file-path",  byHost: false, registers: false },
        { label: "🎨 colors",   categories: "color",            byHost: false, registers: false },
        { label: "✉ emails",    categories: "email",            byHost: false, registers: false },
        { label: "⌨ registers", categories: "",                 byHost: false, registers: true }
    ]
    readonly property var tabs: root.allTabs.filter(t => !t.registers || root.features.registers)
    property int tabIndex: 0
    readonly property var tab: root.tabs[Math.min(root.tabIndex, root.tabs.length - 1)]

    function switchTab(i) {
        if (i < 0 || i >= root.tabs.length || i === root.tabIndex)
            return;
        root.tabIndex = i;
        root.collapsed = {};
        root.bulkSelected = {};
        list.currentIndex = 0;
        root.runQuery();
    }

    // Tree mode (app -> window -> item, Ctrl+T toggles): server-side group_by:"app"
    // clusters entries so headers are built in one pass; fold state is a plain JS
    // object keyed by app_class ("") or "app_class|||window_title" (window).
    //
    // On the urls tab it groups by site instead (group_by:"host"): every url came from the
    // browser, so grouping them under it says nothing.
    property bool treeMode: false
    property var collapsed: ({})
    // Bulk-delete submode (Ctrl+Shift+X): freezes text input, Space toggles
    // selection, Enter opens a confirm popup before the actual delete.
    property bool bulkMode: false
    property var bulkSelected: ({})
    property bool bulkConfirmOpen: false
    property var bulkConfirmIds: []
    // Ctrl+Shift+D (delete every clip from the selected app): a dry-run `delete` asks the
    // daemon how many unpinned clips would go, then this confirm waits for `y`.
    property bool appConfirmOpen: false
    property string appConfirmApp: ""
    property int appConfirmCount: 0
    // Pin-mode picker (Alt+P): none/session/until/forever; "until" chains into a
    // duration-entry overlay instead of firing immediately.
    readonly property var pinModes: ["none", "session", "until", "forever"]
    property bool pinPickerOpen: false
    property int pinPickerIndex: 0
    property var pinPickerFor: null
    property bool pinDurationOpen: false
    property int pinDurationFor: -1
    property string pinDurationBuf: ""
    // Action sub-list (open in browser, edit, tmux, curl, ...)
    property var actionsList: []
    property int actionsIndex: 0
    property bool actionsOpen: false
    property int actionsForId: -1
    // LLM prompt sub-list (Ctrl+L): clipborg's `[llm]` prompts matched to the
    // selected entry's category. Enter runs one in its configured mode, `t` forces
    // a background tmux session, `h` overrides the harness for this run only.
    // (clipborg's third mode, `foreground`, exec-replaces the process with the
    // harness — it needs a terminal, so the daemon rejects it over IPC.)
    property var llmList: []
    property int llmIndex: 0
    property bool llmOpen: false
    property int llmForId: -1
    // Bumped by every `inspect` a run starts and by every reopen of the list: a reply that
    // arrives after the user moved on carries an old number and is dropped.
    property int llmCheckSeq: 0
    // An `inspect` for a run is in flight; Enter is ignored until it answers, so a double
    // Enter can't start two runs.
    property bool llmInspecting: false
    // Backend override sub-list (`h`), mirroring the TUI's `h` key: every harness
    // and every provider/model pair. `llmPending*`
    // holds the run the picker will fire once a harness is chosen.
    property var llmBackendList: []
    property int llmBackendIndex: 0
    property bool llmBackendOpen: false
    property string llmBackendDefault: ""
    property string llmPendingPrompt: ""
    property string llmPendingLabel: ""
    property string llmPendingMode: ""
    // Result view for capture-mode prompts: the `llm` op returns the harness text
    // as `output`, so the answer is shown here whether or not it was stored.
    // `insert_result` defaults to false in clipborg — `i` stores it, `c` copies it,
    // Esc throws it away. `llmResultEntryId` is set only when it did land in the db
    // (an `insert_result = true` prompt, or after `i`), and then guards a re-insert.
    property bool llmRunning: false
    property string llmRunLabel: ""
    property bool llmResultOpen: false
    property string llmResultBody: ""
    property int llmResultEntryId: -1
    property bool llmResultCopied: false
    // Which pane the keys drive: "filter" (typing searches), "list" (j/k/gg/G, letters
    // never type) or "preview" (j/k scroll it). Tab / Shift-Tab cycle them, `/` (or `i` in
    // the list) returns to the filter. Keyboard focus itself never moves — `input` keeps it
    // (see the keyboardFocus note at the top) and handleKey() routes by this instead.
    property string focusPane: "filter"
    property bool pendingG: false
    function cycleFocus(dir) {
        const panes = root.settings.values.preview ? ["filter", "list", "preview"] : ["filter", "list"];
        const at = Math.max(0, panes.indexOf(root.focusPane));
        root.focusPane = panes[(at + dir + panes.length) % panes.length];
    }

    // ---- the dialog's own settings (dialog.json; `:set`, `:w`) ----
    readonly property alias settings: settingsStore
    DialogSettings {
        id: settingsStore
    }

    // ---- status line + `:` command line ----
    // One line at the foot of the frame: the command line while it's open, else the last
    // command's message (an error in `urgent`), else a hint for the focused pane.
    property string statusMsg: ""
    property bool statusError: false
    property bool cmdOpen: false
    property string cmdBuf: ""
    property var cmdHistory: []
    property int cmdHistIdx: -1
    readonly property color urgentColor: root.theme.urgent !== undefined ? root.theme.urgent : "#f38ba8"

    function setStatus(msg, isError) {
        root.statusMsg = msg;
        root.statusError = !!isError;
    }
    function openCmdline(keepMsg) {
        root.cmdOpen = true;
        root.cmdBuf = "";
        root.cmdHistIdx = -1;
        if (!keepMsg)
            root.statusMsg = "";
    }
    // Closing the line closes a command's output block with it: output is discarded unless
    // it was `:yank`ed or `:save`d.
    function closeCmdline() {
        root.cmdOpen = false;
        root.cmdBuf = "";
        root.cmdHistIdx = -1;
        root.closeShell();
    }
    function cmdlineKey(e) {
        const ctrl = e.modifiers & Qt.ControlModifier;
        if (ctrl && e.key === Qt.Key_C && root.shellView && root.shellView.state === "running") {
            root.stopShell("killed");
        } else if (e.key === Qt.Key_Escape || (ctrl && e.key === Qt.Key_C)) {
            root.closeCmdline();
        } else if (ctrl && e.key === Qt.Key_Y) {
            root.yankOutput();
        } else if (ctrl && e.key === Qt.Key_S) {
            root.saveOutput();
        } else if (root.shellView && (e.key === Qt.Key_PageDown || e.key === Qt.Key_PageUp)) {
            const fl = shellFlick;
            const d = (e.key === Qt.Key_PageDown ? 1 : -1) * fl.height * 0.9;
            fl.contentY = Math.max(0, Math.min(fl.contentY + d, fl.contentHeight - fl.height));
        } else if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
            const line = root.cmdBuf;
            // Not closeCmdline(): that discards a command's output, and `:yank`/`:save` are
            // about to need it. The line reopens under the output afterwards, vim style.
            root.cmdOpen = false;
            root.cmdBuf = "";
            root.cmdHistIdx = -1;
            if (line.trim().length && root.cmdHistory[root.cmdHistory.length - 1] !== line)
                root.cmdHistory = root.cmdHistory.concat([line]);
            root.runCommand(line);
            if (root.shellView && !root.cmdOpen && !root.shellPending)
                root.openCmdline(true);
            else if (!root.cmdOpen)
                root.closeShell();
        } else if (e.key === Qt.Key_Backspace) {
            // vim: backspace on an empty line leaves command-line mode
            if (!root.cmdBuf.length)
                root.closeCmdline();
            else
                root.cmdBuf = root.cmdBuf.slice(0, -1);
        } else if (e.key === Qt.Key_Tab) {
            const done = Cmd.complete(root.cmdBuf);
            if (done !== null)
                root.cmdBuf = done;
        } else if (e.key === Qt.Key_Up || e.key === Qt.Key_Down) {
            const h = root.cmdHistory;
            if (!h.length)
                return;
            let i = root.cmdHistIdx < 0 ? h.length : root.cmdHistIdx;
            i = e.key === Qt.Key_Up ? Math.max(0, i - 1) : i + 1;
            if (i >= h.length) {
                root.cmdHistIdx = -1;
                root.cmdBuf = "";
            } else {
                root.cmdHistIdx = i;
                root.cmdBuf = h[i];
            }
        } else if (ctrl && e.key === Qt.Key_U) {
            root.cmdBuf = "";
        } else if (ctrl && e.key === Qt.Key_W) {
            root.cmdBuf = root.cmdBuf.replace(/\S*\s*$/, "");
        } else if (!ctrl && !(e.modifiers & Qt.AltModifier) && e.text && e.text.length && e.text >= " ") {
            root.cmdBuf += e.text;
        }
    }

    // ---- settings panel (Ctrl+, / the ⚙ / `:settings`) ----
    // vim-ish, like the GPUI popup's: j/k move, h/l step a value, Enter or i types one,
    // r resets to the default, `:` is the command line (`:w` saves). Enter never saves —
    // everywhere else in the dialog it means "copy and close". Every change previews live.
    property bool settingsOpen: false
    property int settingsIndex: 0
    property bool settingsEditing: false
    property string settingsEditBuf: ""
    function openSettings() {
        root.closeActions();
        root.closeLlm();
        root.settingsOpen = true;
        root.settingsEditing = false;
    }
    function closeSettings() {
        root.settingsOpen = false;
        root.settingsEditing = false;
    }
    // h/l: a switch flips, a choice steps through its list, a number steps by its `step`.
    function stepSetting(i, dir) {
        const opt = Cmd.OPTIONS[i];
        const cur = root.settings.values[opt.name];
        let v;
        if (opt.type === "string") {
            return; // nothing to step through: Enter / i types it
        } else if (opt.type === "bool") {
            v = !cur;
        } else if (opt.type === "int") {
            v = Math.min(opt.max, Math.max(opt.min, cur + dir * opt.step));
        } else {
            const at = opt.choices.indexOf(cur);
            v = opt.choices[(at + dir + opt.choices.length) % opt.choices.length];
        }
        root.settings.set(opt.name, v);
        root.settingApplied(opt.name);
    }
    function settingsKey(e) {
        const opt = Cmd.OPTIONS[root.settingsIndex];
        if (root.settingsEditing) {
            if (e.key === Qt.Key_Escape) {
                root.settingsEditing = false;
            } else if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
                // empty = back to the default, as `:set opt&`
                if (!root.settingsEditBuf.trim().length) {
                    root.settings.reset(opt.name);
                    root.settingApplied(opt.name);
                    root.settingsEditing = false;
                } else {
                    const r = Cmd.coerce(opt, root.settingsEditBuf);
                    if (r.error) {
                        root.setStatus(r.error, true);
                    } else {
                        root.settings.set(opt.name, r.value);
                        root.settingApplied(opt.name);
                        root.settingsEditing = false;
                    }
                }
            } else if (e.key === Qt.Key_Backspace) {
                root.settingsEditBuf = root.settingsEditBuf.slice(0, -1);
            } else if ((e.modifiers & Qt.ControlModifier) && e.key === Qt.Key_U) {
                root.settingsEditBuf = "";
            } else if (!(e.modifiers & (Qt.ControlModifier | Qt.AltModifier)) && e.text && e.text >= " ") {
                root.settingsEditBuf += e.text;
            }
            return;
        }
        const n = Cmd.OPTIONS.length;
        if (e.key === Qt.Key_Escape || ((e.modifiers & Qt.ControlModifier) && e.key === Qt.Key_Comma)) {
            if (root.settings.dirty)
                root.setStatus("E37: No write since last change — :w saves, :q! discards", true);
            else
                root.closeSettings();
        } else if (e.text === ":") {
            root.openCmdline();
        } else if (e.key === Qt.Key_J || e.key === Qt.Key_Down || (e.key === Qt.Key_N && (e.modifiers & Qt.ControlModifier))) {
            root.settingsIndex = Math.min(root.settingsIndex + 1, n - 1);
        } else if (e.key === Qt.Key_K || e.key === Qt.Key_Up || (e.key === Qt.Key_P && (e.modifiers & Qt.ControlModifier))) {
            root.settingsIndex = Math.max(root.settingsIndex - 1, 0);
        } else if (e.key === Qt.Key_G && (e.modifiers & Qt.ShiftModifier)) {
            root.settingsIndex = n - 1;
        } else if (e.key === Qt.Key_G) {
            root.settingsIndex = 0;
        } else if (e.key === Qt.Key_H || e.key === Qt.Key_Left) {
            root.stepSetting(root.settingsIndex, -1);
        } else if (e.key === Qt.Key_L || e.key === Qt.Key_Right || e.key === Qt.Key_Space) {
            root.stepSetting(root.settingsIndex, 1);
        } else if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter || e.key === Qt.Key_I) {
            root.settingsEditBuf = String(root.settings.values[opt.name]);
            root.settingsEditing = true;
        } else if (e.key === Qt.Key_R) {
            root.settings.reset(opt.name);
            root.settingApplied(opt.name);
        }
    }

    // ---- `:!cmd`, `:term`, `:edit`, `:gedit` ----
    // The pure half (quoting, `%` expansion, the interactive guard, the scripts) is shell.js,
    // ported from the GPUI popup's shell.rs. Read its header: the clip never becomes part of
    // a command's text — it is a file (`%`), stdin, and `$CLIPBORG_*`.
    //
    // `shellView` is the output block above the command line: {cmd, note, stdout, stderr,
    // state: "running"|"exited"|"killed"|"timeout"|"failed", code, truncated}. It is shown
    // and never stored; `:yank` / `:save` keep it.
    property var shellView: null
    // A launch waiting on the y-only confirm: {kind, cmd, target, reason}.
    property var shellPending: null
    // An llm run held back by the credential confirm: {promptId, label, mode, backend,
    // reason, target}. Only `y` sends it.
    property var llmConfirm: null
    property string daemonTerminal: ""
    readonly property string runtimeDir: Quickshell.env("XDG_RUNTIME_DIR") || "/tmp"

    function terminalArgv() {
        const t = root.settings.values.terminal || root.daemonTerminal || Quickshell.env("TERMINAL") || "ghostty";
        return t.trim().split(/\s+/).concat(["-e"]);
    }
    function tempPath(ext) {
        return root.runtimeDir + "/clipborg-dialog/clip-" + Date.now() + "-" + Math.floor(Math.random() * 1e9) + "." + ext;
    }

    // kind: "pipe" (`:!`), "term", "edit", "gedit". Checks the target first: a pinned clip, a
    // credential-shaped one (the daemon's `inspect`), or one that couldn't be checked gets a
    // confirm where only `y` runs.
    function launch(kind, cmd) {
        const item = root.results[list.currentIndex];
        if (!item || (item.kind !== "clip" && item.kind !== "register")) {
            root.setStatus("E35: No clip selected", true);
            return;
        }
        if (!root.socket || !root.socket.connected) {
            root.setStatus("the clipborg daemon isn't reachable", true);
            return;
        }
        if (root.shellView && root.shellView.state === "running") {
            root.setStatus("a command is still running — Ctrl+C stops it", true);
            root.openCmdline(true);
            return;
        }
        // Resolve the editor before the credential check: a "no editor" error after the user
        // has already answered `y` to "this looks like a credential" is a wasted confirm.
        if ((kind === "edit" || kind === "gedit") && !root.editorFor(kind, cmd).length) {
            root.setStatus(kind === "gedit" ? "E: no graphical editor — :set gui_editor=code (or :gedit zed)" : "E: no editor — :set editor=nvim, or set $EDITOR", true);
            return;
        }
        const p = { kind: kind, cmd: cmd, target: item, reason: "" };
        if (item.kind === "register") {
            root.fetchAndStart(p);
            return;
        }
        root.sendReq({
            kind: "inspect",
            cb: msg => {
                if (msg.error !== undefined)
                    p.reason = "couldn't be checked for secrets";
                else if (msg.secret)
                    p.reason = "looks like a credential (" + msg.secret + ")";
                else if (item.pin_mode && item.pin_mode !== "none")
                    p.reason = "is pinned";
                if (p.reason.length) {
                    root.closeCmdline();
                    root.shellPending = p;
                } else {
                    root.fetchAndStart(p);
                }
            }
        }, {
            op: "inspect",
            id: item.id
        });
    }
    // The editor `:edit` / `:gedit` would run: the command's own argument, else the setting
    // (and `$EDITOR` for `:edit`). "" when there is none.
    function editorFor(kind, arg) {
        const own = (arg || "").trim();
        if (own.length)
            return own;
        return kind === "gedit" ? root.settings.values.gui_editor : (root.settings.values.editor || Quickshell.env("EDITOR") || "");
    }
    function shellConfirmKey(e) {
        const p = root.shellPending;
        root.shellPending = null;
        if (e.key === Qt.Key_Y && !(e.modifiers & (Qt.ControlModifier | Qt.AltModifier)))
            root.fetchAndStart(p);
        else
            root.setStatus("cancelled", false);
    }
    // The full entry (list rows carry no content), then start.
    function fetchAndStart(p) {
        if (p.target.kind === "register") {
            root.startLaunch(p, null, p.target.content);
            return;
        }
        root.sendReq({
            kind: "get",
            cb: msg => {
                if (!msg.entry) {
                    root.setStatus("E: couldn't fetch the clip: " + (msg.error || "no entry"), true);
                    return;
                }
                root.startLaunch(p, msg.entry, msg.entry.content);
            }
        }, {
            op: "get",
            id: p.target.id
        });
    }
    function startLaunch(p, entry, content) {
        const isImage = !!(entry && entry.kind === "image" && entry.image_path);
        const hasText = !isImage && content !== undefined && content !== null;
        if (!isImage && !hasText) {
            root.setStatus("E: this clip has no text or file for %", true);
            return;
        }
        const file = isImage ? entry.image_path : root.tempPath(Shell.extension(entry));
        const env = Shell.envFor(entry, file);
        if (p.kind === "pipe") {
            root.startPipe(p.cmd, env, hasText ? content : null, file);
            return;
        }
        let argv;
        if (p.kind === "term") {
            const line = Shell.expand(p.cmd, Shell.quote(file));
            argv = root.terminalArgv().concat(["sh", "-c", Shell.termScript(env, line, hasText ? file : null)]);
        } else {
            if (!hasText) {
                root.setStatus("E: an image clip can't be edited as text", true);
                return;
            }
            const gui = p.kind === "gedit";
            const editor = root.editorFor(p.kind, p.cmd); // checked non-empty in launch()
            const script = Shell.editScript(editor, file, entry ? entry.filetype : "");
            // :edit runs its editor in a terminal unless it's a known graphical one; :gedit
            // runs it directly unless it's a known terminal one.
            const inTerminal = gui ? Shell.needsTerminal(editor) : !Shell.isGuiEditor(editor);
            argv = inTerminal ? root.terminalArgv().concat(["sh", "-c", script]) : ["sh", "-c", script];
        }
        if (!hasText) {
            Quickshell.execDetached(argv);
            root.closeRequested();
            return;
        }
        // Write the temp file first; the detached terminal / editor removes it when done.
        clipWriter.after = argv;
        clipWriter.file = file;
        clipWriter.clip = content;
        clipWriter.environment = { CLIPBORG_FILE: file };
        clipWriter.stdinEnabled = true;
        clipWriter.running = true;
    }
    function startPipe(cmd, env, content, file) {
        const stuck = Shell.stuckPercent(cmd);
        root.shellView = {
            cmd: cmd,
            note: stuck ? stuck + " passed through as-is — % alone is the clip" : "",
            stdout: "",
            stderr: "",
            state: "running",
            code: 0,
            truncated: false
        };
        root.statusMsg = "";
        root.openCmdline(true);
        const line = Shell.expand(cmd, Shell.quote(file));
        shellProc.clip = content;
        shellProc.environment = env;
        shellProc.command = ["sh", "-c", content !== null ? Shell.RUNNER : Shell.RUNNER_NOFILE, "clipborg-run", line];
        shellProc.stdinEnabled = true;
        shellProc.running = true;
        shellTimeout.restart();
    }
    function shellAppend(stream, data) {
        const v = root.shellView;
        if (!v || v.state !== "running")
            return;
        // Keep draining past the cap (the parser keeps reading), so a chatty command never
        // blocks on a full pipe; just stop keeping it. The cap is in UTF-8 bytes, as in the
        // GPUI popup — a JS length counts UTF-16 units.
        const used = v[stream + "Bytes"] || 0;
        const take = Shell.utf8Take(data, Shell.OUTPUT_CAP - used);
        const patch = {};
        patch[stream] = v[stream] + take.text;
        patch[stream + "Bytes"] = used + take.bytes;
        patch.truncated = v.truncated || take.cut;
        root.shellView = Object.assign({}, v, patch);
    }
    function stopShell(why) {
        if (!shellProc.running)
            return;
        shellProc.stopReason = why;
        // `running = false` is QProcess::terminate(): SIGTERM to the one pid it started. The
        // runner traps it and takes the command's own process group down. Deliberately not
        // Process.signal(), whose target this code shouldn't have to reason about.
        shellProc.running = false;
    }
    function closeShell() {
        if (shellProc.running)
            root.stopShell("killed");
        root.shellView = null;
    }
    // `:yank` / Ctrl+Y: stdout onto the clipboard — where the daemon captures it like any copy,
    // through the same credential filter.
    function yankOutput() {
        const text = root.shellView && root.shellView.state !== "running" ? root.shellView.stdout : "";
        if (!text.length) {
            root.setStatus("E353: Nothing to yank", true);
            return;
        }
        const lines = text.replace(/\n$/, "").split("\n").length;
        root.action({
            op: "copy_text",
            text: text
        });
        root.setStatus(lines + (lines === 1 ? " line" : " lines") + " yanked", false);
    }
    // `:save` / Ctrl+S: stdout stored as a clip through the daemon's `insert`, which refuses a
    // credential-shaped output by name.
    function saveOutput() {
        const text = root.shellView && root.shellView.state !== "running" ? root.shellView.stdout : "";
        if (!text.trim().length) {
            root.setStatus("E353: Nothing to save", true);
            return;
        }
        root.sendReq({
            kind: "insert",
            cb: msg => {
                if (msg.entry_id)
                    root.setStatus("saved as clip " + msg.entry_id, false);
                else
                    root.setStatus("not saved: " + (msg.skipped || msg.error || "?"), true);
                debounce.restart();
            }
        }, {
            op: "insert",
            text: text,
            source: "dialog-command"
        });
    }

    Process {
        id: shellProc
        property var clip: null
        property string stopReason: ""
        onStarted: {
            if (clip !== null)
                write(clip);
            clip = null;
            stdinEnabled = false; // EOF: the runner's `cat` finishes the temp file
        }
        stdout: SplitParser {
            splitMarker: ""
            onRead: data => root.shellAppend("stdout", data)
        }
        stderr: SplitParser {
            splitMarker: ""
            onRead: data => root.shellAppend("stderr", data)
        }
        onExited: (code, status) => {
            shellTimeout.stop();
            const v = root.shellView;
            if (v && v.state === "running")
                root.shellView = Object.assign({}, v, {
                    state: stopReason || (code === 125 ? "failed" : "exited"),
                    code: code
                });
            stopReason = "";
        }
    }
    Timer {
        id: shellTimeout
        interval: Shell.TIMEOUT_MS
        onTriggered: root.stopShell("timeout")
    }
    // Writes the temp file for :term / :edit / :gedit, then launches them detached; they
    // remove the file themselves.
    Process {
        id: clipWriter
        property var clip: null
        property var after: []
        property string file: ""
        command: ["sh", "-c", Shell.RUNNER, "clipborg-write"]
        onStarted: {
            if (clip !== null)
                write(clip);
            clip = null;
            stdinEnabled = false;
        }
        onExited: code => {
            if (code !== 0) {
                root.setStatus("E: couldn't write the clip to a temp file", true);
                return;
            }
            // Through Shell.LAUNCH: if the terminal / editor isn't installed, nothing would ever
            // run the script that removes the temp file — and it holds the clip.
            Quickshell.execDetached(["sh", "-c", Shell.LAUNCH, "clipborg-launch", file].concat(after));
            root.closeRequested();
        }
    }

    function selectedClip() {
        const item = root.results[list.currentIndex];
        return item && item.kind === "clip" ? item : null;
    }
    // Enter / click on a row: copy it back, then close unless `close_on_select` is off.
    function copyItem(item) {
        if (item && item.kind === "clip") {
            root.action({
                op: "copy",
                id: item.id
            });
        } else if (item && item.kind === "register") {
            // no id to copy by — the text goes straight to the clipboard
            root.action({
                op: "copy_text",
                text: item.content
            });
        } else {
            return;
        }
        if (root.settings.values.close_on_select)
            root.closeRequested();
        else
            root.setStatus("copied", false);
    }
    function toggleTree() {
        root.treeMode = !root.treeMode;
        root.collapsed = {};
        debounce.restart();
    }
    // A tab by name ("urls") or 1-based number ("3"); -1 when there's no such tab.
    function tabIndexOf(name) {
        const n = String(name).trim().toLowerCase();
        if (/^[0-9]+$/.test(n)) {
            const i = parseInt(n, 10) - 1;
            return i >= 0 && i < root.tabs.length ? i : -1;
        }
        return root.tabs.findIndex(t => t.label.toLowerCase().split(/\s+/).pop() === n);
    }

    function runCommand(line) {
        const c = Cmd.parse(line);
        if (c.error !== undefined) {
            if (c.error.length)
                root.setStatus(c.error, true);
            return;
        }
        switch (c.cmd) {
        case "write":
            root.writeSettings();
            break;
        // Inside the settings panel the quit family closes the panel, not the dialog —
        // as in the GPUI popup.
        case "writequit":
            if (root.writeSettings())
                root.settingsOpen ? root.closeSettings() : root.closeRequested();
            break;
        case "quit":
            if (root.settings.dirty)
                root.setStatus("E37: No write since last change (add ! to override)", true);
            else
                root.settingsOpen ? root.closeSettings() : root.closeRequested();
            break;
        case "forcequit":
            root.settings.discard();
            if (root.settingsOpen) {
                root.closeSettings();
            } else {
                root.closeRequested();
            }
            break;
        case "settings":
            root.openSettings();
            break;
        case "set":
            root.applySet(c);
            break;
        case "tab": {
            const i = root.tabIndexOf(c.arg);
            if (i < 0)
                root.setStatus("E94: No matching tab: " + c.arg, true);
            else
                root.switchTab(i);
            break;
        }
        case "tree":
            root.toggleTree();
            break;
        case "pin": {
            const item = root.selectedClip();
            if (!root.features.pinning)
                root.setStatus("pinning is disabled in clipborg's [features]", true);
            else if (!item)
                root.setStatus("E35: No clip selected", true);
            else
                root.action(c.mode === "until"
                    ? { op: "pin", id: item.id, pin_mode: "until", expires_at: Math.floor(Date.now() / 1000) + c.secs }
                    : { op: "pin", id: item.id, pin_mode: c.mode });
            break;
        }
        case "delete": {
            const item = root.selectedClip();
            if (!item)
                root.setStatus("E35: No clip selected", true);
            else if (item.pin_mode !== "none")
                // the daemon never deletes a pinned clip by id; say so instead of no-oping
                root.setStatus("E21: Clip is pinned (" + item.pin_mode + ") — :pin none first", true);
            else
                root.action({ op: "delete", ids: [item.id] });
            break;
        }
        case "help":
            root.setStatus(Cmd.help(), false);
            break;
        case "fetch":
            root.fetchRemote(true);
            break;
        case "meta": {
            const item = root.selectedClip();
            if (!item) {
                root.setStatus("E35: No clip selected", true);
                break;
            }
            const req = Object.assign({ op: "meta_edit", id: item.id }, c.edit);
            const id = item.id;
            root.sendReq({
                kind: "meta_edit",
                cb: function (msg) {
                    if (msg.error) {
                        root.setStatus("E: " + msg.error, true);
                    } else if (root.selectedId === id) {
                        // the list requeries on the daemon's change event; the pane re-gets
                        previewDebounce.restart();
                    }
                }
            }, req);
            break;
        }
        case "play":
            if (!root.isMediaClip(root.previewEntry))
                root.setStatus("E: not a media clip (a media file path, or a URL with [remote] media = \"ask\")", true);
            else
                root.playMedia();
            break;
        case "shell": {
            // A program that needs a terminal would sit on our pipes until the timeout.
            const prog = Shell.interactiveProgram(c.arg);
            if (prog) {
                root.setStatus("E: " + prog + " needs a terminal — :term " + c.arg + (Shell.isTerminalEditor(prog) ? "  or :edit " + prog : ""), true);
                if (root.shellView)
                    root.openCmdline(true);
                break;
            }
            root.launch("pipe", c.arg);
            break;
        }
        case "term":
            root.launch("term", c.arg);
            break;
        case "edit":
        case "gedit":
            root.launch(c.cmd, c.arg);
            break;
        case "yank":
            root.yankOutput();
            break;
        case "save":
            root.saveOutput();
            break;
        default:
            root.setStatus("E492: Not an editor command: " + line.trim().replace(/^:+/, ""), true);
        }
    }

    // `:set` — every change previews at once and stays unsaved until `:w`.
    function applySet(c) {
        const opt = Cmd.option(c.opt);
        const cur = root.settings.values[opt.name];
        let v;
        switch (c.action) {
        case "show":
            root.setStatus("  " + opt.name + "=" + cur + root.settings.origin(opt.name), false);
            return;
        case "reset":
            root.settings.reset(opt.name);
            root.settingApplied(opt.name);
            return;
        case "switch":
            v = c.value === "toggle" ? !cur : c.value;
            break;
        case "add": {
            const r = Cmd.coerce(opt, String(cur + c.value));
            if (r.error) {
                root.setStatus(r.error, true);
                return;
            }
            v = r.value;
            break;
        }
        default:
            v = c.value;
        }
        root.settings.set(opt.name, v);
        root.settingApplied(opt.name);
    }
    // What changing a setting does to the open dialog — the live half of `:set`.
    function settingApplied(name) {
        const v = root.settings.values[name];
        if (name === "tree") {
            if (root.treeMode !== v)
                root.toggleTree();
        } else if (name === "tab") {
            const i = root.tabIndexOf(v);
            if (i >= 0)
                root.switchTab(i);
        } else if (name === "limit") {
            debounce.restart();
        } else if (name === "preview" && !v && root.focusPane === "preview") {
            root.focusPane = "list";
        }
    }
    function writeSettings() {
        const err = root.settings.write();
        if (err) {
            root.setStatus(err, true);
            return false;
        }
        root.setStatus("\"" + root.settings.path + "\" written", false);
        return true;
    }

    onVisibleChanged: if (!visible) {
        // The dialog hides, it is not destroyed: stop the player (it would otherwise play on
        // with no UI), then disarm so the Loader unloads and a reopen starts un-armed.
        if (root.mediaPlayer)
            root.mediaPlayer.stop();
        root.mediaArmedId = -1;
    } else {
        query = "";
        input.text = "";
        results = [];
        // Not asked yet: blank, then "Loading…", never a stale "Nothing copied yet".
        answered = false;
        loadingShown = false;
        loadingHold.stop();
        treeMode = false;
        collapsed = ({});
        bulkMode = false;
        bulkSelected = ({});
        bulkConfirmOpen = false;
        appConfirmOpen = false;
        pinPickerOpen = false;
        pinDurationOpen = false;
        actionsOpen = false;
        llmOpen = false;
        closeLlmBackend();
        closeLlmResult();
        focusPane = "filter";
        pendingG = false;
        closeSettings();
        shellPending = null;
        llmConfirm = null;
        closeCmdline();
        statusMsg = "";
        // `:set` changes are for the dialog they were made in; reopening starts from the
        // saved settings again.
        settings.discard();
        treeMode = settings.values.tree;
        const startTab = tabIndexOf(settings.values.tab);
        tabIndex = startTab < 0 ? 0 : startTab;
        input.forceActiveFocus();
        runQuery();
    }

    // ---- ipc socket layer (ported from Launcher.qml's clip* members, prefix dropped) ----
    // socket: request/response channel, one in-flight request at a time, FIFO queue of
    // "what kind of request is this" correlates responses (they arrive in request order).
    // eventsSocket: subscribes once, gets a push line on every daemon db change -> requery.
    // The daemon's rule on Linux (clipborg_ipc::socket_path): $XDG_RUNTIME_DIR, else the data
    // dir ($XDG_DATA_HOME, else ~/.local/share) — both the user's own. Never the shared /tmp:
    // QML can't check who owns the listener there, and the daemon doesn't bind there either.
    property string socketPath: (Quickshell.env("XDG_RUNTIME_DIR") || Quickshell.env("XDG_DATA_HOME") || (Quickshell.env("HOME") + "/.local/share")) + "/clipborg.sock"
    // NB: named clipData, NOT `data` — `data` is Item's built-in default property (children +
    // resources). Shadowing it with a plain var corrupts the window's content tree so the layer
    // surface never gains keyboard activation (Window.active stays false), which silently killed
    // all key input incl. Escape and, under the Exclusive grab, locked out the whole session.
    property var clipData: []
    // Live nvim registers, from the `registers` op. Kept apart from clipData because they
    // are not entries: they have no id, so nothing that acts on an entry (copy, pin,
    // delete, actions, llm) applies to them.
    property var registerData: []
    // FIFO of {kind, id?} descriptors — responses arrive in request order, so this
    // correlates them; "get" descriptors carry the requested id for stale-drop below.
    property var reqQueue: []

    // ---- empty states ----
    // The wording is duplicated from crates/clipborg-ipc/src/empty.rs (QML links no Rust),
    // which the TUI and the GPUI popup share. Change one, change the other.
    // `daemonDown`: the list socket errored (the daemon is gone or never started); cleared
    // when a respawned socket connects. `answered`: a list/registers reply arrived since the
    // dialog was shown, so an empty list is really empty rather than not asked yet.
    property bool daemonDown: false
    property bool answered: false
    property bool loadingShown: false
    Timer {
        // empty::LOADING_DELAY_MS: a fast answer never flashes "Loading…"
        interval: 150
        running: root.visible && !root.answered && !root.daemonDown
        onTriggered: {
            root.loadingShown = true;
            loadingHold.restart();
        }
    }
    Timer {
        // empty::LOADING_MIN_MS: once up, "Loading…" stays this long, so an answer that lands
        // just after the delay doesn't flash it for one frame.
        id: loadingHold
        interval: 300
    }
    // empty::tab_name's job, by a different rule: the name starts at the first ASCII digit or
    // cased letter (lower and upper case differ), then trim and lower-case, every word kept.
    // Rust starts at any alphanumeric, which Qt's JS engine can't test (no working \p{L}).
    // The two rules match on this dialog's tab labels, a fixed, hardcoded list (`tabs`); they
    // do not match on every possible input (a caseless script, non-ASCII digits).
    // Iterating the string walks code points, as Rust's chars() does.
    function tabName(label) {
        const cs = Array.from(label);
        let i = 0;
        while (i < cs.length && !(/[0-9]/.test(cs[i]) || cs[i].toLowerCase() !== cs[i].toUpperCase()))
            i++;
        return cs.slice(i).join("").trim().toLowerCase();
    }
    // { title, hint } for the list pane, or null to show the rows.
    readonly property var emptyState: {
        if (root.daemonDown)
            return { title: "clipborg daemon not running", hint: "run clipborg daemon (or: systemctl --user start clipborg)" };
        if (root.loadingShown && loadingHold.running)
            return { title: "Loading…", hint: "" };
        if (root.results.length > 0)
            return null;
        if (!root.answered)
            return root.loadingShown ? { title: "Loading…", hint: "" } : null;
        const q = root.query.trim();
        // "🖼 images" -> "images": empty::describe_filter's one casing, lower case, no icon
        const t = root.tab.categories !== "" ? root.tabName(root.tab.label) : "";
        let f = "";
        if (q && t)
            f = "\"" + q + "\" in " + t;
        else if (q)
            f = "\"" + q + "\"";
        else if (t)
            f = "the " + t + " tab";
        // empty::no_match_hint, in this dialog's keys: no key clears the search box (it is
        // plain text), Alt+1 is the `all` tab.
        const widen = [];
        if (q)
            widen.push("clear the search box");
        if (t)
            widen.push("Alt+1 shows all");
        if (f)
            return { title: "No clips match " + f, hint: widen.join(" · ") };
        if (root.tab.registers)
            return { title: "No live nvim registers", hint: "is nvim running?" };
        return { title: "Nothing copied yet", hint: "copy something and it shows up here" };
    }

    Timer {
        id: debounce
        interval: 120
        repeat: false
        onTriggered: root.runQuery()
    }

    // A quickshell 0.3.0 Socket is single-use: once the daemon goes away the peer
    // close is reported via onError, and from then on the object is dead — writes
    // are dropped ("QIODevice::write: device not open") and it never re-dials. Not
    // by re-asserting `connected = true`, not by re-setting `path` (both verified
    // against a real daemon restart; the earlier retry-timer approach silently did
    // nothing). The only thing that reconnects is building a NEW Socket, so each
    // one lives in a Loader and a dead socket is respawned by cycling `active`.
    // Symptom this fixes: restart clipborg, and the dialog opens empty (0 results)
    // forever, until qs itself is restarted.
    property int socketRespawnMs: 1500
    readonly property var socket: socketLoader.item
    readonly property var eventsSocket: eventsLoader.item
    readonly property var llmSocket: llmLoader.item
    function respawn(loader) {
        loader.active = false;
        loader.active = true;
    }

    Loader {
        id: socketLoader
        active: true
        sourceComponent: Socket {
            path: root.socketPath
            // always-on, like Launcher's clip* sockets — toggling `connected` off on hide (tried
            // earlier) cycles the unix socket on every open/close and can race a pending debounce
            // timer's write against the disconnect, which is a real hang vector.
            connected: true
            onError: error => {
                console.log("clipborg: ipc socket error (is the daemon running?)", error);
                // Say so in the list, not only in the log. What it showed is stale now, and
                // after the reconnect it is "not asked yet" again rather than empty.
                root.daemonDown = true;
                root.answered = false;
                root.clipData = [];
                root.registerData = [];
                root.rebuild();
                // in-flight responses will never arrive; their descriptors would
                // mis-correlate every reply after the respawn
                root.reqQueue = [];
                // an `inspect` among them never answers: let Enter through again
                root.llmInspecting = false;
                socketRespawn.restart();
            }
            onConnectedChanged: {
                if (connected) {
                    root.daemonDown = false;
                    // Capabilities first: the answer decides which affordances exist at all.
                    // Deferred: on the first connect this fires while the Loader is still
                    // building the Socket, so `root.socket` is unset and `sendReq` would drop
                    // the request — `features` stayed at their defaults and `[remote]` off
                    // (seen in a `qs -p` probe).
                    Qt.callLater(function () {
                        root.sendReq({ kind: "config" }, { op: "config" });
                        if (root.visible)
                            root.runQuery();
                    });
                }
            }
            parser: SplitParser {
                splitMarker: "\n"
                onRead: function (line) {
                const desc = root.reqQueue.length ? root.reqQueue.shift() : {
                    kind: ""
                };
                let msg;
                try {
                    msg = JSON.parse(line);
                } catch (e) {
                    return;
                }
                if (desc.cb) {
                    // a one-off request that brought its own handler (inspect, get-for-a-command, …)
                    desc.cb(msg);
                } else if (desc.kind === "config") {
                    if (msg.features)
                        root.features = msg.features;
                    // missing (an older daemon) = all off
                    root.remote = msg.remote || {};
                    root.daemonTerminal = msg.terminal || "";
                } else if (desc.kind === "list") {
                    root.answered = true;
                    root.clipData = msg.entries || [];
                    root.rebuild();
                } else if (desc.kind === "registers") {
                    root.answered = true;
                    root.registerData = msg.registers || [];
                    root.rebuild();
                } else if (desc.kind === "get") {
                    // late response after selection moved on — drop it
                    if (desc.id !== root.selectedId)
                        return;
                    root.previewEntry = msg.entry || null;
                    root.previewForId = desc.id;
                    // `on`: load its remote images as soon as it is previewed
                    if (root.fetchPendingId === desc.id)
                        root.fetchRemote(true);
                    else if (root.previewEntry && root.remoteMode(root.previewEntry) === "on")
                        root.fetchRemote(false);
                } else if (desc.kind === "actions") {
                    root.actionsList = msg.actions || [];
                    root.actionsIndex = 0;
                    root.actionsOpen = root.actionsList.length > 0;
                } else if (desc.kind === "llm_prompts") {
                    root.llmList = msg.prompts || [];
                    root.llmIndex = 0;
                    root.llmOpen = root.llmList.length > 0;
                } else if (desc.kind === "llm_backends") {
                    root.llmBackendList = msg.backends || [];
                    root.llmBackendDefault = msg.default_key || "";
                    const at = root.llmBackendList.findIndex(b => b.key === root.llmBackendDefault);
                    root.llmBackendIndex = at < 0 ? 0 : at;
                    root.llmBackendOpen = root.llmBackendList.length > 0;
                    root.llmOpen = false;
                } else if (desc.kind === "llm_insert") {
                    // `i` in the result view stored the answer — hold the id so the
                    // view can say so and refuse a second insert
                    root.llmResultEntryId = msg.entry_id || -1;
                }
                    // act/pin/delete/copy: fire-and-forget acks; eventsSocket triggers
                    // the requery once the mutation actually lands
                }
            }
        }
    }
    Timer {
        id: socketRespawn
        interval: root.socketRespawnMs
        onTriggered: root.respawn(socketLoader)
    }

    // False when the socket is down: nothing was queued and `desc.cb` will never run.
    function sendReq(desc, req) {
        if (!root.socket || !root.socket.connected)
            return false; // socket is down/respawning; the reconnect re-queries
        root.reqQueue.push(desc);
        root.socket.write(JSON.stringify(req) + "\n");
        root.socket.flush();
        return true;
    }
    function runQuery() {
        // Registers are queried live from a running nvim, not from the db — no search, no
        // filters, nothing to group. An empty list just means no nvim is running.
        if (root.tab.registers) {
            sendReq({
                kind: "registers"
            }, {
                op: "registers"
            });
            return;
        }
        // `tag:` / `sub:` words filter by tag / subcategory; the rest is the text search
        const st = Cmd.splitSearch(root.query);
        const q = st.query;
        sendReq({
            kind: "list"
        }, {
            op: "list",
            query: q.length ? q : undefined,
            tag: st.tag !== null ? st.tag : undefined,
            subcategory: st.sub.length ? st.sub : undefined,
            category: root.tab.categories.length ? root.tab.categories : undefined,
            limit: root.settings.values.limit,
            group_by: root.treeMode ? (root.tab.byHost ? "host" : "app") : undefined
        });
    }
    function action(req) {
        sendReq({
            kind: req.op
        }, req);
    }

    // ---- preview pane: debounced `get` on selection change, id-tagged against
    // late responses (a slow response for a since-abandoned selection is dropped
    // in the socket handler above rather than flashing the wrong content). ----
    readonly property int selectedId: (list.currentIndex >= 0 && root.results[list.currentIndex] && root.results[list.currentIndex].kind === "clip") ? root.results[list.currentIndex].id : -1
    property var previewEntry: null
    property int previewForId: -1
    onSelectedIdChanged: {
        root.mediaArmedId = -1; // a player is for the clip it was opened on
        previewDebounce.restart();
    }
    // Register rows all have selectedId === -1, so moving between them never changes it —
    // without this, the preview would stick on whichever register was selected first.
    Connections {
        target: list
        function onCurrentIndexChanged() {
            previewDebounce.restart();
        }
    }
    Timer {
        id: previewDebounce
        interval: 80
        repeat: false
        onTriggered: {
            const row = root.results[list.currentIndex];
            // A register is not an entry — there is nothing to `get`. The row already
            // carries the full content, so the pane's shape is synthesized from it.
            if (row && row.kind === "register") {
                root.previewEntry = {
                    id: -1,
                    kind: "text",
                    category: "register",
                    content: row.content,
                    preview: row.label,
                    app_class: "nvim",
                    window_title: "register  \"" + row.register,
                    source: "nvim",
                    pin_mode: "none",
                    created_at: 0,
                    last_used_at: 0,
                    use_count: 0
                };
                root.previewForId = -1; // == selectedId for a register row, so the pane binds
                return;
            }
            if (root.selectedId < 0) {
                root.previewEntry = null;
                root.previewForId = -1;
                return;
            }
            root.sendReq({
                kind: "get",
                id: root.selectedId
            }, {
                op: "get",
                id: root.selectedId
            });
        }
    }
    function fmtTs(secs) {
        if (!secs)
            return "?";
        return new Date(secs * 1000).toLocaleString(Qt.locale(), "yyyy-MM-dd HH:mm");
    }
    function pinDesc(e) {
        if (!e)
            return "";
        if (e.pin_mode === "until")
            return "until (" + root.fmtTs(e.expires_at) + ")";
        return e.pin_mode || "none";
    }

    Loader {
        id: eventsLoader
        active: true
        sourceComponent: Socket {
            path: root.socketPath
            // always-on, matching Launcher's clipEventsSocket — see the note on `socket` above.
            connected: true
            onError: error => {
                console.log("clipborg: ipc events socket error", error);
                eventsRespawn.restart();
            }
            parser: SplitParser {
                splitMarker: "\n"
                onRead: function (line) {
                    if (root.visible)
                        root.runQuery();
                }
            }
            // the subscription dies with the socket, so a respawned one re-subscribes
            onConnectedChanged: {
                if (connected) {
                    write(JSON.stringify({
                        op: "subscribe"
                    }) + "\n");
                    flush();
                }
            }
        }
    }
    Timer {
        id: eventsRespawn
        interval: root.socketRespawnMs
        onTriggered: root.respawn(eventsLoader)
    }

    // ---- remote images ([remote] preview_images, served by the `config` op) ----
    // The daemon does every download (the `fetch` op) under its rules and answers with cached
    // local files; this dialog never reads the network. `ask` loads on Ctrl+I / `:fetch`,
    // `on` as soon as a clip is previewed, `off` never.
    property var remote: ({})
    readonly property string remoteImagesMode: root.remote.preview_images || "off"
    // { id, items, map: url -> path } for the clip last fetched
    property var remoteFetch: null
    // In-flight fetches, oldest first: { id, manual }. Replies on the fetch socket come back in
    // request order, so each one belongs to the head — never to whatever is selected now.
    // Reassigned, never mutated, so bindings on it update.
    property var fetchQueue: []
    function isFetching(id) {
        return root.fetchQueue.some(function (q) { return q.id === id; });
    }
    // Ctrl+I / `:fetch` pressed before the clip's preview loaded: fetch when it lands
    property int fetchPendingId: -1
    readonly property var fetchSocket: fetchLoader.item
    function remoteFetchFor(id) {
        return root.remoteFetch && root.remoteFetch.id === id ? root.remoteFetch : null;
    }
    function remoteMode(e) {
        return root.remote[Preview.modeKey(e)] || "off";
    }
    function fetchRemote(manual) {
        const e = root.previewEntry;
        if (!e || e.id < 0 || e.id !== root.selectedId || root.previewForId !== root.selectedId) {
            if (manual && root.selectedId >= 0)
                root.fetchPendingId = root.selectedId; // its preview is still loading: fetch once it lands
            else if (manual)
                root.setStatus("E35: No clip selected", true);
            return;
        }
        root.fetchPendingId = -1;
        // A URL clip gets a page card; anything else, its Markdown images.
        const page = !!Preview.pageUrl(e);
        const key = Preview.modeKey(e);
        if (root.remoteMode(e) !== "ask" && root.remoteMode(e) !== "on") {
            if (manual)
                root.setStatus((page ? "page previews" : "remote images") + " are off — set [remote] " + key + " = \"ask\" (or \"on\") in clipborg's config.toml", true);
            return;
        }
        if (!page && !Preview.imageUrls(e.content || "").length) {
            if (manual)
                root.setStatus("no remote images in this clip", false);
            return;
        }
        if (root.isFetching(e.id) || (!manual && root.remoteFetchFor(e.id)))
            return;
        if (!root.fetchSocket || !root.fetchSocket.connected) {
            if (manual)
                root.setStatus("fetch: the clipborg daemon is not reachable", true);
            return;
        }
        // Its own socket: a slow host holds up only this channel, never list/get.
        root.fetchQueue = root.fetchQueue.concat([{ id: e.id, manual: manual, page: page }]);
        const req = { op: "fetch", id: e.id, kind: page ? "page_thumb" : "image" };
        if (page) // the thumbnail takes the pane's shape
            req.viewport = { width: Math.max(1, Math.round(previewPane.width)), height: Math.max(1, Math.round(previewPane.height)) };
        root.fetchSocket.write(JSON.stringify(req) + "\n");
        root.fetchSocket.flush();
    }
    Loader {
        id: fetchLoader
        active: true
        sourceComponent: Socket {
            path: root.socketPath
            connected: true
            onError: error => {
                console.log("clipborg: fetch socket error", error);
                root.fetchQueue = []; // their replies are gone with the socket
                fetchRespawn.restart();
            }
            parser: SplitParser {
                splitMarker: "\n"
                onRead: function (line) {
                    let msg;
                    try {
                        msg = JSON.parse(line);
                    } catch (err) {
                        return;
                    }
                    const head = root.fetchQueue.length ? root.fetchQueue[0] : null;
                    root.fetchQueue = root.fetchQueue.slice(1);
                    if (!head)
                        return;
                    if (msg.error) {
                        root.setStatus("fetch: " + msg.error, true);
                        return;
                    }
                    const items = msg.items || [];
                    // no prototype: a clip URL like `__proto__` must not find anything here
                    const map = Object.create(null);
                    const refused = [];
                    let loaded = 0;
                    items.forEach(function (i) {
                        if (i.path) {
                            map[i.url] = i.path;
                            loaded++;
                        } else if (i.refused) {
                            refused.push(i.refused);
                        }
                    });
                    if (head.manual || refused.length)
                        root.setStatus(head.page ? Preview.pageSummary(items) : Preview.fetchSummary(loaded, refused), refused.length > 0);
                    root.remoteFetch = { id: head.id, items: items, map: map, page: msg.page || null };
                }
            }
        }
    }
    Timer {
        id: fetchRespawn
        interval: root.socketRespawnMs
        onTriggered: root.respawn(fetchLoader)
    }

    // ---- media: a local media file, or a URL clip's video/audio (`[remote] media = "ask"`) ----
    // Remote media is fetched only on Space / `:play` (the daemon runs yt-dlp and answers with a
    // cached file, or a stream URL with `media_delivery = "stream"`), on a socket of its own: a
    // download can take a while and must not hold up image fetches.
    property var mediaFetch: null     // { id, items } for the clip last fetched
    property int mediaFetchingId: -1
    // the clip whose player Space has opened; nothing is opened before that
    property int mediaArmedId: -1
    readonly property string remoteMediaMode: root.remote.media || "off"
    // the preview's player, when one is loaded (also what a `qs -p` probe drives)
    readonly property var mediaPlayer: mediaLoader.item
    // Shown in the status line from any pane (so an audio-only clip, with no video surface,
    // still says what it is doing): empty until Space / Ctrl+Space opened the selected clip.
    readonly property string mediaStateHint: {
        const p = root.mediaPlayer;
        const e = root.previewEntry;
        if (!p || !e || root.mediaArmedId !== e.id)
            return "";
        // Same text as the GPUI popup's `PlayState::hint`: nothing while it loads (Space was
        // pressed, it hasn't started), "ended" once it has run out, as Space replays it.
        // A file that can't be opened says so in the preview ("⚠ Could not open file");
        // "⏸ paused · Ctrl+Space play" under it would offer to play what can't play.
        if (p.loading || p.error)
            return "";
        if (p.playing)
            return "▶ playing · Ctrl+Space pause";
        return p.ended ? "■ ended · Ctrl+Space replay" : "⏸ paused · Ctrl+Space play";
    }
    function isMediaClip(e) {
        return !!e && e.id >= 0 && (!!Preview.localMedia(e) || (!!Preview.pageUrl(e) && root.remoteMediaMode === "ask"));
    }
    function mediaFetchFor(id) {
        return root.mediaFetch && root.mediaFetch.id === id ? root.mediaFetch : null;
    }
    // What the player plays for `e`: a local file, the cached download, or the stream; "" = none yet.
    function mediaSource(e) {
        if (!e)
            return "";
        const local = Preview.localMedia(e);
        if (local)
            return Preview.fileUri(local);
        const f = root.mediaFetchFor(e.id);
        const it = f && f.items.length ? f.items[0] : null;
        if (it && it.path)
            return Preview.fileUri(it.path);
        return it && it.stream ? it.stream : "";
    }
    function playMedia() {
        const e = root.previewEntry;
        if (!root.isMediaClip(e))
            return;
        if (root.mediaSource(e)) {
            if (root.mediaArmedId !== e.id) {
                // the first press opens it (only now: opening a stream is a network request)
                // and starts it once it has loaded
                root.mediaArmedId = e.id;
                if (mediaLoader.item)
                    mediaLoader.item.playWhenReady = true;
                else
                    root.setStatus("E: no media player — the QtMultimedia QML module is not installed", true);
                return;
            }
            if (mediaLoader.item)
                mediaLoader.item.togglePlay();
            return;
        }
        if (root.mediaFetchingId >= 0) {
            root.setStatus(root.mediaFetchingId === e.id ? "still fetching this clip's media…" : "still fetching another clip's media — one at a time", false);
            return;
        }
        if (!root.mediaSocket || !root.mediaSocket.connected) {
            root.setStatus("fetch: the clipborg daemon is not reachable", true);
            return;
        }
        root.mediaFetchingId = e.id;
        root.mediaSocket.write(JSON.stringify({ op: "fetch", id: e.id, kind: "media" }) + "\n");
        root.mediaSocket.flush();
    }
    readonly property var mediaSocket: mediaSockLoader.item
    Loader {
        id: mediaSockLoader
        active: true
        sourceComponent: Socket {
            path: root.socketPath
            connected: true
            onError: error => {
                console.log("clipborg: media socket error", error);
                root.mediaFetchingId = -1;
                mediaRespawn.restart();
            }
            parser: SplitParser {
                splitMarker: "\n"
                onRead: function (line) {
                    let msg;
                    try {
                        msg = JSON.parse(line);
                    } catch (err) {
                        return;
                    }
                    // one request in flight on this socket at a time, so this is its answer
                    const id = root.mediaFetchingId;
                    root.mediaFetchingId = -1;
                    if (msg.error) {
                        root.setStatus("media: " + msg.error, true);
                        return;
                    }
                    const items = msg.items || [];
                    root.mediaFetch = { id: id, items: items };
                    const it = items.length ? items[0] : null;
                    if (!it || !(it.path || it.stream)) {
                        root.setStatus("no media: " + (it && it.refused || "nothing came back"), true);
                        return;
                    }
                    // Space asked to play it: open it and start once loaded, if it is still the
                    // clip shown and the dialog is still up (the result stays cached in
                    // mediaFetch, so Space plays it at once after a reopen)
                    if (root.visible && root.previewEntry && root.previewEntry.id === id) {
                        root.mediaArmedId = id;
                        if (mediaLoader.item)
                            mediaLoader.item.playWhenReady = true;
                    }
                }
            }
        }
    }
    Timer {
        id: mediaRespawn
        interval: root.socketRespawnMs
        onTriggered: root.respawn(mediaSockLoader)
    }

    // ---- action sub-list (open in browser, edit, tmux, curl, ...) ----
    function openActions(id) {
        actionsForId = id;
        sendReq({
            kind: "actions"
        }, {
            op: "actions",
            id: id
        });
    }
    function closeActions() {
        actionsOpen = false;
        actionsList = [];
    }
    function runAction(actionId) {
        root.action({
            op: "act",
            id: actionsForId,
            action: actionId
        });
        closeActions();
        root.closeRequested();
    }

    // ---- llm prompt sub-list (Ctrl+L) ----
    function openLlm(id) {
        llmForId = id;
        llmCheckSeq += 1;
        llmInspecting = false;
        sendReq({
            kind: "llm_prompts"
        }, {
            op: "llm_prompts",
            id: id
        });
    }
    function closeLlm() {
        llmOpen = false;
        llmList = [];
    }
    // A greyed prompt (`available === false`) can't run: show its reason in the result overlay
    // — the same surface a run error uses — instead of dispatching a run that would only fail.
    // Returns true when it handled (blocked) the prompt. `h` (backend override) stays allowed as
    // a recovery path: picking a configured backend makes the run go through.
    function guardUnavailable(p) {
        if (!p || p.available !== false)
            return false;
        root.closeLlm();
        root.llmRunLabel = p.label || p.id;
        root.llmResultBody = p.reason || "this prompt can't run with the current config";
        root.llmResultEntryId = -1;
        root.llmResultCopied = false;
        root.llmRunning = false;
        root.llmResultOpen = true;
        return true;
    }
    // `h` on a prompt: ask the daemon which backends exist and which one this
    // prompt would resolve to, then let the user send this run somewhere else —
    // another harness, or a provider/model.
    function openLlmBackend(promptId, label, mode) {
        // An `inspect` still in flight from Enter belongs to the prompt's own backend: drop
        // its reply, or it would start that run under the picker.
        llmCheckSeq += 1;
        llmInspecting = false;
        llmPendingPrompt = promptId;
        llmPendingLabel = label || promptId;
        llmPendingMode = mode || "";
        sendReq({
            kind: "llm_backends"
        }, {
            op: "llm_backends",
            prompt: promptId
        });
    }
    function closeLlmBackend() {
        llmBackendOpen = false;
        llmBackendList = [];
    }
    // Where a run goes, as the daemon reports it: "provider/model · remote", "… · local",
    // or "harness <name>". `backend` is an `llm_backends` row (an override) or null for the
    // prompt's own; "" when an older daemon sent no `backend`/`locality`.
    function llmCue(p, backend) {
        const c = root.llmCueParts(p, backend);
        return c ? c.target + c.tail : "";
    }
    // llmCue in two parts (clipborg_ipc::cue_parts): the target, which a narrow row may cut
    // with "…", and the " · locality" tail, which must always show. null with no cue.
    // Two Rust rules are copied here: "harness <label>" is clipborg_ipc::harness_target, and
    // no " · locality" for a harness is clipborg_ipc::Locality::shows_in_cue. Change one,
    // change the other.
    function llmCueParts(p, backend) {
        let target = "", locality = "";
        if (backend) {
            target = backend.kind === "harness" ? "harness " + backend.label : backend.key;
            locality = backend.locality || "";
        } else if (p) {
            target = p.backend || "";
            locality = p.locality || "";
        }
        if (!target)
            return null;
        return { target: target, tail: (locality && locality !== "harness") ? " · " + locality : "" };
    }
    function llmPrompt(promptId) {
        return root.llmList.find(x => x.id === promptId) || null;
    }
    // `backend` is one row from `llm_backends` ({kind, key, label, locality}), or null
    // for the prompt's own backend. A run whose backend isn't known to be local (remote,
    // a harness — which may call a remote API itself — or an older daemon that doesn't
    // say) asks the daemon (`inspect`) first; a credential-shaped clip, or one that
    // couldn't be checked, gets the y-only confirm. Same rule as
    // `clipborg_ipc::Locality::needs_secret_confirm`.
    function runLlm(promptId, label, mode, backend) {
        if (root.llmInspecting)
            return;
        const id = root.llmForId;
        const p = root.llmPrompt(promptId);
        const locality = backend ? backend.locality : (p ? p.locality : undefined);
        if (locality === "local") {
            root.startLlm(id, promptId, label, mode, backend);
            return;
        }
        const target = root.llmCue(p, backend);
        root.llmCheckSeq += 1;
        const token = root.llmCheckSeq;
        // Set only once the request is queued: a down socket drops it, and its callback
        // would never clear the flag.
        root.llmInspecting = root.sendReq({
            kind: "inspect",
            cb: msg => {
                if (token === root.llmCheckSeq)
                    root.llmInspecting = false;
                // Drop a reply that no longer belongs to what is on screen: a newer check
                // or a reopen, another clip, or the list closed (Esc) while it was in flight.
                if (token !== root.llmCheckSeq || id !== root.llmForId || !(root.llmOpen || root.llmBackendOpen))
                    return;
                let reason = "";
                if (msg.error !== undefined)
                    reason = "couldn't be checked for secrets";
                else if (msg.secret)
                    reason = "looks like a credential (" + msg.secret + ")";
                if (reason.length) {
                    root.closeLlm();
                    root.closeLlmBackend();
                    root.llmConfirm = {
                        id: id,
                        promptId: promptId,
                        label: label || promptId,
                        mode: mode || "",
                        backend: backend,
                        reason: reason,
                        target: target
                    };
                } else {
                    root.startLlm(id, promptId, label, mode, backend);
                }
            }
        }, {
            op: "inspect",
            id: id
        });
    }
    function llmConfirmKey(e) {
        const c = root.llmConfirm;
        root.llmConfirm = null;
        if (e.key === Qt.Key_Y && !(e.modifiers & (Qt.ControlModifier | Qt.AltModifier | Qt.ShiftModifier)))
            root.startLlm(c.id, c.promptId, c.label, c.mode, c.backend, c.target);
        else
            root.setStatus("not sent", false);
    }
    // Which request field the key goes in is the only thing `kind` is for: a harness id
    // and an `api` spec are different backends, and the daemon rejects a prompt that
    // names both. `cue` is passed when the prompt list is already gone (the confirm).
    // `id` is the clip that was checked, never re-read from `llmForId` here.
    function startLlm(id, promptId, label, mode, backend, cue) {
        // Fired on the dedicated llmSocket, not `socket`: a run holds its connection
        // for the whole completion, which would stall list/get/actions if it shared
        // the main socket. That dedicated socket is also why there is no reqQueue
        // here to keep a descriptor at the head of — one run, one channel, and the
        // frames are self-describing.
        //
        // `llm_stream` answers with delta frames and one final `done`; the blocking
        // `llm` op is kept for tmux, which has nothing to stream (the conversation
        // lives in the session, not on this socket).
        const req = {
            op: mode === "tmux" ? "llm" : "llm_stream",
            id: id,
            prompt: promptId
        };
        if (mode)
            req.mode = mode;
        if (backend && backend.kind === "harness")
            req.harness = backend.key;
        else if (backend && backend.kind === "api")
            req.api = backend.key;
        const where = cue !== undefined ? cue : root.llmCue(root.llmPrompt(promptId), backend);
        root.llmRunLabel = (label || promptId) + (where ? " — " + where : "") + (mode === "tmux" ? "  ·  tmux" : "");
        root.llmResultBody = "";
        root.llmResultEntryId = -1;
        root.llmResultCopied = false;
        root.llmRunning = true;
        closeLlm();
        closeLlmBackend();
        if (!root.llmSocket || !root.llmSocket.connected) {
            root.llmRunning = false;
            root.llmResultBody = "the clipborg daemon isn't reachable";
            root.llmResultOpen = true;
            return;
        }
        root.llmResultOpen = true; // stay open and show progress, then the answer
        root.llmSocket.write(JSON.stringify(req) + "\n");
        root.llmSocket.flush();
    }
    // `i` in the result view — the answer only lives in this dialog until it's
    // stored (clipborg's insert_result defaults to false).
    function insertLlmResult() {
        if (root.llmResultEntryId > 0 || !root.llmResultBody)
            return;
        sendReq({
            kind: "llm_insert"
        }, {
            op: "llm_insert",
            text: root.llmResultBody
        });
    }
    function copyLlmResult() {
        if (!root.llmResultBody)
            return;
        Quickshell.execDetached(["wl-copy", "--", root.llmResultBody]);
        root.llmResultCopied = true;
    }
    function closeLlmResult() {
        llmResultOpen = false;
        llmRunning = false;
        llmResultBody = "";
        llmResultEntryId = -1;
        llmResultCopied = false;
    }

    // Dedicated channel for the blocking `llm` op, and where its outcome comes back.
    Loader {
        id: llmLoader
        active: true
        sourceComponent: Socket {
            path: root.socketPath
            connected: true
            onError: error => {
                console.log("clipborg: llm socket error", error);
                // if this fires mid-run the harness's answer is gone with the socket —
                // say so rather than leaving the spinner up forever
                if (root.llmRunning) {
                    root.llmRunning = false;
                    root.llmResultBody = "the clipborg daemon went away while the harness was running";
                    root.llmResultOpen = true;
                }
                llmRespawn.restart();
            }
            parser: SplitParser {
                splitMarker: "\n"
                onRead: function (line) {
                    let msg;
                    try {
                        msg = JSON.parse(line);
                    } catch (e) {
                        return;
                    }
                    // `llm_stream` frames: deltas append as they arrive, and exactly
                    // one `done` ends the run — including after an error, so the
                    // spinner can never be left up by a stream that just stops.
                    if (msg.event === "delta") {
                        root.llmResultBody += msg.text || "";
                        return;
                    }
                    if (msg.event === "error") {
                        root.llmResultBody += (root.llmResultBody ? "\n\n" : "") + "error: " + msg.message;
                        return;
                    }
                    if (msg.event === "done") {
                        root.llmRunning = false;
                        if (!root.llmResultBody)
                            root.llmResultBody = "(empty result)";
                        root.llmResultEntryId = msg.entry_id || -1;
                        root.llmResultCopied = !!msg.copied;
                        root.llmResultOpen = true;
                        return;
                    }
                    // Everything below is the blocking `llm` op, still used for tmux.
                    if (msg.error) {
                        root.llmRunning = false;
                        root.llmResultBody = "error: " + msg.error;
                        root.llmResultOpen = true;
                    } else if (msg.tmux_session) {
                        // background mode — nothing to display here; point the user at the
                        // session instead of silently stranding it.
                        root.closeLlmResult();
                        Quickshell.execDetached(["notify-send", "-a", "clipborg", "LLM running in tmux", "tmux attach -t " + msg.tmux_session]);
                        root.closeRequested();
                    } else {
                        // capture mode: the op carries the harness text, so the answer is
                        // shown whether or not clipborg stored it. entry_id is set only
                        // when an `insert_result = true` prompt auto-inserted it.
                        root.llmRunning = false;
                        root.llmResultBody = msg.output || "(empty result)";
                        root.llmResultEntryId = msg.entry_id || -1;
                        root.llmResultCopied = !!msg.copied;
                        root.llmResultOpen = true;
                    }
                }
            }
        }
    }
    Timer {
        id: llmRespawn
        interval: root.socketRespawnMs
        onTriggered: root.respawn(llmLoader)
    }

    // ---- row shaping + tree building + selection preservation across a requery ----
    function pinBadge(pinMode) {
        switch (pinMode) {
        case "forever": return "📌";
        case "until": return "⏳";
        case "session": return "🕐";
        default: return "";
        }
    }
    function glyph(category) {
        switch (category) {
        case "url": return "";
        case "color": return "";
        case "email": return "";
        case "file-path": return "";
        case "code": return "";
        case "files": return "";
        case "image": return "";
        default: return "";
        }
    }
    // ---- app icons ----
    // The toplevel protocol carries no icon, so an entry's icon is a freedesktop
    // lookup: app_class (a Wayland app_id) -> .desktop entry -> Icon= -> icon theme.
    //
    // DesktopEntries populates *asynchronously*, and the scan only starts once
    // something BINDS to `.applications` — calling heuristicLookup() imperatively
    // never kicks it off and returns null forever. This binding is what starts it.
    readonly property var desktopEntries: DesktopEntries.applications ? DesktopEntries.applications.values : []

    // The scan streams in one entry at a time (~170 change signals). Re-resolving
    // every visible row on each of those is pointless, so icons resolve against a
    // generation counter that settles once the scan goes quiet.
    property int iconGeneration: 0
    property var iconCache: ({})
    onDesktopEntriesChanged: iconSettle.restart()
    Timer {
        id: iconSettle
        interval: 120
        onTriggered: {
            // Lookups made before the scan finished cached a miss — drop them.
            root.iconCache = ({});
            root.iconGeneration++;
        }
    }

    /// app_class -> themed icon path, "" when nothing resolves (caller falls back
    /// to the category glyph). `generation` is unused except as the binding
    /// dependency that re-runs delegates when the entry scan lands — don't drop it.
    function appIconPath(appClass, generation) {
        if (!appClass)
            return "";
        if (appClass in root.iconCache)
            return root.iconCache[appClass];
        // heuristicLookup is the lenient matcher: app_ids and desktop-file ids
        // disagree on case and reverse-DNS prefixes. The entry's Icon= is what we
        // want, NOT the app_id — e.g. app_id `brave-browser` has icon `brave-desktop`,
        // and the icon theme has nothing named `brave-browser`.
        const entry = DesktopEntries.heuristicLookup(appClass);
        const name = entry && entry.icon ? entry.icon : appClass;
        // check=true returns "" instead of a broken path when the theme has no icon.
        const path = Quickshell.iconPath(name, true);
        root.iconCache[appClass] = path;
        return path;
    }
    function itemRow(c) {
        const pinMode = c.pin_mode || "none";
        const badge = root.pinBadge(pinMode);
        return {
            kind: "clip",
            id: c.id,
            label: Preview.entryTitle(c) || c.preview,
            preview: c.preview, // the URL head, for grouping by site (label may be a title)
            sub: (badge.length ? badge + "  " : "") + (Preview.metaValue(c, "subcategory") || c.category) + (c.use_count > 1 ? "  ·  x" + c.use_count : "")
                + (c.tags && c.tags.length ? "  ·  " + Preview.tagLine(c.tags) : ""),
            category: c.category,
            pin_mode: pinMode,
            app_class: c.app_class || "",
            window_title: c.window_title || "",
            ckind: c.kind,
            image_path: c.image_path
        };
    }
    // Flat mode has no headers; tree mode's headers are real, selectable rows
    // (so hjkl-equivalents can collapse/expand "the node at the cursor").
    function nextSelectable(idx, dir) {
        if (!root.results.length)
            return idx;
        return Math.min(Math.max(idx + dir, 0), root.results.length - 1);
    }
    // A live nvim register, as a row. No id: it isn't an entry, and Enter copies the text
    // straight through `copy_text` rather than touching the db.
    function registerRow(r) {
        return {
            kind: "register",
            key: "reg:" + r.register,
            label: r.preview,
            sub: "register  \"" + r.register,
            register: r.register,
            content: r.content
        };
    }

    // Hostname of a url, for the urls tab's site headers. Mirrors `categorize::host_of` in
    // the daemon (scheme, userinfo, port and a leading `www.` all dropped) so the two
    // front-ends agree on what counts as "the same site". Reads the preview, which always
    // holds the head of the url — `list` payloads carry no content.
    function hostOf(url) {
        const at = (url || "").indexOf("://");
        if (at < 0)
            return null;
        let authority = url.slice(at + 3).split(/[\/?#]/)[0];
        if (!authority.length)
            return null;
        const cred = authority.lastIndexOf("@");
        if (cred >= 0)
            authority = authority.slice(cred + 1);
        let host;
        if (authority.startsWith("[")) {
            // ipv6 literal: it ends at the bracket, anything after that is the port
            const close = authority.indexOf("]");
            host = close < 0 ? authority : authority.slice(0, close + 1);
        } else {
            const colon = authority.lastIndexOf(":");
            const port = colon < 0 ? null : authority.slice(colon + 1);
            host = (port !== null && /^\d*$/.test(port)) ? authority.slice(0, colon) : authority;
        }
        host = host.toLowerCase();
        if (host.startsWith("www."))
            host = host.slice(4);
        return host.length ? host : null;
    }
    readonly property string noHost: "(no site)"

    function rebuild() {
        const prevItem = root.results[list.currentIndex];
        let out = [];
        if (root.tab.registers) {
            for (const r of root.registerData)
                out.push(root.registerRow(r));
        } else if (root.treeMode && root.tab.byHost) {
            // site -> url. One level, so no window-header equivalent.
            let prevHost = null;
            for (const c of root.clipData) {
                const host = root.hostOf(c.preview) || root.noHost;
                const key = "host:" + host;
                if (key !== prevHost) {
                    out.push({
                        kind: "header-host",
                        key: key,
                        label: host,
                        collapsed: !!root.collapsed[key]
                    });
                    prevHost = key;
                }
                if (root.collapsed[key])
                    continue;
                out.push(root.itemRow(c));
            }
        } else if (root.treeMode) {
            let prevApp = null;
            let prevWin = null;
            for (const c of root.clipData) {
                const appKey = c.app_class || "";
                if (appKey !== prevApp) {
                    out.push({
                        kind: "header-app",
                        key: appKey,
                        label: c.app_class ? c.app_class : "(unknown app)",
                        collapsed: !!root.collapsed[appKey]
                    });
                    prevApp = appKey;
                    prevWin = null;
                }
                if (root.collapsed[appKey])
                    continue;
                const winKey = appKey + "|||" + (c.window_title || "");
                if (winKey !== prevWin) {
                    out.push({
                        kind: "header-window",
                        key: winKey,
                        label: c.window_title ? c.window_title : "(no title)",
                        collapsed: !!root.collapsed[winKey]
                    });
                    prevWin = winKey;
                }
                if (root.collapsed[winKey])
                    continue;
                out.push(root.itemRow(c));
            }
        } else {
            for (const c of root.clipData)
                out.push(root.itemRow(c));
        }
        root.results = out;
        const key = prevItem ? (prevItem.kind === "clip" ? "id:" + prevItem.id : "key:" + prevItem.key) : null;
        const idx = key ? out.findIndex(r => (r.kind === "clip" ? "id:" + r.id : "key:" + r.key) === key) : -1;
        list.currentIndex = idx >= 0 ? idx : (out.length ? root.nextSelectable(-1, 1) : -1);
    }

    // "24h" / "30m" / "90s" -> seconds, or null if unparseable.
    function parseDurationSecs(s) {
        const m = /^([0-9]+)([smhdw])$/.exec((s || "").trim());
        if (!m)
            return null;
        const mult = {
            s: 1,
            m: 60,
            h: 3600,
            d: 86400,
            w: 604800
        }[m[2]];
        return parseInt(m[1], 10) * mult;
    }

    // ---- tree mode: collapse/expand at cursor (Alt+H/Alt+L), all (Alt+M/Alt+R) ----
    function collapseOrUp() {
        const item = root.results[list.currentIndex];
        if (!item)
            return;
        if (root.isHeader(item)) {
            if (!item.collapsed) {
                root.collapsed[item.key] = true;
                root.rebuild();
                const idx = root.results.findIndex(r => r.key === item.key);
                if (idx >= 0)
                    list.currentIndex = idx;
                return;
            }
            if (item.kind === "header-window") {
                const appKey = item.key.split("|||")[0];
                const idx = root.results.findIndex(r => r.kind === "header-app" && r.key === appKey);
                if (idx >= 0)
                    list.currentIndex = idx;
            }
        } else if (item.kind === "clip") {
            // jump to the header this row sits under, whichever kind that is
            const wKey = root.tab.byHost
                ? "host:" + (root.hostOf(item.preview || item.label) || root.noHost)
                : item.app_class + "|||" + item.window_title;
            const idx = root.results.findIndex(r => root.isHeader(r) && r.key === wKey);
            if (idx >= 0)
                list.currentIndex = idx;
        }
    }
    function isHeader(r) {
        return !!r && (r.kind === "header-app" || r.kind === "header-window" || r.kind === "header-host");
    }
    function expandOrInto() {
        const item = root.results[list.currentIndex];
        if (!item)
            return;
        if (root.isHeader(item)) {
            if (item.collapsed) {
                delete root.collapsed[item.key];
                root.rebuild();
                const idx = root.results.findIndex(r => r.key === item.key);
                if (idx >= 0)
                    list.currentIndex = idx;
            } else {
                list.currentIndex = root.nextSelectable(list.currentIndex, 1);
            }
        }
    }
    function expandAll() {
        root.collapsed = {};
        root.rebuild();
    }
    function collapseAll() {
        const c = {};
        for (const e of root.clipData) {
            if (root.tab.byHost)
                c["host:" + (root.hostOf(e.preview) || root.noHost)] = true;
            else
                c[e.app_class || ""] = true;
        }
        root.collapsed = c;
        root.rebuild();
    }

    // Every key the dialog handles, in one function: `input` is the only item that ever has
    // keyboard focus (see the keyboardFocus note at the top), and its Keys.onPressed just
    // forwards here. Being a plain function also lets a headless probe drive it with
    // synthetic events, without a keyboard grab or injecting keys into the desktop.
    function handleKey(e) {
        // The command line, once open, takes every key until it closes.
        if (root.cmdOpen) {
            root.cmdlineKey(e);
            e.accepted = true;
            return;
        }
        // vim: a message stays up until the next key
        root.statusMsg = "";
        if (root.shellPending) {
            root.shellConfirmKey(e);
            e.accepted = true;
            return;
        }
        if (root.llmConfirm) {
            root.llmConfirmKey(e);
            e.accepted = true;
            return;
        }
        if (root.settingsOpen) {
            root.settingsKey(e);
            e.accepted = true;
            return;
        }
        if (root.actionsOpen) {
            // action sub-list steals all input until closed
            if (e.key === Qt.Key_Escape) {
                root.closeActions();
            } else if (e.key === Qt.Key_Down || (e.key === Qt.Key_N && (e.modifiers & Qt.ControlModifier))) {
                root.actionsIndex = Math.min(root.actionsIndex + 1, root.actionsList.length - 1);
            } else if (e.key === Qt.Key_Up || (e.key === Qt.Key_P && (e.modifiers & Qt.ControlModifier))) {
                root.actionsIndex = Math.max(root.actionsIndex - 1, 0);
            } else if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
                const act = root.actionsList[root.actionsIndex];
                if (act)
                    root.runAction(act.id);
            }
            e.accepted = true;
            return;
        }
        if (root.llmResultOpen) {
            // llm result view: c/Enter copies the answer, i stores it as
            // an entry, Esc dismisses (and drops it), j/k scroll.
            const rf = llmResultFlick;
            if (e.key === Qt.Key_Escape) {
                root.closeLlmResult();
            } else if (e.key === Qt.Key_C || e.key === Qt.Key_Y) {
                root.copyLlmResult();
            } else if (e.key === Qt.Key_I) {
                root.insertLlmResult();
            } else if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
                root.copyLlmResult();
                root.closeLlmResult();
                root.closeRequested();
            } else if (e.key === Qt.Key_J || e.key === Qt.Key_Down) {
                rf.contentY = Math.min(rf.contentY + 40, Math.max(0, rf.contentHeight - rf.height));
            } else if (e.key === Qt.Key_K || e.key === Qt.Key_Up) {
                rf.contentY = Math.max(rf.contentY - 40, 0);
            } else if (e.key === Qt.Key_PageDown || (e.key === Qt.Key_D && (e.modifiers & Qt.ControlModifier))) {
                rf.contentY = Math.min(rf.contentY + rf.height * 0.9, Math.max(0, rf.contentHeight - rf.height));
            } else if (e.key === Qt.Key_PageUp || (e.key === Qt.Key_U && (e.modifiers & Qt.ControlModifier))) {
                rf.contentY = Math.max(rf.contentY - rf.height * 0.9, 0);
            }
            e.accepted = true;
            return;
        }
        if (root.llmBackendOpen) {
            // harness override sub-list — Enter fires the pending run
            if (e.key === Qt.Key_Escape) {
                root.closeLlmBackend();
            } else if (e.key === Qt.Key_Down || e.key === Qt.Key_J || (e.key === Qt.Key_N && (e.modifiers & Qt.ControlModifier))) {
                root.llmBackendIndex = Math.min(root.llmBackendIndex + 1, root.llmBackendList.length - 1);
            } else if (e.key === Qt.Key_Up || e.key === Qt.Key_K || (e.key === Qt.Key_P && (e.modifiers & Qt.ControlModifier))) {
                root.llmBackendIndex = Math.max(root.llmBackendIndex - 1, 0);
            } else if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
                const b = root.llmBackendList[root.llmBackendIndex];
                if (b)
                    root.runLlm(root.llmPendingPrompt, root.llmPendingLabel, root.llmPendingMode, b);
            }
            e.accepted = true;
            return;
        }
        if (root.llmOpen) {
            // llm prompt sub-list steals all input until closed
            const p = root.llmList[root.llmIndex];
            if (e.key === Qt.Key_Escape) {
                root.closeLlm();
            } else if (e.key === Qt.Key_Down || (e.key === Qt.Key_N && (e.modifiers & Qt.ControlModifier))) {
                root.llmIndex = Math.min(root.llmIndex + 1, root.llmList.length - 1);
            } else if (e.key === Qt.Key_Up || (e.key === Qt.Key_P && (e.modifiers & Qt.ControlModifier))) {
                root.llmIndex = Math.max(root.llmIndex - 1, 0);
            } else if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
                if (p && !root.guardUnavailable(p))
                    root.runLlm(p.id, p.label, "", null);
            } else if (e.key === Qt.Key_T) {
                // background tmux session — the answer lands in the
                // session, not here
                if (p && root.features.llm.tmux && !root.guardUnavailable(p))
                    root.runLlm(p.id, p.label, "tmux", null);
            } else if (e.key === Qt.Key_H) {
                // No picker when the backend override is off: the prompt runs
                // on the backend it configures, and nothing else is offered.
                if (p && root.features.llm.backend_picker)
                    root.openLlmBackend(p.id, p.label, "");
            }
            e.accepted = true;
            return;
        }
        if (root.pinDurationOpen) {
            if (e.key === Qt.Key_Escape) {
                root.pinDurationOpen = false;
            } else if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
                const secs = root.parseDurationSecs(root.pinDurationBuf);
                if (secs !== null) {
                    root.action({
                        op: "pin",
                        id: root.pinDurationFor,
                        pin_mode: "until",
                        expires_at: Math.floor(Date.now() / 1000) + secs
                    });
                    root.pinDurationOpen = false;
                }
            } else if (e.key === Qt.Key_Backspace) {
                root.pinDurationBuf = root.pinDurationBuf.slice(0, -1);
            } else if (e.text && e.text.length) {
                root.pinDurationBuf += e.text;
            }
            e.accepted = true;
            return;
        }
        if (root.pinPickerOpen) {
            if (e.key === Qt.Key_Escape) {
                root.pinPickerOpen = false;
            } else if (e.key === Qt.Key_Down || e.key === Qt.Key_J) {
                root.pinPickerIndex = Math.min(root.pinPickerIndex + 1, root.pinModes.length - 1);
            } else if (e.key === Qt.Key_Up || e.key === Qt.Key_K) {
                root.pinPickerIndex = Math.max(root.pinPickerIndex - 1, 0);
            } else if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
                const mode = root.pinModes[root.pinPickerIndex];
                root.pinPickerOpen = false;
                if (mode === "until") {
                    root.pinDurationFor = root.pinPickerFor.id;
                    root.pinDurationBuf = "";
                    root.pinDurationOpen = true;
                } else {
                    root.action({
                        op: "pin",
                        id: root.pinPickerFor.id,
                        pin_mode: mode
                    });
                }
            }
            e.accepted = true;
            return;
        }
        if (root.appConfirmOpen) {
            // only `y` deletes; any other key (Esc included) cancels
            if (e.key === Qt.Key_Y && !(e.modifiers & (Qt.ControlModifier | Qt.AltModifier))) {
                const app = root.appConfirmApp;
                root.sendReq({
                    kind: "delete",
                    cb: function (msg) {
                        if (msg.error)
                            root.setStatus(msg.error, true);
                        else
                            root.setStatus("deleted " + (msg.deleted || 0) + " from " + app, false);
                    }
                }, {
                    op: "delete",
                    app: app
                });
            }
            root.appConfirmOpen = false;
            e.accepted = true;
            return;
        }
        if (root.bulkConfirmOpen) {
            // only `y`: Enter opened this prompt, so a repeated Enter must not confirm it
            if (e.key === Qt.Key_Y && !(e.modifiers & (Qt.ControlModifier | Qt.AltModifier))) {
                root.action({
                    op: "delete",
                    ids: root.bulkConfirmIds
                });
                root.bulkMode = false;
                root.bulkSelected = {};
            }
            root.bulkConfirmOpen = false;
            e.accepted = true;
            return;
        }
        if (root.bulkMode) {
            if (e.key === Qt.Key_Escape) {
                root.bulkMode = false;
                root.bulkSelected = {};
            } else if (e.key === Qt.Key_Space) {
                const item = root.results[list.currentIndex];
                if (item && item.kind === "clip") {
                    const sel = Object.assign({}, root.bulkSelected);
                    if (sel[item.id])
                        delete sel[item.id];
                    else
                        sel[item.id] = true;
                    root.bulkSelected = sel;
                }
            } else if (e.key === Qt.Key_A && (e.modifiers & Qt.ShiftModifier)) {
                root.bulkSelected = {};
            } else if (e.key === Qt.Key_A) {
                const sel = {};
                for (const r of root.results)
                    if (r.kind === "clip")
                        sel[r.id] = true;
                root.bulkSelected = sel;
            } else if (e.key === Qt.Key_Down || e.key === Qt.Key_Up) {
                list.currentIndex = root.nextSelectable(list.currentIndex, e.key === Qt.Key_Down ? 1 : -1);
            } else if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
                const ids = Object.keys(root.bulkSelected).map(Number);
                if (ids.length) {
                    root.bulkConfirmIds = ids;
                    root.bulkConfirmOpen = true;
                }
            }
            e.accepted = true;
            return;
        }
        if (e.key === Qt.Key_Escape) {
            root.closeRequested();
            e.accepted = true;
            return;
        }
        // Tab / Shift-Tab cycle filter -> list -> preview (the preview only when it's shown).
        if ((e.key === Qt.Key_Tab || e.key === Qt.Key_Backtab) && !(e.modifiers & (Qt.ControlModifier | Qt.AltModifier))) {
            root.cycleFocus(e.key === Qt.Key_Backtab || (e.modifiers & Qt.ShiftModifier) ? -1 : 1);
            e.accepted = true;
            return;
        }
        // `:` opens the command line, as in vim — from the list, the preview, or an empty
        // search field. Mid-search it is just a character (`foo:bar` still searches).
        if (e.text === ":" && !(e.modifiers & (Qt.ControlModifier | Qt.AltModifier)) && (root.focusPane !== "filter" || input.text === "")) {
            root.openCmdline();
            e.accepted = true;
            return;
        }
        // Ctrl+I loads the previewed clip's remote images, from any pane: it is the preview
        // it acts on.
        if (e.key === Qt.Key_I && (e.modifiers & Qt.ControlModifier) && !(e.modifiers & Qt.AltModifier)) {
            root.fetchRemote(true);
            e.accepted = true;
            return;
        }
        // Ctrl+Space plays / pauses the selected media clip from any pane (the same action as
        // Space in the preview). With no media clip it is still eaten, so the filter types no
        // space.
        if (e.key === Qt.Key_Space && (e.modifiers & Qt.ControlModifier) && !(e.modifiers & (Qt.AltModifier | Qt.ShiftModifier))) {
            // previewEntry keeps the previous clip until the new one's get returns: only act
            // once it is the selected clip's
            if (root.previewForId === root.selectedId && root.isMediaClip(root.previewEntry))
                root.playMedia();
            e.accepted = true;
            return;
        }
        // A media clip in the preview: Space play/pause (fetching remote media first, when
        // `[remote] media = "ask"`), ←/→ seek 5 s, m mute — the GPUI popup's keys.
        if (root.focusPane === "preview" && root.isMediaClip(root.previewEntry) && !(e.modifiers & (Qt.ControlModifier | Qt.AltModifier))) {
            if (e.key === Qt.Key_Space) {
                root.playMedia();
                e.accepted = true;
                return;
            }
            const p = mediaLoader.item;
            if (p && (e.key === Qt.Key_Left || e.key === Qt.Key_Right)) {
                p.seek(e.key === Qt.Key_Left ? -5000 : 5000);
                e.accepted = true;
                return;
            }
            if (p && e.key === Qt.Key_M) {
                p.toggleMute();
                e.accepted = true;
                return;
            }
        }
        if (root.focusPane === "preview") {
            // preview has focus: j/k/PgUp/PgDn/^d/^u/g/G scroll the flickable and nothing
            // else fires — list-mutating keys only act on the list.
            const fl = previewFlick;
            const page = fl.height * 0.9;
            if (e.key === Qt.Key_J || e.key === Qt.Key_Down) {
                fl.contentY = Math.min(fl.contentY + 40, Math.max(0, fl.contentHeight - fl.height));
            } else if (e.key === Qt.Key_K || e.key === Qt.Key_Up) {
                fl.contentY = Math.max(fl.contentY - 40, 0);
            } else if (e.key === Qt.Key_PageDown || (e.key === Qt.Key_D && (e.modifiers & Qt.ControlModifier))) {
                fl.contentY = Math.min(fl.contentY + page, Math.max(0, fl.contentHeight - fl.height));
            } else if (e.key === Qt.Key_PageUp || (e.key === Qt.Key_U && (e.modifiers & Qt.ControlModifier))) {
                fl.contentY = Math.max(fl.contentY - page, 0);
            } else if (e.key === Qt.Key_G && (e.modifiers & Qt.ShiftModifier)) {
                fl.contentY = Math.max(0, fl.contentHeight - fl.height);
            } else if (e.key === Qt.Key_G) {
                fl.contentY = 0;
            } else if (e.key === Qt.Key_Slash) {
                root.focusPane = "filter";
            }
            e.accepted = true;
            return;
        }
        // ---- list focus: vim keys. Only here, so they never eat a letter typed into the
        // search field. `gg` is two presses; anything in between cancels the pending `g`.
        const wasPendingG = root.pendingG;
        root.pendingG = false;
        const bare = !(e.modifiers & (Qt.ControlModifier | Qt.AltModifier));
        if (root.focusPane === "list" && bare) {
            if (e.key === Qt.Key_G && (e.modifiers & Qt.ShiftModifier)) {
                list.currentIndex = root.results.length - 1;
                e.accepted = true;
                return;
            } else if (e.key === Qt.Key_G) {
                if (wasPendingG)
                    list.currentIndex = root.results.length ? 0 : -1;
                else
                    root.pendingG = true;
                e.accepted = true;
                return;
            } else if (e.key === Qt.Key_J) {
                list.currentIndex = root.nextSelectable(list.currentIndex, 1);
                e.accepted = true;
                return;
            } else if (e.key === Qt.Key_K) {
                list.currentIndex = root.nextSelectable(list.currentIndex, -1);
                e.accepted = true;
                return;
            } else if (e.key === Qt.Key_Slash || e.key === Qt.Key_I) {
                root.focusPane = "filter";
                e.accepted = true;
                return;
            }
        }
        if (root.focusPane === "list" && e.key === Qt.Key_U && (e.modifiers & Qt.ControlModifier)) {
            // ^d is delete (as before); ^u has no other meaning in the list, so it pages
            list.currentIndex = root.nextSelectable(list.currentIndex, -10);
            e.accepted = true;
            return;
        }
        if (e.key === Qt.Key_Down || (e.key === Qt.Key_N && (e.modifiers & Qt.ControlModifier))) {
            list.currentIndex = root.nextSelectable(list.currentIndex, 1);
            e.accepted = true;
        } else if (e.key === Qt.Key_Up || (e.key === Qt.Key_P && (e.modifiers & Qt.ControlModifier) && !(e.modifiers & Qt.AltModifier))) {
            list.currentIndex = root.nextSelectable(list.currentIndex, -1);
            e.accepted = true;
        } else if (e.key === Qt.Key_PageDown) {
            list.currentIndex = root.nextSelectable(list.currentIndex, 10);
            e.accepted = true;
        } else if (e.key === Qt.Key_PageUp) {
            list.currentIndex = root.nextSelectable(list.currentIndex, -10);
            e.accepted = true;
        } else if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
            root.copyItem(root.results[list.currentIndex]);
            e.accepted = true;
        } else if ((e.modifiers & Qt.AltModifier) && e.key === Qt.Key_BracketRight) {
            root.switchTab((root.tabIndex + 1) % root.tabs.length);
            e.accepted = true;
        } else if ((e.modifiers & Qt.AltModifier) && e.key === Qt.Key_BracketLeft) {
            root.switchTab((root.tabIndex + root.tabs.length - 1) % root.tabs.length);
            e.accepted = true;
        } else if ((e.modifiers & Qt.AltModifier) && e.key >= Qt.Key_1 && e.key <= Qt.Key_9) {
            root.switchTab(e.key - Qt.Key_1);
            e.accepted = true;
        } else if (root.treeMode && e.key === Qt.Key_H && (e.modifiers & Qt.AltModifier)) {
            root.collapseOrUp();
            e.accepted = true;
        } else if (root.treeMode && e.key === Qt.Key_L && (e.modifiers & Qt.AltModifier)) {
            root.expandOrInto();
            e.accepted = true;
        } else if (e.key === Qt.Key_R && (e.modifiers & Qt.AltModifier)) {
            root.expandAll();
            e.accepted = true;
        } else if (e.key === Qt.Key_M && (e.modifiers & Qt.AltModifier)) {
            root.collapseAll();
            e.accepted = true;
        } else if (e.key === Qt.Key_T && (e.modifiers & Qt.ControlModifier)) {
            root.toggleTree();
            e.accepted = true;
        } else if (e.key === Qt.Key_X && (e.modifiers & Qt.ControlModifier) && (e.modifiers & Qt.ShiftModifier)) {
            root.bulkMode = !root.bulkMode;
            if (!root.bulkMode)
                root.bulkSelected = {};
            e.accepted = true;
        } else if (e.key === Qt.Key_D && (e.modifiers & Qt.ControlModifier) && (e.modifiers & Qt.ShiftModifier)) {
            const item = root.results[list.currentIndex];
            if (item && item.kind === "clip" && item.app_class) {
                const app = item.app_class;
                root.sendReq({
                    kind: "delete",
                    cb: function (msg) {
                        if (msg.error)
                            root.setStatus(msg.error, true);
                        else if (!msg.count)
                            root.setStatus("no unpinned clips from " + app, false);
                        else {
                            root.appConfirmApp = app;
                            root.appConfirmCount = msg.count;
                            root.appConfirmOpen = true;
                        }
                    }
                }, {
                    op: "delete",
                    app: app,
                    dry_run: true
                });
            }
            e.accepted = true;
        } else if (e.key === Qt.Key_D && (e.modifiers & Qt.ControlModifier)) {
            const item = root.results[list.currentIndex];
            if (item && item.kind === "clip")
                // The daemon's delete op takes `ids` (a list); a bare `id` is
                // read as "no filter" and refused.
                root.action({
                    op: "delete",
                    ids: [item.id]
                });
            e.accepted = true;
        } else if (e.key === Qt.Key_P && (e.modifiers & Qt.AltModifier)) {
            const item = root.results[list.currentIndex];
            if (root.features.pinning && item && item.kind === "clip") {
                root.pinPickerFor = item;
                root.pinPickerIndex = Math.max(0, root.pinModes.indexOf(item.pin_mode || "none"));
                root.pinPickerOpen = true;
            }
            e.accepted = true;
        } else if (e.key === Qt.Key_Comma && (e.modifiers & Qt.ControlModifier)) {
            root.openSettings();
            e.accepted = true;
        } else if (e.key === Qt.Key_A && (e.modifiers & Qt.ControlModifier)) {
            const item = root.results[list.currentIndex];
            if (root.features.actions && item && item.kind === "clip")
                root.openActions(item.id);
            e.accepted = true;
        } else if (e.key === Qt.Key_L && (e.modifiers & Qt.ControlModifier)) {
            const item = root.results[list.currentIndex];
            if (root.llmEnabled && item && item.kind === "clip")
                root.openLlm(item.id);
            e.accepted = true;
        } else if (root.focusPane === "list") {
            // Anything else in the list is swallowed: a stray letter mustn't type into a
            // search field that doesn't have (logical) focus.
            e.accepted = true;
        }
    }

    // ---- click-away to close ----
    Rectangle {
        anchors.fill: parent
        color: Qt.rgba(0, 0, 0, 0.55)
        opacity: root.visible ? 1 : 0
        Behavior on opacity {
            NumberAnimation {
                duration: theme.animMed
            }
        }
        MouseArea {
            anchors.fill: parent
            onClicked: root.closeRequested()
        }
    }

    Loader {
        active: root.boxUnderlay !== null
        sourceComponent: root.boxUnderlay
        anchors.top: box.bottom
        anchors.topMargin: 2
        anchors.horizontalCenter: box.horizontalCenter
        z: 1
    }

    Rectangle {
        id: box
        width: root.width * 0.72
        height: root.height * 0.78
        anchors.centerIn: parent
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, theme.surfaceOpacity)

        Loader {
            active: root.boxEffect !== null
            sourceComponent: root.boxEffect
            anchors.fill: parent
        }

        // swallow clicks so click-away doesn't fire inside the box
        MouseArea {
            anchors.fill: parent
        }

        Column {
            anchors.fill: parent
            anchors.margins: theme.pad
            spacing: theme.pad

            Rectangle {
                id: header
                width: parent.width
                height: Math.max(46, theme.fontSize + 33)
                color: Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.5)
                radius: theme.radius

                Rectangle {
                    anchors.bottom: parent.bottom
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.leftMargin: 6
                    anchors.rightMargin: 6
                    height: 2
                    radius: 1
                    color: theme.accent
                }

                // Wordmark. `brandIcon` renders immediately left of the name. By default it is
                // clipborg's icon from the icon theme (installed by assets/icons/install.sh);
                // when that isn't installed, or the host sets `brandIcon: null`, the row
                // simply collapses to the text.
                Row {
                    id: brand
                    anchors.left: parent.left
                    anchors.leftMargin: 14
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: 8

                    Loader {
                        sourceComponent: root.brandIcon
                        active: root.brandIcon !== null
                        // An empty icon (theme icon not installed) takes no space. Keyed on width,
                        // NOT `item.visible`: that is the item's *effective* visibility, which is
                        // false while this Loader is hidden — so it would hide itself forever.
                        visible: item !== null && item.width > 0
                        anchors.verticalCenter: parent.verticalCenter
                    }

                    Text {
                        text: "clipborg"
                        color: theme.accent
                        font.family: theme.fontUi
                        font.pixelSize: theme.fontSize
                        font.bold: true
                        anchors.verticalCenter: parent.verticalCenter
                    }
                }

                Rectangle {
                    id: brandRule
                    anchors.left: brand.right
                    anchors.leftMargin: 12
                    anchors.verticalCenter: parent.verticalCenter
                    width: 1
                    height: 18
                    color: Qt.rgba(theme.subtext.r, theme.subtext.g, theme.subtext.b, 0.5)
                }

                // ⚙ — the settings panel, for whoever reaches for the mouse first
                Text {
                    id: gear
                    anchors.right: parent.right
                    anchors.rightMargin: 12
                    anchors.verticalCenter: parent.verticalCenter
                    text: "⚙"
                    color: root.settingsOpen || gearHover.hovered ? theme.accent : theme.subtext
                    font.pixelSize: theme.fontSize + 2
                    HoverHandler {
                        id: gearHover
                    }
                    TapHandler {
                        onTapped: root.settingsOpen ? root.closeSettings() : root.openSettings()
                    }
                }

                Text {
                    id: countText
                    anchors.right: gear.left
                    anchors.rightMargin: 12
                    anchors.verticalCenter: parent.verticalCenter
                    text: root.results.length + (root.results.length === 1 ? " result" : " results")
                    color: theme.subtext
                    font.family: theme.fontMono
                    font.pixelSize: Math.max(12, theme.fontSize - 2)
                }

                TextField {
                    id: input
                    anchors.left: brandRule.right
                    anchors.right: countText.left
                    anchors.leftMargin: 12
                    anchors.rightMargin: 10
                    anchors.verticalCenter: parent.verticalCenter
                    placeholderText: root.tab.registers
                        ? "Live nvim registers  ·  Enter copies  ·  Alt+[ / Alt+] switch tab"
                        : root.treeMode
                        ? "Clipboard (tree)  ·  Alt+H/L fold  ·  Alt+R/M all  ·  Ctrl+T flat  ·  Ctrl+Shift+X bulk delete"
                        : "Search  ·  Enter copies  ·  Alt+[ ] tabs  ·  Ctrl+A actions  ·  Ctrl+L llm  ·  Ctrl+D delete  ·  Ctrl+T tree  ·  Alt+P pin"
                    color: theme.fg
                    font.family: theme.fontMono
                    font.pixelSize: theme.fontSize
                    background: Rectangle {
                        color: "transparent"
                    }
                    onTextChanged: {
                        root.query = text;
                        debounce.restart();
                    }
                    // Keyboard focus stays here whatever the pane; the caret shows only when
                    // typing would actually search.
                    cursorVisible: root.focusPane === "filter" && !root.cmdOpen
                    Keys.onPressed: e => root.handleKey(e)
                }
            }

            // Content-type tab bar. Clickable as well as keyed — a tab is the one control
            // here that a user is likely to reach for with the mouse, since it's the only
            // one whose target is visible without knowing a shortcut first.
            Row {
                id: tabBar
                width: parent.width
                height: Math.max(26, theme.fontSize + 13)
                spacing: 4

                Repeater {
                    model: root.tabs

                    Rectangle {
                        required property int index
                        required property var modelData
                        readonly property bool active: index === root.tabIndex

                        height: tabBar.height
                        width: tabLabel.implicitWidth + 20
                        radius: theme.radius
                        color: active
                            ? Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.18)
                            : (hover.hovered ? Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.6) : "transparent")

                        Text {
                            id: tabLabel
                            anchors.centerIn: parent
                            text: parent.modelData.label
                            color: parent.active ? theme.accent : theme.subtext
                            font.family: theme.fontUi
                            font.pixelSize: Math.max(12, theme.fontSize - 2)
                            font.bold: parent.active
                        }

                        // underline the active tab, so it still reads as selected for anyone
                        // who can't pick the accent tint out of the background
                        Rectangle {
                            visible: parent.active
                            anchors.bottom: parent.bottom
                            anchors.left: parent.left
                            anchors.right: parent.right
                            anchors.margins: 4
                            height: 2
                            radius: 1
                            color: theme.accent
                        }

                        HoverHandler {
                            id: hover
                        }
                        TapHandler {
                            onTapped: root.switchTab(parent.index)
                        }
                    }
                }
            }

            Row {
                width: parent.width
                height: parent.height - header.height - tabBar.height - statusBar.height - 3 * theme.pad
                spacing: theme.pad

                ListView {
                    id: list
                    width: root.settings.values.preview ? parent.width * 0.58 - theme.pad / 2 : parent.width
                    height: parent.height
                    clip: true
                    model: root.results
                    currentIndex: 0
                    // The empty state (`root.emptyState`), centred over the list. Parented to the
                    // ListView itself, not its scrolling content, and not a Row sibling, which
                    // would take width of its own.
                    Column {
                        parent: list
                        anchors.centerIn: parent
                        width: parent.width - 2 * theme.pad
                        spacing: 4
                        visible: root.emptyState !== null
                        Text {
                            width: parent.width
                            horizontalAlignment: Text.AlignHCenter
                            wrapMode: Text.Wrap
                            text: root.emptyState ? root.emptyState.title : ""
                            color: theme.fg
                            font.family: theme.fontMono
                            font.pixelSize: theme.fontSize
                        }
                        DimMono {
                            theme: root.theme
                            width: parent.width
                            horizontalAlignment: Text.AlignHCenter
                            wrapMode: Text.Wrap
                            text: root.emptyState ? root.emptyState.hint : ""
                            visible: text !== ""
                        }
                    }
                    // One highlight instance, owned by the ListView. A `highlightEffect`
                    // belongs here and nowhere else — putting an effect in the delegate
                    // builds a render node per row, so every scroll step pays for effects
                    // that are never visible.
                    // (Delegate reuse is deliberately NOT enabled: with a plain-array model the
                    // recycled delegates see `modelData === undefined` and spam binding errors.)
                    highlightFollowsCurrentItem: true
                    highlightMoveDuration: 0
                    highlightResizeDuration: 0
                    // j/k set `currentIndex` directly, and a ListView only auto-scrolls for keys
                    // it handles itself — without this the selection walks off the viewport and
                    // the visible window never catches up.
                    onCurrentIndexChanged: positionViewAtIndex(currentIndex, ListView.Contain)
                    highlight: Item {
                        width: list.width
                        Loader {
                            active: root.highlightEffect !== null
                            sourceComponent: root.highlightEffect
                            anchors.fill: parent
                        }
                        Rectangle {
                            anchors.fill: parent
                            visible: root.highlightEffect === null
                            radius: 4
                            color: Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.18)
                        }
                        Rectangle {
                            anchors.left: parent.left
                            anchors.leftMargin: 3
                            anchors.verticalCenter: parent.verticalCenter
                            width: 3
                            height: parent.height - 12
                            radius: 2
                            color: theme.accent
                        }
                    }
                    delegate: Rectangle {
                        id: del
                        readonly property bool isHeader: root.isHeader(modelData)
                        width: list.width
                        height: isHeader ? (modelData.kind === "header-window" ? Math.max(22, theme.fontSize + 9) : Math.max(26, theme.fontSize + 13)) : Math.max(44, Math.round(theme.fontSize * 3.4))
                        color: "transparent"
                        radius: 4

                        // app/window/site tree headers: fold arrow + app icon + label
                        Row {
                            id: headerRow
                            visible: del.isHeader
                            anchors.left: parent.left
                            anchors.leftMargin: modelData.kind === "header-window" ? 26 : 14
                            anchors.right: parent.right
                            anchors.rightMargin: 8
                            anchors.verticalCenter: parent.verticalCenter
                            spacing: 6

                            DimMono {
                                theme: root.theme
                                anchors.verticalCenter: parent.verticalCenter
                                text: modelData.collapsed ? "▸" : "▾"
                            }

                            // In tree mode the app header carries the icon and the clip
                            // rows nested under it don't repeat it.
                            Image {
                                id: headerIcon
                                anchors.verticalCenter: parent.verticalCenter
                                visible: source != ""
                                source: modelData.kind === "header-app" ? root.appIconPath(modelData.key, root.iconGeneration) : ""
                                width: 16
                                height: 16
                                sourceSize.width: 16
                                sourceSize.height: 16
                                fillMode: Image.PreserveAspectFit
                                asynchronous: true
                                smooth: true
                            }

                            // A site header has no app icon to carry — the site glyph stands in
                            // for one, so the header isn't just a bare hostname.
                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                visible: modelData.kind === "header-host"
                                text: "🔗"
                                font.pixelSize: Math.max(12, theme.fontSize - 3)
                            }

                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                width: headerRow.width - 12 - (headerIcon.visible ? 22 : 0)
                                text: modelData.label
                                color: theme.subtext
                                font.family: theme.fontMono
                                font.pixelSize: Math.max(12, theme.fontSize - 3)
                                font.bold: modelData.kind !== "header-window"
                                elide: Text.ElideRight
                            }
                        }

                        Row {
                            visible: !del.isHeader
                            anchors.verticalCenter: parent.verticalCenter
                            anchors.left: parent.left
                            anchors.right: parent.right
                            anchors.leftMargin: (modelData.kind === "clip" && root.treeMode) ? 28 : 14
                            anchors.rightMargin: 8
                            spacing: 10

                            Text {
                                visible: root.bulkMode && modelData.kind === "clip"
                                anchors.verticalCenter: parent.verticalCenter
                                text: root.bulkSelected[modelData.id] ? "☑" : "☐"
                                color: theme.accent
                                font.pixelSize: theme.fontSize
                            }

                            // Flat mode has no app header, so the row itself carries the
                            // app icon — otherwise nothing on the row says where the clip
                            // came from (`sub` is pin/category/use-count). Under a *site*
                            // header nothing says it either, so the icon stays there too.
                            Image {
                                id: rowAppIcon
                                anchors.verticalCenter: parent.verticalCenter
                                visible: source != ""
                                source: (modelData.kind === "clip" && (!root.treeMode || root.tab.byHost)) ? root.appIconPath(modelData.app_class, root.iconGeneration) : ""
                                width: 16
                                height: 16
                                sourceSize.width: 16
                                sourceSize.height: 16
                                fillMode: Image.PreserveAspectFit
                                asynchronous: true
                                smooth: true
                            }

                            Item {
                                width: 24
                                height: 24
                                anchors.verticalCenter: parent.verticalCenter
                                Image {
                                    id: thumb
                                    anchors.fill: parent
                                    visible: source != ""
                                    source: (modelData.kind === "clip" && modelData.ckind === "image" && modelData.image_path) ? "file://" + modelData.image_path : ""
                                    sourceSize.width: 24
                                    sourceSize.height: 24
                                    fillMode: Image.PreserveAspectFit
                                    asynchronous: true
                                    smooth: true
                                }
                                Text {
                                    anchors.centerIn: parent
                                    visible: !thumb.visible
                                    text: modelData.kind === "clip" ? root.glyph(modelData.category) : ""
                                    color: theme.accent
                                    font.family: theme.fontUi
                                    font.pixelSize: 16
                                }
                            }

                            Column {
                                width: parent.width - 38 - (rowAppIcon.visible ? 26 : 0)
                                anchors.verticalCenter: parent.verticalCenter
                                Text {
                                    text: modelData.label
                                    textFormat: Text.PlainText // a fetched title is not markup
                                    color: theme.fg
                                    font.family: theme.fontUi
                                    font.pixelSize: theme.fontSize
                                    elide: Text.ElideRight
                                    width: parent.width
                                }
                                Text {
                                    text: modelData.sub || ""
                                    textFormat: Text.PlainText
                                    visible: !!modelData.sub
                                    color: theme.subtext
                                    font.family: theme.fontUi
                                    font.pixelSize: Math.max(12, theme.fontSize - 2)
                                    elide: Text.ElideRight
                                    width: parent.width
                                }
                            }
                        }

                        MouseArea {
                            anchors.fill: parent
                            onClicked: {
                                list.currentIndex = index;
                                if (root.isHeader(modelData)) {
                                    if (modelData.collapsed)
                                        root.expandOrInto();
                                    else
                                        root.collapseOrUp();
                                } else {
                                    root.copyItem(modelData);
                                }
                            }
                        }
                    }
                }

                // ---- preview pane ----
                Rectangle {
                    id: previewPane
                    visible: root.settings.values.preview
                    width: parent.width * 0.42 - theme.pad / 2
                    height: parent.height
                    radius: theme.radius
                    color: Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.4)
                    clip: true
                    border.width: root.focusPane === "preview" ? 1 : 0
                    border.color: theme.accent

                    readonly property var entry: (root.previewEntry && root.previewForId === root.selectedId) ? root.previewEntry : null
                    readonly property bool isImage: previewPane.entry && previewPane.entry.kind === "image"
                    // GIF / WebP may be animated: those go to an AnimatedImage (which plays them,
                    // and shows a still one as its single frame); everything else stays an Image
                    readonly property bool animated: !!(previewPane.isImage && previewPane.entry.image_path
                        && (/\.(gif|webp)$/i.test(previewPane.entry.image_path) || /^image\/(gif|webp)$/.test(previewPane.entry.image_mime || "")))
                    // markdown / code (+ language) / plain — preview.js, a port of the GPUI
                    // popup's classifier, so a clip previews the same way in both
                    readonly property var shownAs: previewPane.entry && !previewPane.isImage ? Preview.classify(previewPane.entry, previewPane.entry.content) : ({ kind: "plain", lang: "" })

                    Text {
                        visible: !previewPane.entry
                        anchors.centerIn: parent
                        text: root.selectedId < 0 ? "(no entry selected)" : "loading…"
                        color: theme.subtext
                        font.family: theme.fontUi
                        font.pixelSize: theme.fontSize
                    }

                    Column {
                        visible: !!previewPane.entry
                        anchors.fill: parent
                        anchors.margins: theme.pad
                        spacing: theme.pad

                        // what the clip is called and what was said about it: its own title,
                        // note and tags (:title :note :tag), or a fetched page title. Plain
                        // text: a fetched title is the page's to choose, not markup.
                        Column {
                            // a URL clip's card shows the title itself
                            readonly property string metaTitle: previewPane.entry && Preview.pageUrl(previewPane.entry) ? "" : Preview.entryTitle(previewPane.entry)
                            readonly property string metaNote: Preview.metaValue(previewPane.entry, "note")
                            readonly property var metaTags: previewPane.entry && previewPane.entry.tags ? previewPane.entry.tags : []
                            visible: metaTitle.length > 0 || metaNote.length > 0 || metaTags.length > 0
                            width: parent.width
                            spacing: 2
                            Text {
                                visible: text.length > 0
                                width: parent.width
                                text: parent.metaTitle
                                textFormat: Text.PlainText
                                wrapMode: Text.Wrap
                                color: theme.fg
                                font.family: theme.fontUi
                                font.pixelSize: theme.fontSize
                                font.bold: true
                            }
                            BodyText {
                                theme: root.theme
                                visible: text.length > 0
                                width: parent.width
                                text: parent.metaNote
                                textFormat: Text.PlainText
                                wrapMode: Text.Wrap
                            }
                            Text {
                                visible: text.length > 0
                                width: parent.width
                                text: Preview.tagLine(parent.metaTags)
                                textFormat: Text.PlainText
                                color: theme.accent
                                font.family: theme.fontMono
                                font.pixelSize: Math.max(12, theme.fontSize - 2)
                                elide: Text.ElideRight
                            }
                        }

                        // header block: same fields as the TUI's draw_detail
                        Column {
                            width: parent.width
                            spacing: 2
                            Text {
                                width: parent.width
                                text: previewPane.entry ? ("id: " + previewPane.entry.id + "  kind: " + previewPane.entry.kind + "  category: " + previewPane.entry.category
                                    + (previewPane.shownAs.kind !== "plain" ? "  ·  " + previewPane.shownAs.kind + (previewPane.shownAs.lang ? " (" + previewPane.shownAs.lang + ")" : "") : "")) : ""
                                color: theme.fg
                                font.family: theme.fontMono
                                font.pixelSize: Math.max(12, theme.fontSize - 2)
                                elide: Text.ElideRight
                            }
                            SmallMono {
                                theme: root.theme
                                width: parent.width
                                text: previewPane.entry ? ("app: " + (previewPane.entry.app_class || "(unknown)")) : ""
                            }
                            SmallMono {
                                theme: root.theme
                                width: parent.width
                                text: previewPane.entry ? ("window: " + (previewPane.entry.window_title || "(none)")) : ""
                            }
                            SmallMono {
                                theme: root.theme
                                width: parent.width
                                text: previewPane.entry ? ("source: " + previewPane.entry.source + "  pin: " + root.pinDesc(previewPane.entry)) : ""
                            }
                            SmallMono {
                                theme: root.theme
                                width: parent.width
                                text: previewPane.entry ? ("created: " + root.fmtTs(previewPane.entry.created_at) + "  used: " + root.fmtTs(previewPane.entry.last_used_at) + " (x" + previewPane.entry.use_count + ")") : ""
                            }
                        }

                        Rectangle {
                            width: parent.width
                            height: 1
                            color: Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.35)
                        }

                        // image content: fall back to the path as text if the file's gone.
                        // sourceSize bounds the decode — without it a 4K screenshot is decoded
                        // and uploaded at full resolution (~33MB RGBA) for a pane a few hundred
                        // px wide, which is the bulk of the stall on selecting an image.
                        Image {
                            id: previewImage
                            visible: previewPane.isImage && !previewPane.animated && status !== Image.Error
                            width: parent.width
                            height: parent.height - y
                            fillMode: Image.PreserveAspectFit
                            asynchronous: true
                            cache: true
                            // A fixed box, not the live pane size: sourceSize is part of the
                            // pixmap cache key, and the pane's height shifts per entry (the
                            // metadata header grows/shrinks), so binding it to `height` would
                            // miss the cache on every selection. Raster sources are never
                            // upscaled to it.
                            sourceSize.width: 1024
                            sourceSize.height: 1024
                            source: previewPane.isImage && !previewPane.animated && previewPane.entry.image_path ? ("file://" + previewPane.entry.image_path) : ""
                        }
                        AnimatedImage {
                            id: previewAnimated
                            visible: previewPane.animated && status !== Image.Error
                            width: parent.width
                            height: parent.height - y
                            fillMode: Image.PreserveAspectFit
                            asynchronous: true
                            cache: false // a movie's frames aren't worth pinning in the pixmap cache
                            playing: root.visible
                            source: previewPane.animated ? ("file://" + previewPane.entry.image_path) : ""
                        }
                        Text {
                            visible: previewPane.isImage && (previewPane.animated ? previewAnimated.status : previewImage.status) === Image.Error
                            width: parent.width
                            text: previewPane.entry ? ("(image missing: " + previewPane.entry.image_path + ")") : ""
                            color: theme.subtext
                            font.family: theme.fontMono
                            font.pixelSize: Math.max(12, theme.fontSize - 2)
                            wrapMode: Text.WrapAnywhere
                        }

                        // `[remote]`: what there is to load, and how — or, with its mode off,
                        // that it is off and where to turn it on. One slot for both, so the
                        // off line costs no more height than the `ask` line the pane already
                        // makes room for (the column doesn't scroll).
                        Text {
                            id: remoteHint
                            readonly property var entry: previewPane.entry
                            readonly property var fetched: entry ? root.remoteFetchFor(entry.id) : null
                            readonly property bool page: !!entry && !!Preview.pageUrl(entry)
                            readonly property int images: entry && !page ? Preview.imageUrls(entry.content || "").length : 0
                            // same mode as Ctrl+I / :fetch (Preview.modeKey), so the two agree
                            readonly property string offHint: entry ? Preview.remoteOffHint(root.remoteMode(entry), page, images) : ""
                            text: !entry || previewPane.isImage ? ""
                                : page
                                ? Preview.pageHint(root.remoteMode(entry), fetched ? fetched.items : null, root.isFetching(entry.id)) || offHint
                                : previewPane.shownAs.kind === "markdown"
                                ? Preview.remoteHint(root.remoteImagesMode, images,
                                    fetched ? fetched.items : null, root.isFetching(entry.id)) || offHint
                                : ""
                            visible: text.length > 0
                            width: parent.width
                            color: theme.subtext
                            font.family: theme.fontUi
                            font.pixelSize: Math.max(12, theme.fontSize - 2)
                            elide: Text.ElideRight
                        }

                        // A URL clip's card: the page's first screen (taken by the daemon's
                        // headless browser), then what the page says about itself. Opening it
                        // is Ctrl+A.
                        Column {
                            id: pageCard
                            readonly property var fetched: previewPane.entry && Preview.pageUrl(previewPane.entry) ? root.remoteFetchFor(previewPane.entry.id) : null
                            // before a fetch, what the entry has saved ([remote] metadata); the
                            // thumbnail only ever comes from a fetch
                            readonly property var saved: previewPane.entry && Preview.pageUrl(previewPane.entry) ? Preview.cardMeta(previewPane.entry, pageCard.fetched ? pageCard.fetched.page : null) : null
                            readonly property var meta: pageCard.saved || ({})
                            readonly property string thumb: pageCard.fetched && pageCard.fetched.items.length && pageCard.fetched.items[0].path ? pageCard.fetched.items[0].path : ""
                            visible: !!pageCard.fetched || !!pageCard.saved
                            width: parent.width
                            spacing: 4
                            // AnimatedImage: an `og:image` fallback may be an animated GIF/WebP
                            // (a screenshot is a still PNG, which it shows as one frame)
                            AnimatedImage {
                                // a loaded player replaces the thumbnail: the pane doesn't
                                // scroll, and both together push the player out of view
                                visible: pageCard.thumb !== "" && status === Image.Ready && !mediaLoader.visible
                                width: parent.width
                                // the thumbnail's own shape, but never more than half the pane
                                height: implicitWidth > 0 ? Math.min(width * implicitHeight / implicitWidth, previewPane.height * 0.5) : 0
                                fillMode: Image.PreserveAspectFit
                                horizontalAlignment: Image.AlignLeft
                                asynchronous: true
                                cache: false
                                // decode cap, as the still Image had: a full-size screenshot
                                // would otherwise be decoded whole
                                sourceSize.width: 1024
                                playing: root.visible
                                source: pageCard.thumb ? Preview.fileUri(pageCard.thumb) : ""
                            }
                            Text {
                                visible: !!pageCard.meta.title
                                width: parent.width
                                text: pageCard.meta.title || ""
                                textFormat: Text.PlainText
                                color: theme.fg
                                font.family: theme.fontUi
                                font.pixelSize: theme.fontSize
                                font.bold: true
                                wrapMode: Text.Wrap
                            }
                            Text {
                                width: parent.width
                                text: previewPane.entry ? Preview.siteLine(pageCard.meta.site, Preview.pageUrl(previewPane.entry)) : ""
                                textFormat: Text.PlainText
                                color: theme.subtext
                                font.family: theme.fontUi
                                font.pixelSize: Math.max(12, theme.fontSize - 2)
                                elide: Text.ElideRight
                            }
                            Text {
                                visible: !!pageCard.meta.description
                                width: parent.width
                                text: pageCard.meta.description || ""
                                textFormat: Text.PlainText
                                color: theme.fg
                                font.family: theme.fontUi
                                font.pixelSize: theme.fontSize - 1
                                wrapMode: Text.Wrap
                                maximumLineCount: 4
                                elide: Text.ElideRight
                            }
                        }

                        // media: what there is to play, and how
                        Text {
                            readonly property var entry: previewPane.entry
                            text: entry && Preview.pageUrl(entry) && !root.mediaSource(entry)
                                ? Preview.mediaHint(root.remoteMediaMode, root.mediaFetchFor(entry.id) ? root.mediaFetchFor(entry.id).items : null, root.mediaFetchingId === entry.id)
                                : entry && root.mediaArmedId !== entry.id && (Preview.localMedia(entry) || root.mediaSource(entry)) ? Preview.LOCAL_MEDIA_HINT
                                : ""
                            visible: text.length > 0
                            width: parent.width
                            color: theme.subtext
                            font.family: theme.fontUi
                            font.pixelSize: Math.max(12, theme.fontSize - 2)
                            elide: Text.ElideRight
                        }
                        // The player (MediaPreview.qml, through a Loader: without the
                        // QtMultimedia module it is simply absent). Loads the media, never
                        // starts it: Space does.
                        Loader {
                            id: mediaLoader
                            // opened only once Space armed it for this clip: never on selection
                            readonly property string src: previewPane.entry && root.mediaArmedId === previewPane.entry.id ? root.mediaSource(previewPane.entry) : ""
                            active: src !== ""
                            visible: active && status === Loader.Ready
                            clip: true
                            width: parent.width
                            height: item ? Math.min(item.implicitHeight, previewPane.height * 0.6) : 0
                            source: "MediaPreview.qml"
                            onLoaded: {
                                item.theme = Qt.binding(function () { return theme; });
                                item.source = Qt.binding(function () { return mediaLoader.src; });
                            }
                        }

                        // text content: read-only, capped at ~100KB — entries up to 1MB
                        // choke QML's text layout, so this trims rather than trying to
                        // render the whole thing. Markdown renders as Markdown (Qt's own
                        // CommonMark/GFM reader); code is highlighted when KDE's
                        // KSyntaxHighlighting is installed (CodeHighlighter.qml), plain
                        // monospace otherwise.
                        Flickable {
                            id: previewFlick
                            visible: !previewPane.isImage
                            width: parent.width
                            height: parent.height - y
                            clip: true
                            contentWidth: width
                            contentHeight: previewText.implicitHeight
                            TextEdit {
                                id: previewText
                                width: parent.width
                                readOnly: true
                                selectByMouse: true
                                // don't steal key/nav focus from `input` on click — a focus
                                // steal here used to kill the only Escape handler and wedge the
                                // Exclusive keyboard grab (see keyboardFocus note above). Mouse
                                // drag-select still works; the window Escape Shortcut is the
                                // backstop if focus ever does land here anyway.
                                activeFocusOnPress: false
                                readonly property bool markdown: previewPane.shownAs.kind === "markdown"
                                textFormat: markdown ? TextEdit.MarkdownText : TextEdit.PlainText
                                wrapMode: markdown ? TextEdit.Wrap : TextEdit.WrapAnywhere
                                color: theme.fg
                                font.family: markdown ? theme.fontUi : theme.fontMono
                                font.pixelSize: theme.fontSize - 1
                                readonly property string body: {
                                    const e = previewPane.entry;
                                    if (!e || !e.content)
                                        return "";
                                    const cap = 100000;
                                    return e.content.length > cap ? e.content.slice(0, cap) + "\n… (truncated)" : e.content;
                                }
                                readonly property var fetchedMap: {
                                    const f = previewPane.entry ? root.remoteFetchFor(previewPane.entry.id) : null;
                                    return f ? f.map : null;
                                }
                                // links in the accent, not Qt's palette blue (see colorLinks);
                                // images the daemon fetched shown from its cache
                                text: markdown ? Preview.colorLinks(body, root.hexColor(theme.accent), fetchedMap) : body

                                // Qt's rich text draws a GIF/WebP as its first frame only. Each
                                // fetched animated image gets an AnimatedImage laid exactly over
                                // it: the n-th image character (U+FFFC) in the laid-out text is
                                // the n-th swapped file (`Preview.swappedPaths`), and its
                                // rectangle comes from the layout itself.
                                property var animatedRects: []
                                function placeAnimated() {
                                    const paths = markdown ? Preview.swappedPaths(body, fetchedMap) : [];
                                    if (!paths.some(Preview.isAnimatable)) {
                                        animatedRects = [];
                                        return;
                                    }
                                    const plain = getText(0, length);
                                    // The mapping only holds if every image character is a swapped
                                    // file. An image that is not swapped (still remote, blocked,
                                    // not fetched) also yields U+FFFC and would shift every later
                                    // one: when the counts disagree, show no overlay rather than
                                    // one in the wrong place.
                                    let chars = 0;
                                    for (let i = 0; i < plain.length; i++) {
                                        if (plain.charCodeAt(i) === 0xFFFC)
                                            chars++;
                                    }
                                    if (chars !== paths.length) {
                                        animatedRects = [];
                                        return;
                                    }
                                    const out = [];
                                    let k = 0;
                                    for (let i = 0; i < plain.length && k < paths.length; i++) {
                                        if (plain.charCodeAt(i) !== 0xFFFC)
                                            continue;
                                        const p = paths[k++];
                                        if (!Preview.isAnimatable(p))
                                            continue;
                                        const r = positionToRectangle(i);
                                        const next = positionToRectangle(i + 1);
                                        // an image sits on the baseline: its bottom is the line's
                                        // bottom less the font's descent
                                        out.push({ x: r.x, w: next.y === r.y ? next.x - r.x : 0, bottom: r.y + r.height - previewMetrics.descent, src: Preview.fileUri(p) });
                                    }
                                    // only on a real change: a new array rebuilds the Repeater and
                                    // would restart every animation
                                    if (JSON.stringify(out) !== JSON.stringify(animatedRects))
                                        animatedRects = out;
                                }
                                onTextChanged: Qt.callLater(placeAnimated)
                                onWidthChanged: Qt.callLater(placeAnimated)
                                // An image loading changes its line's height / the text's extent,
                                // which is what moves the overlay. The overlays are siblings, not
                                // part of the layout, so this cannot feed back into itself.
                                onContentHeightChanged: Qt.callLater(placeAnimated)
                                onContentWidthChanged: Qt.callLater(placeAnimated)
                                onLineCountChanged: Qt.callLater(placeAnimated)
                                FontMetrics {
                                    id: previewMetrics
                                    font: previewText.font
                                }
                                Repeater {
                                    model: previewText.animatedRects
                                    delegate: AnimatedImage {
                                        required property var modelData
                                        x: modelData.x
                                        width: modelData.w > 0 ? modelData.w : implicitWidth
                                        height: implicitWidth > 0 ? width * implicitHeight / implicitWidth : 0
                                        y: modelData.bottom - height
                                        source: modelData.src
                                        cache: false
                                        playing: root.visible
                                    }
                                }
                            }
                            // Through a Loader on purpose: see CodeHighlighter.qml. A missing KDE
                            // module leaves this Loader in Error and the text plain.
                            Loader {
                                id: highlighter
                                active: previewPane.shownAs.kind === "code"
                                source: "CodeHighlighter.qml"
                                onLoaded: item.textEdit = previewText
                                Binding {
                                    when: highlighter.item !== null
                                    target: highlighter.item
                                    property: "fileName"
                                    value: Preview.highlightFile(previewPane.shownAs.lang)
                                }
                                Binding {
                                    when: highlighter.item !== null
                                    target: highlighter.item
                                    property: "dark"
                                    // highlight palette follows the frame: dark bg -> dark theme
                                    value: (0.2126 * theme.bg.r + 0.7152 * theme.bg.g + 0.0722 * theme.bg.b) < 0.5
                                }
                            }
                        }
                    }
                }
            }

            // Status line: the `:` command line while it's open, else the last message, else
            // a hint for the focused pane. Right side: the pane, and [+] for unsaved `:set`s.
            Rectangle {
                id: statusBar
                width: parent.width
                height: theme.fontSize + 12
                radius: theme.radius
                color: Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, root.cmdOpen ? 0.7 : 0.35)

                Text {
                    id: statusMode
                    anchors.right: parent.right
                    anchors.rightMargin: 10
                    anchors.verticalCenter: parent.verticalCenter
                    text: (root.settings.dirty ? "[+]  " : "") + (root.settingsOpen ? "-- SETTINGS --" : root.bulkMode ? "-- BULK --" : "-- " + root.focusPane.toUpperCase() + " --")
                    color: root.focusPane === "filter" ? theme.subtext : theme.accent
                    font.family: theme.fontMono
                    font.pixelSize: Math.max(12, theme.fontSize - 3)
                }

                Text {
                    anchors.left: parent.left
                    anchors.leftMargin: 10
                    anchors.right: statusMode.left
                    anchors.rightMargin: 10
                    anchors.verticalCenter: parent.verticalCenter
                    elide: root.cmdOpen ? Text.ElideLeft : Text.ElideRight
                    text: {
                        if (root.cmdOpen)
                            return ":" + root.cmdBuf + "\u258f";
                        // the playing / paused hint rides along on every line but settings
                        // (left out while a status message is up, as in the popup)
                        const media = root.settingsOpen || !root.mediaStateHint.length ? "" : "  ·  " + root.mediaStateHint;
                        if (root.statusMsg.length)
                            return root.statusMsg;
                        if (root.settingsOpen)
                            return root.settingsEditing ? "type a value  ·  Enter apply (empty = default)  ·  Esc cancel" : "j/k move  ·  h/l change  ·  Enter/i type  ·  r default  ·  :w save  ·  :q close";
                        switch (root.focusPane) {
                        case "list":
                            return "j/k move  ·  gg/G  ·  Enter copy  ·  / search  ·  Tab " + (root.settings.values.preview ? "preview" : "filter") + "  ·  : command" + media;
                        case "preview":
                            return "j/k scroll  ·  ^d/^u page  ·  g/G  ·  / search  ·  Tab filter  ·  : command" + media;
                        default:
                            return "Tab list  ·  : command (empty search)  ·  :help" + media;
                        }
                    }
                    color: root.cmdOpen ? theme.fg : (root.statusMsg.length && root.statusError ? root.urgentColor : theme.subtext)
                    font.family: theme.fontMono
                    font.pixelSize: Math.max(12, theme.fontSize - (root.cmdOpen ? 1 : 3))
                }
            }
        }
    }

    // ---- `:!` output block: directly above the command line, which stays open ----
    Rectangle {
        id: shellBlock
        visible: root.cmdOpen && root.shellView !== null
        z: 6
        x: box.x + theme.pad
        width: box.width - theme.pad * 2
        // grows with the output to ~260 px, then scrolls (PgUp/PgDn)
        height: Math.min(260, shellHead.height + shellCol.implicitHeight + 14)
        y: box.y + box.height - theme.pad - statusBar.height - 4 - height
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, 0.97)
        border.color: Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.6)
        border.width: 1

        Text {
            id: shellHead
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: parent.top
            anchors.margins: 6
            anchors.leftMargin: 10
            elide: Text.ElideRight
            text: {
                const v = root.shellView;
                if (!v)
                    return "";
                const st = v.state === "running" ? "running…  ·  Ctrl+C stops"
                    : v.state === "killed" ? "stopped"
                    : v.state === "timeout" ? "timed out after " + Shell.TIMEOUT_MS / 1000 + " s"
                    : v.state === "failed" ? "couldn't start (exit " + v.code + ")"
                    : "exit " + v.code;
                const msg = root.statusMsg.length ? "  ·  " + root.statusMsg : "";
                return ":!" + v.cmd + "  ·  " + st + (v.truncated ? "  ·  truncated" : "") + msg
                    + (v.state !== "running" ? "  ·  ^Y yank  ^S save  Esc discard" : "");
            }
            color: root.statusError && root.statusMsg.length ? root.urgentColor : theme.subtext
            font.family: theme.fontMono
            font.pixelSize: Math.max(12, theme.fontSize - 3)
        }

        Flickable {
            id: shellFlick
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: shellHead.bottom
            anchors.bottom: parent.bottom
            anchors.margins: 6
            anchors.leftMargin: 10
            clip: true
            contentWidth: width
            contentHeight: shellCol.implicitHeight
            Column {
                id: shellCol
                width: shellFlick.width
                TextEdit {
                    width: parent.width
                    visible: text.length > 0
                    readOnly: true
                    selectByMouse: true
                    activeFocusOnPress: false // never steal focus from `input`
                    wrapMode: TextEdit.WrapAnywhere
                    text: root.shellView ? root.shellView.stdout.replace(/\n$/, "") : ""
                    color: theme.fg
                    font.family: theme.fontMono
                    font.pixelSize: Math.max(12, theme.fontSize - 2)
                }
                TextEdit {
                    width: parent.width
                    visible: text.length > 0
                    readOnly: true
                    selectByMouse: true
                    activeFocusOnPress: false
                    wrapMode: TextEdit.WrapAnywhere
                    // stderr, tinted
                    text: root.shellView ? root.shellView.stderr.replace(/\n$/, "") : ""
                    color: root.urgentColor
                    font.family: theme.fontMono
                    font.pixelSize: Math.max(12, theme.fontSize - 2)
                }
                DimMono {
                    theme: root.theme
                    width: parent.width
                    visible: !!(root.shellView && root.shellView.note)
                    text: root.shellView ? "note: " + root.shellView.note : ""
                    wrapMode: Text.WordWrap
                }
            }
        }
    }

    // ---- y-only confirm before running a command on a sensitive clip ----
    Rectangle {
        id: shellConfirmPopup
        visible: root.shellPending !== null
        z: 13
        anchors.centerIn: parent
        width: 440
        height: shellConfirmCol.implicitHeight + theme.pad * 2
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, 0.97)
        border.color: root.urgentColor
        border.width: 1.5

        Column {
            id: shellConfirmCol
            anchors.fill: parent
            anchors.margins: theme.pad
            spacing: 8
            Text {
                width: parent.width
                wrapMode: Text.WordWrap
                text: root.shellPending ? "This clip " + root.shellPending.reason + ". Run " + (root.shellPending.kind === "pipe" ? ":!" + root.shellPending.cmd : ":" + root.shellPending.kind + (root.shellPending.cmd ? " " + root.shellPending.cmd : "")) + " on it?" : ""
                color: theme.fg
                font.family: theme.fontUi
                font.pixelSize: theme.fontSize
            }
            DimMono {
                theme: root.theme
                width: parent.width
                text: "y runs  ·  any other key cancels"
            }
        }
    }

    // ---- y-only confirm before sending a credential-shaped clip off the machine ----
    Rectangle {
        id: llmConfirmPopup
        visible: root.llmConfirm !== null
        z: 13
        anchors.centerIn: parent
        width: 440
        height: llmConfirmCol.implicitHeight + theme.pad * 2
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, 0.97)
        border.color: root.urgentColor
        border.width: 1.5

        Column {
            id: llmConfirmCol
            anchors.fill: parent
            anchors.margins: theme.pad
            spacing: 8
            Text {
                width: parent.width
                wrapMode: Text.WordWrap
                // clipborg_ipc::send_confirm_reason + send_confirm_ask: the TUI and GPUI words
                text: root.llmConfirm ? "This clip " + root.llmConfirm.reason + ". Send it to " + (root.llmConfirm.target || "its backend") + " (" + root.llmConfirm.label + ")? (y/N)" : ""
                color: theme.fg
                font.family: theme.fontUi
                font.pixelSize: theme.fontSize
            }
            DimMono {
                theme: root.theme
                width: parent.width
                // clipborg_ipc::SEND_CONFIRM_KEYS
                text: "y send · any other key cancels"
            }
        }
    }

    // ---- settings panel ----
    Rectangle {
        id: settingsPanel
        visible: root.settingsOpen
        z: 12
        anchors.centerIn: parent
        width: Math.min(560, root.width * 0.6)
        height: settingsCol.implicitHeight + theme.pad * 2
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, 0.97)
        border.color: theme.accent
        border.width: 1.5

        // swallow clicks so the click-away backdrop doesn't close the dialog
        MouseArea {
            anchors.fill: parent
        }

        Column {
            id: settingsCol
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: parent.top
            anchors.margins: theme.pad
            spacing: 4

            DimMono {
                theme: root.theme
                width: parent.width
                text: "settings" + (root.settings.dirty ? " [+]" : "") + "  ·  no theming here: the shell themes the dialog"
                elide: Text.ElideRight
            }

            Repeater {
                model: Cmd.OPTIONS
                delegate: Rectangle {
                    id: srow
                    required property int index
                    required property var modelData
                    readonly property bool current: index === root.settingsIndex
                    readonly property bool isSet: root.settings.isSet(modelData.name)
                    width: settingsCol.width
                    height: 30
                    radius: 4
                    color: current ? Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.22) : "transparent"

                    Text {
                        id: sname
                        anchors.left: parent.left
                        anchors.leftMargin: 8
                        anchors.verticalCenter: parent.verticalCenter
                        width: 130
                        text: srow.modelData.name
                        color: theme.fg
                        font.family: theme.fontMono
                        font.pixelSize: theme.fontSize - 1
                    }
                    // ◂ value ▸ — clickable, the mouse equivalent of h/l
                    Text {
                        id: sprev
                        anchors.left: sname.right
                        anchors.verticalCenter: parent.verticalCenter
                        text: "◂"
                        color: theme.subtext
                        font.pixelSize: theme.fontSize
                        TapHandler {
                            onTapped: {
                                root.settingsIndex = srow.index;
                                root.stepSetting(srow.index, -1);
                            }
                        }
                    }
                    Text {
                        id: sval
                        anchors.left: sprev.right
                        anchors.leftMargin: 6
                        anchors.verticalCenter: parent.verticalCenter
                        width: 170
                        elide: Text.ElideRight
                        text: {
                            if (srow.current && root.settingsEditing)
                                return root.settingsEditBuf + "\u258f";
                            const v = root.settings.values[srow.modelData.name];
                            return srow.modelData.type === "bool" ? (v ? "on" : "off") : String(v);
                        }
                        // set in dialog.json (or pending) = accent; inherited default = muted
                        color: (srow.current && root.settingsEditing) ? theme.fg : (srow.isSet ? theme.accent : theme.subtext)
                        font.family: theme.fontMono
                        font.pixelSize: theme.fontSize - 1
                    }
                    Text {
                        id: snext
                        anchors.left: sval.right
                        anchors.leftMargin: 4
                        anchors.verticalCenter: parent.verticalCenter
                        text: "▸"
                        color: theme.subtext
                        font.pixelSize: theme.fontSize
                        TapHandler {
                            onTapped: {
                                root.settingsIndex = srow.index;
                                root.stepSetting(srow.index, 1);
                            }
                        }
                    }
                    Text {
                        anchors.left: snext.right
                        anchors.leftMargin: 12
                        anchors.right: parent.right
                        anchors.rightMargin: 8
                        anchors.verticalCenter: parent.verticalCenter
                        text: srow.modelData.help + (srow.isSet ? "" : "  (default)")
                        color: theme.subtext
                        font.family: theme.fontUi
                        font.pixelSize: Math.max(12, theme.fontSize - 3)
                        elide: Text.ElideRight
                    }
                    TapHandler {
                        onTapped: root.settingsIndex = srow.index
                    }
                }
            }

            Text {
                width: parent.width
                topPadding: 4
                text: root.settings.loadError ? ("can't read " + root.settings.path + ": " + root.settings.loadError) : root.settings.path
                color: root.settings.loadError ? root.urgentColor : theme.subtext
                font.family: theme.fontMono
                font.pixelSize: theme.fontSize - 4
                elide: Text.ElideMiddle
            }
        }
    }

    // ---- action sub-list overlay ----
    Rectangle {
        id: actionsPopup
        visible: root.actionsOpen
        z: 10
        anchors.centerIn: parent
        width: 340
        // The header carries this popup's keys and is the only place they appear, so it
        // wraps rather than being clipped — and the height follows what it actually
        // took, instead of assuming one line.
        height: Math.min(root.actionsList.length, 8) * 32 + theme.pad * 2 + actionsHeader.height + 4
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, 0.97)
        border.color: theme.accent
        border.width: 1.5

        Column {
            anchors.fill: parent
            anchors.margins: theme.pad
            spacing: 4

            DimMono {
                theme: root.theme
                id: actionsHeader
                width: actionsPopup.width - theme.pad * 2
                wrapMode: Text.WordWrap
                // Key hints are held together with NBSP (\u00a0) and separated by real spaces:
                // this Text wraps, and with plain spaces throughout a break lands INSIDE a hint
                // ("Enter run" split across two lines reads as two hints) or strands the "·" at
                // the start of a line. The escape is deliberate — a literal NBSP in source is
                // invisible and the next editor to touch this line would silently undo it.
                text: "actions\u00a0\u00a0·  j/k,\u00a0Enter,\u00a0Esc"
            }

            // ListView, not Repeater-in-Column: the popup is sized for at most 8 rows, so a
            // longer list has to scroll — a Repeater would render every row unclipped and the
            // selection could sit outside the popup with no way to bring it into view.
            ListView {
                width: actionsPopup.width - theme.pad * 2
                height: actionsPopup.height - theme.pad * 2 - actionsHeader.height - 4
                clip: true
                model: root.actionsList
                currentIndex: root.actionsIndex
                onCurrentIndexChanged: if (currentIndex >= 0)
                    positionViewAtIndex(currentIndex, ListView.Contain)
                delegate: Rectangle {
                    readonly property bool current: index === root.actionsIndex
                    width: actionsPopup.width - theme.pad * 2
                    height: 28
                    radius: 4
                    color: current ? Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.25) : "transparent"
                    BodyText {
                        theme: root.theme
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.left: parent.left
                        anchors.leftMargin: 8
                        text: modelData.label
                    }
                    MouseArea {
                        anchors.fill: parent
                        onClicked: root.runAction(modelData.id)
                    }
                }
            }
        }
    }

    // ---- llm prompt sub-list overlay (Ctrl+L) ----
    Rectangle {
        id: llmPopup
        visible: root.llmOpen
        z: 10
        anchors.centerIn: parent
        // Wider than 340: a greyed row shows its reason on a second line, which needs the room.
        width: 460
        height: Math.min(root.llmList.length, 8) * 40 + theme.pad * 2 + llmHeader.height + 4
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, 0.97)
        border.color: theme.accent
        border.width: 1.5

        Column {
            anchors.fill: parent
            anchors.margins: theme.pad
            spacing: 4

            DimMono {
                theme: root.theme
                id: llmHeader
                width: llmPopup.width - theme.pad * 2
                wrapMode: Text.WordWrap
                // Key hints are held together with NBSP (\u00a0) and separated by real spaces:
                // this Text wraps, and with plain spaces throughout a break lands INSIDE a hint
                // ("Enter run" split across two lines reads as two hints) or strands the "·" at
                // the start of a line. The escape is deliberate — a literal NBSP in source is
                // invisible and the next editor to touch this line would silently undo it.
                text: "llm\u00a0\u00a0·  Enter\u00a0run\u00a0\u00a0·  t\u00a0tmux\u00a0(background)\u00a0\u00a0·  h\u00a0backend\u00a0\u00a0·  Esc"
            }

            ListView {
                width: llmPopup.width - theme.pad * 2
                height: llmPopup.height - theme.pad * 2 - llmHeader.height - 4
                clip: true
                model: root.llmList
                currentIndex: root.llmIndex
                onCurrentIndexChanged: if (currentIndex >= 0)
                    positionViewAtIndex(currentIndex, ListView.Contain)
                delegate: Rectangle {
                    readonly property bool current: index === root.llmIndex
                    // `available` is omitted by older daemons; treat missing as available so an
                    // un-updated daemon still runs prompts rather than greying them all out.
                    readonly property bool unavailable: modelData.available === false
                    width: llmPopup.width - theme.pad * 2
                    height: 36
                    radius: 4
                    color: current ? Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.25) : "transparent"
                    Column {
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.left: parent.left
                        anchors.leftMargin: 8
                        anchors.right: parent.right
                        anchors.rightMargin: 8
                        spacing: 1
                        // Where Enter sends the clip, so it is never a surprise. A long
                        // provider/model is cut ("…"); the " · remote" after it never is.
                        Item {
                            readonly property var cue: unavailable ? null : root.llmCueParts(modelData, null)
                            width: parent.width
                            height: promptHead.implicitHeight
                            Text {
                                id: promptHead
                                width: Math.min(implicitWidth, parent.width - promptTail.implicitWidth)
                                elide: Text.ElideRight
                                text: modelData.label + (parent.cue ? " — " + parent.cue.target : "")
                                // Greyed label so a misconfigured prompt reads as inactive.
                                color: unavailable ? theme.subtext : theme.fg
                                font.family: theme.fontUi
                                font.pixelSize: theme.fontSize - 1
                            }
                            Text {
                                id: promptTail
                                anchors.left: promptHead.right
                                text: parent.cue ? parent.cue.tail : ""
                                color: promptHead.color
                                font: promptHead.font
                            }
                        }
                        Text {
                            width: parent.width
                            visible: unavailable && modelData.reason
                            elide: Text.ElideRight
                            text: modelData.reason || ""
                            color: root.urgentColor
                            font.family: theme.fontMono
                            font.pixelSize: theme.fontSize - 4
                        }
                    }
                    MouseArea {
                        anchors.fill: parent
                        // Clicking a greyed row explains why rather than firing a run that errors.
                        onClicked: {
                            if (!root.guardUnavailable(modelData))
                                root.runLlm(modelData.id, modelData.label);
                        }
                    }
                }
            }
        }
    }

    // ---- llm backend override (`h` on a prompt) ----
    Rectangle {
        id: llmBackendPopup
        visible: root.llmBackendOpen
        z: 11
        anchors.centerIn: parent
        width: 340
        height: Math.min(root.llmBackendList.length, 8) * 32 + theme.pad * 2 + llmBackendHeader.height + 4
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, 0.97)
        border.color: theme.accent
        border.width: 1.5

        Column {
            anchors.fill: parent
            anchors.margins: theme.pad
            spacing: 4

            DimMono {
                theme: root.theme
                id: llmBackendHeader
                width: llmBackendPopup.width - theme.pad * 2
                wrapMode: Text.WordWrap
                // Key hints are held together with NBSP (\u00a0) and separated by real spaces:
                // this Text wraps, and with plain spaces throughout a break lands INSIDE a hint
                // ("Enter run" split across two lines reads as two hints) or strands the "·" at
                // the start of a line. The escape is deliberate — a literal NBSP in source is
                // invisible and the next editor to touch this line would silently undo it.
                text: "backend for this run\u00a0\u00a0·  j/k,\u00a0Enter,\u00a0Esc"
            }

            ListView {
                width: llmBackendPopup.width - theme.pad * 2
                height: llmBackendPopup.height - theme.pad * 2 - llmBackendHeader.height - 4
                clip: true
                model: root.llmBackendList
                currentIndex: root.llmBackendIndex
                onCurrentIndexChanged: if (currentIndex >= 0)
                    positionViewAtIndex(currentIndex, ListView.Contain)
                delegate: Rectangle {
                    readonly property bool current: index === root.llmBackendIndex
                    width: llmBackendPopup.width - theme.pad * 2
                    height: 28
                    radius: 4
                    color: current ? Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.25) : "transparent"
                    // The kind prefix is what carries the hierarchy the flat list gives up: a
                    // harness, or a provider's model. An api row also says whether it leaves
                    // the machine. A long name is cut ("…"), never the marker or locality.
                    // No locality on a harness row: the rule in clipborg_ipc::Locality::shows_in_cue.
                    BodyText {
                        id: backendHead
                        theme: root.theme
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.left: parent.left
                        anchors.leftMargin: 8
                        width: Math.min(implicitWidth, parent.width - 16 - backendTail.implicitWidth)
                        elide: Text.ElideRight
                        text: (modelData.kind === "api" ? "API      " : "Harness  ") + modelData.label
                    }
                    BodyText {
                        id: backendTail
                        theme: root.theme
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.left: backendHead.right
                        text: (modelData.key === root.llmBackendDefault ? " (default)" : "") + (modelData.kind === "api" && modelData.locality ? " · " + modelData.locality : "")
                    }
                    MouseArea {
                        anchors.fill: parent
                        onClicked: root.runLlm(root.llmPendingPrompt, root.llmPendingLabel, root.llmPendingMode, modelData)
                    }
                }
            }
        }
    }

    // ---- llm result view (capture-mode prompts: summarize / explain) ----
    Rectangle {
        id: llmResultPopup
        visible: root.llmResultOpen
        z: 20
        anchors.centerIn: parent
        width: root.width * 0.6
        height: root.height * 0.62
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, 0.98)
        border.color: theme.accent
        border.width: 1.5

        // swallow clicks so the click-away backdrop doesn't close mid-read
        MouseArea {
            anchors.fill: parent
        }

        Column {
            anchors.fill: parent
            anchors.margins: theme.pad
            spacing: theme.pad

            DimMono {
                theme: root.theme
                width: parent.width
                text: {
                    if (root.llmRunning)
                        return "running  ·  " + root.llmRunLabel + "  …";
                    const state = root.llmResultEntryId > 0
                        ? ("saved as #" + root.llmResultEntryId + (root.llmResultCopied ? ", copied" : ""))
                        : (root.llmResultCopied ? "copied, not saved" : "not saved");
                    return root.llmRunLabel + "  ·  " + state + "  ·  c copy  ·  i save  ·  j/k scroll  ·  Esc discards";
                }
                elide: Text.ElideRight
            }

            Rectangle {
                width: parent.width
                height: 1
                color: Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.35)
            }

            Flickable {
                id: llmResultFlick
                width: parent.width
                height: parent.height - y
                clip: true
                contentWidth: width
                contentHeight: llmResultView.implicitHeight
                TextEdit {
                    id: llmResultView
                    width: parent.width
                    readOnly: true
                    selectByMouse: true
                    activeFocusOnPress: false // never steal focus from `input`
                    wrapMode: TextEdit.Wrap
                    color: theme.fg
                    font.family: theme.fontMono
                    font.pixelSize: theme.fontSize - 1
                    // The answer is shown as it streams; the ellipsis only stands in
                    // for the gap before the first token.
                    text: root.llmResultBody || (root.llmRunning ? "…" : "")
                    // A live stream follows its own tail — text arriving below the
                    // fold that the user has to scroll to is not watching it arrive.
                    onImplicitHeightChanged: {
                        if (root.llmRunning)
                            llmResultFlick.contentY = Math.max(0, implicitHeight - llmResultFlick.height);
                    }
                }
            }
        }
    }

    // ---- pin-mode picker overlay (Alt+P) ----
    Rectangle {
        id: pinPickerPopup
        visible: root.pinPickerOpen
        z: 10
        anchors.centerIn: parent
        width: 260
        height: root.pinModes.length * 30 + theme.pad * 2 + 24
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, 0.97)
        border.color: theme.accent
        border.width: 1.5

        Column {
            anchors.fill: parent
            anchors.margins: theme.pad
            spacing: 4

            DimMono {
                theme: root.theme
                text: "pin mode  ·  j/k, Enter, Esc"
            }

            Repeater {
                model: root.pinModes
                delegate: Rectangle {
                    readonly property bool current: index === root.pinPickerIndex
                    width: pinPickerPopup.width - theme.pad * 2
                    height: 28
                    radius: 4
                    color: current ? Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.25) : "transparent"
                    BodyText {
                        theme: root.theme
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.left: parent.left
                        anchors.leftMargin: 8
                        text: root.pinBadge(modelData) + "  " + modelData
                    }
                    MouseArea {
                        anchors.fill: parent
                        onClicked: root.pinPickerIndex = index
                    }
                }
            }
        }
    }

    // ---- pin-until duration entry overlay ----
    Rectangle {
        id: pinDurationPopup
        visible: root.pinDurationOpen
        z: 10
        anchors.centerIn: parent
        width: 300
        height: 70
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, 0.97)
        border.color: theme.accent
        border.width: 1.5

        Column {
            anchors.fill: parent
            anchors.margins: theme.pad
            spacing: 8
            DimMono {
                theme: root.theme
                text: "pin until (e.g. 24h, 30m)  ·  Enter, Esc"
            }
            Text {
                text: root.pinDurationBuf.length ? root.pinDurationBuf : " "
                color: theme.fg
                font.family: theme.fontMono
                font.pixelSize: theme.fontSize
            }
        }
    }

    // ---- bulk-delete confirm overlay ----
    Rectangle {
        id: bulkConfirmPopup
        visible: root.bulkConfirmOpen
        z: 10
        anchors.centerIn: parent
        width: 340
        height: bulkConfirmCol.implicitHeight + theme.pad * 2
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, 0.97)
        border.color: theme.accent
        border.width: 1.5

        Column {
            id: bulkConfirmCol
            anchors.fill: parent
            anchors.margins: theme.pad
            spacing: 8
            Text {
                width: bulkConfirmPopup.width - theme.pad * 2
                wrapMode: Text.WordWrap
                text: "delete " + root.bulkConfirmIds.length + (root.bulkConfirmIds.length === 1 ? " selected entry?" : " selected entries?")
                color: theme.fg
                font.family: theme.fontUi
                font.pixelSize: theme.fontSize
            }
            DimMono {
                theme: root.theme
                width: bulkConfirmPopup.width - theme.pad * 2
                wrapMode: Text.WordWrap
                text: "y to confirm  ·  any other key cancels"
            }
        }
    }

    // ---- delete-all-from-app confirm overlay (Ctrl+Shift+D) ----
    Rectangle {
        id: appConfirmPopup
        visible: root.appConfirmOpen
        z: 10
        anchors.centerIn: parent
        width: 340
        height: appConfirmCol.implicitHeight + theme.pad * 2
        radius: theme.radius
        color: Qt.rgba(theme.bg.r, theme.bg.g, theme.bg.b, 0.97)
        border.color: theme.accent
        border.width: 1.5

        Column {
            id: appConfirmCol
            anchors.fill: parent
            anchors.margins: theme.pad
            spacing: 8
            Text {
                width: appConfirmPopup.width - theme.pad * 2
                wrapMode: Text.WordWrap
                text: "Delete all " + root.appConfirmCount + (root.appConfirmCount === 1 ? " clip" : " clips") + " from " + root.appConfirmApp + "?"
                color: root.urgentColor
                font.family: theme.fontUi
                font.pixelSize: theme.fontSize
                font.bold: true
            }
            DimMono {
                theme: root.theme
                width: appConfirmPopup.width - theme.pad * 2
                wrapMode: Text.WordWrap
                text: "Pinned clips are kept.  ·  y to delete  ·  any other key cancels"
            }
        }
    }
}
