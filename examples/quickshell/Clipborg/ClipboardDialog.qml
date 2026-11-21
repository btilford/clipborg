import QtQuick
import QtQuick.Controls
import Quickshell
import Quickshell.Io
import Quickshell.Wayland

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

    // The default `brandIcon`: clipborg's icon from the icon theme, so the dialog and the GPUI
    // popup show the same head. `iconPath(_, true)` returns "" when the theme has no such
    // icon; the Image then collapses to zero width and the Loader below hides it.
    Component {
        id: defaultBrandIcon
        Image {
            source: Quickshell.iconPath("clipborg", true)
            width: source.toString() !== "" ? root.theme.fontSize + 9 : 0
            height: root.theme.fontSize + 9
            sourceSize.width: width * 2
            sourceSize.height: height * 2
            fillMode: Image.PreserveAspectFit
            smooth: true
        }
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
    // Tab toggles which pane j/k-style keys drive; list-mutating keys (delete,
    // pin, actions, bulk) only fire when the list has focus.
    property bool previewFocused: false

    onVisibleChanged: if (visible) {
        query = "";
        input.text = "";
        results = [];
        treeMode = false;
        collapsed = ({});
        bulkMode = false;
        bulkSelected = ({});
        bulkConfirmOpen = false;
        pinPickerOpen = false;
        pinDurationOpen = false;
        actionsOpen = false;
        llmOpen = false;
        closeLlmBackend();
        closeLlmResult();
        previewFocused = false;
        input.forceActiveFocus();
        runQuery();
    }

    // ---- ipc socket layer (ported from Launcher.qml's clip* members, prefix dropped) ----
    // socket: request/response channel, one in-flight request at a time, FIFO queue of
    // "what kind of request is this" correlates responses (they arrive in request order).
    // eventsSocket: subscribes once, gets a push line on every daemon db change -> requery.
    property string socketPath: (Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/clipborg.sock"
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
                // in-flight responses will never arrive; their descriptors would
                // mis-correlate every reply after the respawn
                root.reqQueue = [];
                socketRespawn.restart();
            }
            onConnectedChanged: {
                if (connected) {
                    // Capabilities first: the answer decides which affordances exist at all.
                    root.sendReq({ kind: "config" }, { op: "config" });
                    if (root.visible)
                        root.runQuery();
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
                if (desc.kind === "config") {
                    if (msg.features)
                        root.features = msg.features;
                } else if (desc.kind === "list") {
                    root.clipData = msg.entries || [];
                    root.rebuild();
                } else if (desc.kind === "registers") {
                    root.registerData = msg.registers || [];
                    root.rebuild();
                } else if (desc.kind === "get") {
                    // late response after selection moved on — drop it
                    if (desc.id !== root.selectedId)
                        return;
                    root.previewEntry = msg.entry || null;
                    root.previewForId = desc.id;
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

    function sendReq(desc, req) {
        if (!root.socket || !root.socket.connected)
            return; // socket is down/respawning; the reconnect re-queries
        root.reqQueue.push(desc);
        root.socket.write(JSON.stringify(req) + "\n");
        root.socket.flush();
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
        const q = root.query.trim();
        sendReq({
            kind: "list"
        }, {
            op: "list",
            query: q.length ? q : undefined,
            category: root.tab.categories.length ? root.tab.categories : undefined,
            limit: 100,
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
    onSelectedIdChanged: previewDebounce.restart()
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
    // `backend` is one row from `llm_backends` ({kind, key, label}), or null to let
    // the prompt's own config decide. Which request field the key goes in is the
    // only thing `kind` is for: a harness id and an `api` spec are different
    // backends, and the daemon rejects a prompt that names both.
    function runLlm(promptId, label, mode, backend) {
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
            id: root.llmForId,
            prompt: promptId
        };
        if (mode)
            req.mode = mode;
        if (backend && backend.kind === "harness")
            req.harness = backend.key;
        else if (backend && backend.kind === "api")
            req.api = backend.key;
        root.llmRunLabel = (label || promptId) + (backend ? "  ·  " + backend.key : "") + (mode === "tmux" ? "  ·  tmux" : "");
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
            label: c.preview,
            sub: (badge.length ? badge + "  " : "") + c.category + (c.use_count > 1 ? "  ·  x" + c.use_count : ""),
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
                ? "host:" + (root.hostOf(item.label) || root.noHost)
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
                height: 46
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

                Text {
                    id: countText
                    anchors.right: parent.right
                    anchors.rightMargin: 12
                    anchors.verticalCenter: parent.verticalCenter
                    text: root.results.length + (root.results.length === 1 ? " result" : " results")
                    color: theme.subtext
                    font.family: theme.fontMono
                    font.pixelSize: theme.fontSize - 2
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
                    Keys.onPressed: function (e) {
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
                        if (root.bulkConfirmOpen) {
                            if (e.key === Qt.Key_Y || e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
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
                        } else if (e.key === Qt.Key_Tab) {
                            root.previewFocused = !root.previewFocused;
                            e.accepted = true;
                        } else if (root.previewFocused) {
                            // preview has focus: j/k/PgUp/PgDn/^d/^u scroll the flickable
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
                            }
                            e.accepted = true;
                        } else if (e.key === Qt.Key_Down || (e.key === Qt.Key_N && (e.modifiers & Qt.ControlModifier))) {
                            list.currentIndex = root.nextSelectable(list.currentIndex, 1);
                            e.accepted = true;
                        } else if (e.key === Qt.Key_Up || (e.key === Qt.Key_P && (e.modifiers & Qt.ControlModifier) && !(e.modifiers & Qt.AltModifier))) {
                            list.currentIndex = root.nextSelectable(list.currentIndex, -1);
                            e.accepted = true;
                        } else if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
                            const item = root.results[list.currentIndex];
                            if (item && item.kind === "clip") {
                                root.action({
                                    op: "copy",
                                    id: item.id
                                });
                                root.closeRequested();
                            } else if (item && item.kind === "register") {
                                // no id to copy by — the text goes straight to the clipboard
                                root.action({
                                    op: "copy_text",
                                    text: item.content
                                });
                                root.closeRequested();
                            }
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
                            root.treeMode = !root.treeMode;
                            root.collapsed = {};
                            debounce.restart();
                            e.accepted = true;
                        } else if (e.key === Qt.Key_X && (e.modifiers & Qt.ControlModifier) && (e.modifiers & Qt.ShiftModifier)) {
                            root.bulkMode = !root.bulkMode;
                            if (!root.bulkMode)
                                root.bulkSelected = {};
                            e.accepted = true;
                        } else if (e.key === Qt.Key_D && (e.modifiers & Qt.ControlModifier) && (e.modifiers & Qt.ShiftModifier)) {
                            const item = root.results[list.currentIndex];
                            if (item && item.kind === "clip" && item.app_class)
                                root.action({
                                    op: "delete",
                                    app: item.app_class
                                });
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
                        }
                    }
                }
            }

            // Content-type tab bar. Clickable as well as keyed — a tab is the one control
            // here that a user is likely to reach for with the mouse, since it's the only
            // one whose target is visible without knowing a shortcut first.
            Row {
                id: tabBar
                width: parent.width
                height: 26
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
                            font.pixelSize: theme.fontSize - 2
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
                height: parent.height - header.height - tabBar.height - 2 * theme.pad
                spacing: theme.pad

                ListView {
                    id: list
                    width: parent.width * 0.58 - theme.pad / 2
                    height: parent.height
                    clip: true
                    model: root.results
                    currentIndex: 0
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
                        height: isHeader ? (modelData.kind === "header-window" ? 22 : 26) : 44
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

                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                text: modelData.collapsed ? "▸" : "▾"
                                color: theme.subtext
                                font.family: theme.fontMono
                                font.pixelSize: theme.fontSize - 3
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
                                font.pixelSize: theme.fontSize - 3
                            }

                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                width: headerRow.width - 12 - (headerIcon.visible ? 22 : 0)
                                text: modelData.label
                                color: theme.subtext
                                font.family: theme.fontMono
                                font.pixelSize: theme.fontSize - 3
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
                                    color: theme.fg
                                    font.family: theme.fontUi
                                    font.pixelSize: theme.fontSize
                                    elide: Text.ElideRight
                                    width: parent.width
                                }
                                Text {
                                    text: modelData.sub
                                    visible: modelData.sub.length > 0
                                    color: theme.subtext
                                    font.family: theme.fontUi
                                    font.pixelSize: theme.fontSize - 2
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
                                } else if (modelData.kind === "clip") {
                                    root.action({
                                        op: "copy",
                                        id: modelData.id
                                    });
                                    root.closeRequested();
                                }
                            }
                        }
                    }
                }

                // ---- preview pane ----
                Rectangle {
                    id: previewPane
                    width: parent.width * 0.42 - theme.pad / 2
                    height: parent.height
                    radius: theme.radius
                    color: Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.4)
                    clip: true
                    border.width: root.previewFocused ? 1 : 0
                    border.color: theme.accent

                    readonly property var entry: (root.previewEntry && root.previewForId === root.selectedId) ? root.previewEntry : null
                    readonly property bool isImage: previewPane.entry && previewPane.entry.kind === "image"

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

                        // header block: same fields as the TUI's draw_detail
                        Column {
                            width: parent.width
                            spacing: 2
                            Text {
                                width: parent.width
                                text: previewPane.entry ? ("id: " + previewPane.entry.id + "  kind: " + previewPane.entry.kind + "  category: " + previewPane.entry.category) : ""
                                color: theme.fg
                                font.family: theme.fontMono
                                font.pixelSize: theme.fontSize - 2
                                elide: Text.ElideRight
                            }
                            Text {
                                width: parent.width
                                text: previewPane.entry ? ("app: " + (previewPane.entry.app_class || "(unknown)")) : ""
                                color: theme.subtext
                                font.family: theme.fontMono
                                font.pixelSize: theme.fontSize - 2
                                elide: Text.ElideRight
                            }
                            Text {
                                width: parent.width
                                text: previewPane.entry ? ("title: " + (previewPane.entry.window_title || "(none)")) : ""
                                color: theme.subtext
                                font.family: theme.fontMono
                                font.pixelSize: theme.fontSize - 2
                                elide: Text.ElideRight
                            }
                            Text {
                                width: parent.width
                                text: previewPane.entry ? ("source: " + previewPane.entry.source + "  pin: " + root.pinDesc(previewPane.entry)) : ""
                                color: theme.subtext
                                font.family: theme.fontMono
                                font.pixelSize: theme.fontSize - 2
                                elide: Text.ElideRight
                            }
                            Text {
                                width: parent.width
                                text: previewPane.entry ? ("created: " + root.fmtTs(previewPane.entry.created_at) + "  used: " + root.fmtTs(previewPane.entry.last_used_at) + " (x" + previewPane.entry.use_count + ")") : ""
                                color: theme.subtext
                                font.family: theme.fontMono
                                font.pixelSize: theme.fontSize - 2
                                elide: Text.ElideRight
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
                            visible: previewPane.isImage && status !== Image.Error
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
                            source: previewPane.isImage && previewPane.entry.image_path ? ("file://" + previewPane.entry.image_path) : ""
                        }
                        Text {
                            visible: previewPane.isImage && previewImage.status === Image.Error
                            width: parent.width
                            text: previewPane.entry ? ("(image missing: " + previewPane.entry.image_path + ")") : ""
                            color: theme.subtext
                            font.family: theme.fontMono
                            font.pixelSize: theme.fontSize - 2
                            wrapMode: Text.WrapAnywhere
                        }

                        // text content: read-only, capped at ~100KB — entries up to 1MB
                        // choke QML's text layout, so this trims rather than trying to
                        // render the whole thing. No syntax highlighting v1.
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
                                wrapMode: TextEdit.WrapAnywhere
                                color: theme.fg
                                font.family: theme.fontMono
                                font.pixelSize: theme.fontSize - 1
                                text: {
                                    const e = previewPane.entry;
                                    if (!e || !e.content)
                                        return "";
                                    const cap = 100000;
                                    return e.content.length > cap ? e.content.slice(0, cap) + "\n… (truncated)" : e.content;
                                }
                            }
                        }
                    }
                }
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

            Text {
                id: actionsHeader
                width: actionsPopup.width - theme.pad * 2
                wrapMode: Text.WordWrap
                // Key hints are held together with NBSP (\u00a0) and separated by real spaces:
                // this Text wraps, and with plain spaces throughout a break lands INSIDE a hint
                // ("Enter run" split across two lines reads as two hints) or strands the "·" at
                // the start of a line. The escape is deliberate — a literal NBSP in source is
                // invisible and the next editor to touch this line would silently undo it.
                text: "actions\u00a0\u00a0·  j/k,\u00a0Enter,\u00a0Esc"
                color: theme.subtext
                font.family: theme.fontMono
                font.pixelSize: theme.fontSize - 3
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
                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.left: parent.left
                        anchors.leftMargin: 8
                        text: modelData.label
                        color: theme.fg
                        font.family: theme.fontUi
                        font.pixelSize: theme.fontSize - 1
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

            Text {
                id: llmHeader
                width: llmPopup.width - theme.pad * 2
                wrapMode: Text.WordWrap
                // Key hints are held together with NBSP (\u00a0) and separated by real spaces:
                // this Text wraps, and with plain spaces throughout a break lands INSIDE a hint
                // ("Enter run" split across two lines reads as two hints) or strands the "·" at
                // the start of a line. The escape is deliberate — a literal NBSP in source is
                // invisible and the next editor to touch this line would silently undo it.
                text: "llm\u00a0\u00a0·  Enter\u00a0run\u00a0\u00a0·  t\u00a0tmux\u00a0(background)\u00a0\u00a0·  h\u00a0backend\u00a0\u00a0·  Esc"
                color: theme.subtext
                font.family: theme.fontMono
                font.pixelSize: theme.fontSize - 3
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
                        Text {
                            width: parent.width
                            elide: Text.ElideRight
                            text: modelData.label
                            // Greyed label so a misconfigured prompt reads as inactive.
                            color: unavailable ? theme.subtext : theme.fg
                            font.family: theme.fontUi
                            font.pixelSize: theme.fontSize - 1
                        }
                        Text {
                            width: parent.width
                            visible: unavailable && modelData.reason
                            elide: Text.ElideRight
                            text: modelData.reason || ""
                            color: theme.urgent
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

            Text {
                id: llmBackendHeader
                width: llmBackendPopup.width - theme.pad * 2
                wrapMode: Text.WordWrap
                // Key hints are held together with NBSP (\u00a0) and separated by real spaces:
                // this Text wraps, and with plain spaces throughout a break lands INSIDE a hint
                // ("Enter run" split across two lines reads as two hints) or strands the "·" at
                // the start of a line. The escape is deliberate — a literal NBSP in source is
                // invisible and the next editor to touch this line would silently undo it.
                text: "backend for this run\u00a0\u00a0·  j/k,\u00a0Enter,\u00a0Esc"
                color: theme.subtext
                font.family: theme.fontMono
                font.pixelSize: theme.fontSize - 3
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
                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.left: parent.left
                        anchors.leftMargin: 8
                        // The kind prefix is what carries the hierarchy the flat
                        // list gives up: a harness, or a provider's model.
                        text: (modelData.kind === "api" ? "API      " : "Harness  ") + modelData.label + (modelData.key === root.llmBackendDefault ? "  (default)" : "")
                        color: theme.fg
                        font.family: theme.fontUi
                        font.pixelSize: theme.fontSize - 1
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

            Text {
                width: parent.width
                text: {
                    if (root.llmRunning)
                        return "running  ·  " + root.llmRunLabel + "  …";
                    const state = root.llmResultEntryId > 0
                        ? ("saved as #" + root.llmResultEntryId + (root.llmResultCopied ? ", copied" : ""))
                        : (root.llmResultCopied ? "copied, not saved" : "not saved");
                    return root.llmRunLabel + "  ·  " + state + "  ·  c copy  ·  i save  ·  j/k scroll  ·  Esc discards";
                }
                color: theme.subtext
                font.family: theme.fontMono
                font.pixelSize: theme.fontSize - 3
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

            Text {
                text: "pin mode  ·  j/k, Enter, Esc"
                color: theme.subtext
                font.family: theme.fontMono
                font.pixelSize: theme.fontSize - 3
            }

            Repeater {
                model: root.pinModes
                delegate: Rectangle {
                    readonly property bool current: index === root.pinPickerIndex
                    width: pinPickerPopup.width - theme.pad * 2
                    height: 28
                    radius: 4
                    color: current ? Qt.rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.25) : "transparent"
                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.left: parent.left
                        anchors.leftMargin: 8
                        text: root.pinBadge(modelData) + "  " + modelData
                        color: theme.fg
                        font.family: theme.fontUi
                        font.pixelSize: theme.fontSize - 1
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
            Text {
                text: "pin until (e.g. 24h, 30m)  ·  Enter, Esc"
                color: theme.subtext
                font.family: theme.fontMono
                font.pixelSize: theme.fontSize - 3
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
                text: "delete " + root.bulkConfirmIds.length + " selected entries?"
                color: theme.fg
                font.family: theme.fontUi
                font.pixelSize: theme.fontSize
            }
            Text {
                width: bulkConfirmPopup.width - theme.pad * 2
                wrapMode: Text.WordWrap
                text: "y / Enter to confirm  ·  any other key cancels"
                color: theme.subtext
                font.family: theme.fontMono
                font.pixelSize: theme.fontSize - 3
            }
        }
    }
}
