//! Key handling, as a pure function from (key, state) to a command.
//!
//! A port of the QuickShell dialog's single `Keys.onPressed` handler
//! (`ClipboardDialog.qml`, ~lines 1110–1410): sub-modes are checked first and steal all
//! input until closed, in the same order; then the global keys.
//!
//! One deliberate difference. The QML dialog has one focus target — the search field — and
//! bare letters always type. Here the filter input, the list and the preview are separate
//! focus states (the TUI's model), so vim keys (`j`/`k`, `gg`/`G`) work in the list without
//! stealing letters from the search:
//!
//! * the popup opens in **Filter** focus, so typing searches immediately, as in QML;
//! * `Tab` / `Shift-Tab` cycle Filter → List → Preview; `/` jumps back to Filter;
//! * every modifier binding works in Filter and List alike. Preview focus is the exception:
//!   only the preview's own keys (scroll, `/`, media) act and everything else is swallowed,
//!   exactly as `ClipboardDialog.qml`'s preview branch does.
//!
//! The README's key-map table is the record of what is ported; keep the two in step.

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Key {
    /// GPUI's key name, lower-cased: `"a"`, `"enter"`, `"escape"`, `"pagedown"`, `"["`.
    pub key: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// The character the key would type, if any (for the duration prompt).
    pub text: Option<String>,
}

impl Key {
    #[cfg(test)]
    pub fn parse(spec: &str) -> Self {
        let mut k = Key::default();
        let parts: Vec<&str> = spec.split('-').collect();
        let (mods, key) = parts.split_at(parts.len() - 1);
        for m in mods {
            match *m {
                "ctrl" => k.ctrl = true,
                "alt" => k.alt = true,
                "shift" => k.shift = true,
                other => panic!("bad modifier {other}"),
            }
        }
        k.key = key[0].to_string();
        if k.key.chars().count() == 1 {
            k.text = Some(if k.shift {
                k.key.to_uppercase()
            } else {
                k.key.clone()
            });
        }
        k
    }

    fn plain(&self, name: &str) -> bool {
        !self.ctrl && !self.alt && self.key == name
    }

    fn bare(&self, name: &str) -> bool {
        self.plain(name) && !self.shift
    }

    fn ctrl(&self, name: &str) -> bool {
        self.ctrl && !self.alt && !self.shift && self.key == name
    }

    fn alt(&self, name: &str) -> bool {
        self.alt && !self.ctrl && self.key == name
    }

    fn is_enter(&self) -> bool {
        !self.ctrl && !self.alt && (self.key == "enter" || self.key == "return")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Focus {
    #[default]
    Filter,
    List,
    Preview,
}

/// A sub-mode that steals all input until closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overlay {
    #[default]
    None,
    Actions,
    PinPicker,
    PinDuration,
    BulkConfirm,
    /// Ctrl-Shift-D: "Delete all N clips from <app>?" — only `y` deletes.
    AppConfirm,
    Settings,
    /// "Run this command on a pinned / secret-looking clip?" — y runs, anything else cancels.
    ShellConfirm,
    /// The built-in `:edit` editor: it gets every key but Ctrl-S and Esc.
    Editor,
    /// Ctrl-L: the prompts for the selected clip. Enter runs, `t` runs in tmux, `h` picks a
    /// backend first.
    LlmPrompts,
    /// `h` on a prompt: which harness or provider/model this run goes to.
    LlmBackends,
    /// "This clip looks like a credential — send it to <backend>?" before a run whose
    /// backend isn't known to be local. y sends, anything else cancels.
    LlmConfirm,
    /// A run's answer, streaming in or done: copy, store, scroll, or discard.
    LlmResult,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct State {
    pub focus: Focus,
    pub overlay: Overlay,
    pub bulk: bool,
    pub tree: bool,
    /// The first `g` of `gg` was pressed.
    pub pending_g: bool,
    pub settings: SettingsMode,
    /// The `:` command line is open; it takes every key until Enter or Esc.
    pub cmdline: bool,
    /// The search field is empty — `:` there opens the command line instead of typing.
    pub query_empty: bool,
    /// The preview shows a media clip: Space / ←/→ / m drive its player in preview focus.
    pub media: bool,
}

/// Where keys go inside the settings panel — vim's normal / insert / command-line split.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsMode {
    #[default]
    Normal,
    /// A text field's editor has focus; it gets every key but Enter and Esc.
    Edit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    Close,
    Move(isize),
    Page(isize),
    Top,
    Bottom,
    PendingG,
    Copy,
    FocusFilter,
    FocusNext,
    FocusPrev,
    PreviewScroll(f32),
    PreviewPage(f32),
    PreviewTop,
    PreviewBottom,
    TabGoto(usize),
    TabNext,
    TabPrev,
    Collapse,
    Expand,
    ExpandAll,
    CollapseAll,
    ToggleTree,
    ToggleBulk,
    Delete,
    DeleteApp,
    OpenPinPicker,
    OpenActions,
    OpenSettings,
    /// Settings: step the selected value by ±1.
    SettingsAdjust(i32),
    /// Settings: back to inherited.
    SettingsReset,
    /// Settings: start editing the selected text field.
    SettingsEdit,
    /// Settings: Esc in normal mode — leave if nothing is unsaved, else say how.
    SettingsLeave,
    EditCommit,
    EditCancel,
    CommandStart,
    CommandPush(String),
    CommandPop,
    CommandRun,
    CommandCancel,
    /// Tab in the command line.
    CommandComplete,
    /// ↑/↓ in the command line: older/newer history.
    CommandHistory(i32),
    /// Ctrl-C: stop a running command, else close the command line.
    Interrupt,
    /// Editor: store the edited text as a new clip.
    EditorSave,
    /// Editor: Esc — close, or arm "Esc again to discard" when there are unsaved edits.
    EditorLeave,
    /// Ctrl-Y: copy the command output.
    OutputYank,
    /// Ctrl-S: store the command output as a clip.
    OutputSave,
    /// PgUp/PgDn in the command line: scroll the output block.
    OutputScroll(f32),
    /// Ctrl-L: the LLM prompt list for the selected clip.
    OpenLlm,
    /// Ctrl-I: load the selected clip's remote images (`[remote] preview_images = "ask"`).
    FetchRemote,
    /// Preview, on a media clip: Space — play / pause (fetching remote media first).
    MediaToggle,
    /// ←/→: seek by this many milliseconds.
    MediaSeek(i64),
    /// m: mute / unmute.
    MediaMute,
    /// `t` on a prompt: run it in a background tmux session.
    LlmTmux,
    /// `h` on a prompt: pick the backend for this run.
    LlmBackendPicker,
    /// Result view: `c` / `y` — copy the answer.
    LlmCopy,
    /// Result view: `i` — store the answer as a clip.
    LlmInsert,
    /// Result view: Enter — copy and close.
    LlmCopyClose,
    /// Result view: j/k (lines) and PgDn/PgUp, ^d/^u (pages).
    LlmScroll(f32),
    LlmPage(f32),
    OverlayMove(isize),
    OverlayAccept,
    OverlayClose,
    BulkToggle,
    BulkAll,
    BulkNone,
    BulkAccept,
    DurationPush(String),
    DurationPop,
    /// Consumed and ignored — sub-modes swallow everything they don't use.
    Swallow,
}

/// `None` = not ours: let the focused widget (the filter input) have the key.
/// [`map`], with macOS Command standing in for Alt.
///
/// The popup's Alt shortcuts (tabs, pin, tree, …) are on the key beside Ctrl, which on Linux
/// sends Alt. On a Mac that key is often Command: macOS keyboards put it there, and remapping
/// Option and Command (System Settings → Modifier Keys) is common for keyboards built around
/// the Linux layout. So with `command` held, the key is tried as its Alt combination first,
/// and that wins only when it is one of the popup's own shortcuts. Anything else falls back
/// to the key without Alt — exactly what it did before — so Cmd+V, Cmd+C and Cmd+A still
/// reach the search field. Option keeps working as Alt too.
pub fn map_with_command(k: &Key, command: bool, s: &State) -> Option<Cmd> {
    if command && !k.alt && !k.ctrl {
        let as_alt = Key {
            alt: true,
            ..k.clone()
        };
        if let Some(c) = map(&as_alt, s).filter(|c| *c != Cmd::Swallow) {
            return Some(c);
        }
    }
    map(k, s)
}

pub fn map(k: &Key, s: &State) -> Option<Cmd> {
    use Cmd::*;

    // ---- the `:` command line owns the keyboard while open ----
    if s.cmdline {
        return Some(if k.is_enter() {
            CommandRun
        } else if k.plain("escape") || k.ctrl("[") {
            CommandCancel
        } else if k.ctrl("c") {
            Interrupt
        } else if k.ctrl("y") {
            OutputYank
        } else if k.ctrl("s") {
            OutputSave
        } else if k.plain("pagedown") {
            OutputScroll(0.9)
        } else if k.plain("pageup") {
            OutputScroll(-0.9)
        } else if k.plain("backspace") {
            CommandPop
        } else if k.plain("tab") && !k.shift {
            CommandComplete
        } else if k.plain("up") || k.ctrl("p") {
            CommandHistory(-1)
        } else if k.plain("down") || k.ctrl("n") {
            CommandHistory(1)
        } else if let (false, false, Some(t)) = (k.ctrl, k.alt, k.text.as_ref()) {
            CommandPush(t.clone())
        } else {
            Swallow
        });
    }

    // ---- sub-modes, in the QML handler's order ----
    match s.overlay {
        Overlay::LlmPrompts => {
            return Some(if k.plain("escape") {
                OverlayClose
            } else if k.plain("down") || k.ctrl("n") || k.bare("j") {
                OverlayMove(1)
            } else if k.plain("up") || k.ctrl("p") || k.bare("k") {
                OverlayMove(-1)
            } else if k.is_enter() {
                OverlayAccept
            } else if k.bare("t") {
                LlmTmux
            } else if k.bare("h") {
                LlmBackendPicker
            } else {
                Swallow
            });
        }
        Overlay::LlmBackends => {
            return Some(if k.plain("escape") {
                OverlayClose
            } else if k.plain("down") || k.ctrl("n") || k.bare("j") {
                OverlayMove(1)
            } else if k.plain("up") || k.ctrl("p") || k.bare("k") {
                OverlayMove(-1)
            } else if k.is_enter() {
                OverlayAccept
            } else {
                Swallow
            });
        }
        // QML's result view: c/y copy, i store, Enter copy + close, Esc discards.
        Overlay::LlmResult => {
            return Some(if k.plain("escape") {
                OverlayClose
            } else if k.bare("c") || k.bare("y") {
                LlmCopy
            } else if k.bare("i") {
                LlmInsert
            } else if k.is_enter() {
                LlmCopyClose
            } else if k.bare("j") || k.plain("down") {
                LlmScroll(1.0)
            } else if k.bare("k") || k.plain("up") {
                LlmScroll(-1.0)
            } else if k.plain("pagedown") || k.ctrl("d") {
                LlmPage(0.9)
            } else if k.plain("pageup") || k.ctrl("u") {
                LlmPage(-0.9)
            } else {
                Swallow
            });
        }
        Overlay::Actions => {
            return Some(if k.plain("escape") {
                OverlayClose
            } else if k.plain("down") || k.ctrl("n") || k.bare("j") {
                OverlayMove(1)
            } else if k.plain("up") || k.ctrl("p") || k.bare("k") {
                OverlayMove(-1)
            } else if k.is_enter() {
                OverlayAccept
            } else {
                Swallow
            });
        }
        Overlay::PinDuration => {
            return Some(if k.plain("escape") {
                OverlayClose
            } else if k.is_enter() {
                OverlayAccept
            } else if k.plain("backspace") {
                DurationPop
            } else if let (false, false, Some(t)) = (k.ctrl, k.alt, k.text.as_ref()) {
                DurationPush(t.clone())
            } else {
                Swallow
            });
        }
        Overlay::PinPicker => {
            return Some(if k.plain("escape") {
                OverlayClose
            } else if k.plain("down") || k.bare("j") || k.ctrl("n") {
                OverlayMove(1)
            } else if k.plain("up") || k.bare("k") || k.ctrl("p") {
                OverlayMove(-1)
            } else if k.is_enter() {
                OverlayAccept
            } else {
                Swallow
            });
        }
        Overlay::Settings => {
            return match s.settings {
                // The field editor owns the keyboard; only Enter and Esc are ours.
                SettingsMode::Edit => {
                    if k.is_enter() {
                        Some(EditCommit)
                    } else if k.plain("escape") {
                        Some(EditCancel)
                    } else {
                        None
                    }
                }
                // Enter never saves here: everywhere else in the popup it means "copy and
                // close", so saving is `:w`, as in vim.
                SettingsMode::Normal => Some(if k.plain("escape") {
                    SettingsLeave
                } else if k.text.as_deref() == Some(":") && !k.ctrl && !k.alt {
                    CommandStart
                } else if k.is_enter() || k.bare("i") {
                    SettingsEdit
                } else if k.plain("down")
                    || k.bare("j")
                    || k.ctrl("n")
                    || k.plain("tab") && !k.shift
                {
                    OverlayMove(1)
                } else if k.plain("up") || k.bare("k") || k.ctrl("p") || k.plain("tab") && k.shift {
                    OverlayMove(-1)
                } else if k.plain("right") || k.bare("l") || k.plain("+") || k.plain("=") {
                    SettingsAdjust(1)
                } else if k.plain("left") || k.bare("h") || k.plain("-") {
                    SettingsAdjust(-1)
                } else if k.bare("r") {
                    SettingsReset
                } else {
                    Swallow
                }),
            };
        }
        Overlay::Editor => {
            return if k.ctrl("s") {
                Some(EditorSave)
            } else if k.plain("escape") {
                Some(EditorLeave)
            } else {
                None
            };
        }
        // Only `y` runs: Enter would be too easy to hit by reflex on a secret.
        Overlay::ShellConfirm | Overlay::LlmConfirm => {
            return Some(if k.bare("y") {
                OverlayAccept
            } else {
                OverlayClose
            });
        }
        // Any key answers the confirm: only `y` deletes. Enter opened the bulk prompt, so
        // a held or repeated Enter must not also confirm it.
        Overlay::BulkConfirm | Overlay::AppConfirm => {
            return Some(if k.bare("y") {
                OverlayAccept
            } else {
                OverlayClose
            });
        }
        Overlay::None => {}
    }

    if s.bulk {
        return Some(if k.plain("escape") {
            ToggleBulk
        } else if k.bare("space") {
            BulkToggle
        } else if k.plain("a") && k.shift {
            BulkNone
        } else if k.bare("a") {
            BulkAll
        } else if k.plain("down") || k.bare("j") {
            Move(1)
        } else if k.plain("up") || k.bare("k") {
            Move(-1)
        } else if k.is_enter() {
            BulkAccept
        } else if k.ctrl && k.shift && k.key == "x" {
            ToggleBulk
        } else {
            Swallow
        });
    }

    if k.plain("escape") {
        return Some(Close);
    }
    if k.key == "tab" && !k.ctrl && !k.alt {
        return Some(if k.shift { FocusPrev } else { FocusNext });
    }

    // `:` opens the command line, as in vim — from the list, the preview, or an empty search
    // field. Mid-search it is just a character (`foo:bar` still searches).
    if k.text.as_deref() == Some(":")
        && !k.ctrl
        && !k.alt
        && (s.focus != Focus::Filter || s.query_empty)
    {
        return Some(CommandStart);
    }

    // Ctrl-I loads remote images from any focus: it is the preview it acts on.
    if k.ctrl("i") {
        return Some(FetchRemote);
    }

    // Ctrl-Space plays / pauses the selected media clip from any pane. With no media clip it
    // is swallowed, so the filter never gets a stray space.
    if k.ctrl("space") {
        return Some(if s.media { MediaToggle } else { Swallow });
    }

    // A media clip in the preview: the QML dialog's player keys.
    if s.focus == Focus::Preview && s.media && !k.ctrl && !k.alt {
        if k.bare("space") {
            return Some(MediaToggle);
        }
        if k.plain("left") {
            return Some(MediaSeek(-5000));
        }
        if k.plain("right") {
            return Some(MediaSeek(5000));
        }
        if k.bare("m") {
            return Some(MediaMute);
        }
    }

    if s.focus == Focus::Preview {
        // QML: with the preview focused, j/k/PgUp/PgDn/^d/^u/g/G scroll it and nothing else
        // fires — list-mutating keys only act on the list.
        return Some(if k.bare("j") || k.plain("down") {
            PreviewScroll(1.0)
        } else if k.bare("k") || k.plain("up") {
            PreviewScroll(-1.0)
        } else if k.plain("pagedown") || k.ctrl("d") {
            PreviewPage(0.9)
        } else if k.plain("pageup") || k.ctrl("u") {
            PreviewPage(-0.9)
        } else if k.plain("g") && k.shift {
            PreviewBottom
        } else if k.bare("g") {
            PreviewTop
        } else if k.plain("/") {
            FocusFilter
        } else {
            Swallow
        });
    }

    // ---- list navigation: both Filter and List focus ----
    if k.plain("down") || k.ctrl("n") {
        return Some(Move(1));
    }
    if k.plain("up") || k.ctrl("p") {
        return Some(Move(-1));
    }
    if k.plain("pagedown") {
        return Some(Page(1));
    }
    if k.plain("pageup") {
        return Some(Page(-1));
    }
    if k.is_enter() {
        return Some(Copy);
    }

    // ---- vim keys: List focus only, so they never eat a typed letter ----
    if s.focus == Focus::List {
        if k.bare("g") {
            return Some(if s.pending_g { Top } else { PendingG });
        }
        if k.plain("g") && k.shift {
            return Some(Bottom);
        }
        if k.bare("j") {
            return Some(Move(1));
        }
        if k.bare("k") {
            return Some(Move(-1));
        }
        // ^d is delete (QML); ^u has no QML meaning in the list, so it pages like the TUI.
        if k.ctrl("u") {
            return Some(Page(-1));
        }
        if k.plain("/") || k.bare("i") {
            return Some(FocusFilter);
        }
    }

    // ---- global modifier bindings, QML order ----
    if k.alt("]") {
        return Some(TabNext);
    }
    if k.alt("[") {
        return Some(TabPrev);
    }
    if k.alt
        && !k.ctrl
        && k.key.len() == 1
        && let Some(d @ 1..=9) = k.key.chars().next().and_then(|c| c.to_digit(10))
    {
        return Some(TabGoto(d as usize - 1));
    }
    if s.tree && k.alt("h") {
        return Some(Collapse);
    }
    if s.tree && k.alt("l") {
        return Some(Expand);
    }
    if k.alt("r") {
        return Some(ExpandAll);
    }
    if k.alt("m") {
        return Some(CollapseAll);
    }
    if k.ctrl("t") {
        return Some(ToggleTree);
    }
    if k.ctrl && k.shift && !k.alt && k.key == "x" {
        return Some(ToggleBulk);
    }
    if k.ctrl && k.shift && !k.alt && k.key == "d" {
        return Some(DeleteApp);
    }
    if k.ctrl("d") {
        return Some(Delete);
    }
    if k.alt("p") {
        return Some(OpenPinPicker);
    }
    if k.ctrl("a") {
        return Some(OpenActions);
    }
    if k.ctrl(",") {
        return Some(OpenSettings);
    }
    if k.ctrl("l") {
        return Some(OpenLlm);
    }

    match s.focus {
        // Anything else in the list is swallowed: a stray letter mustn't type into a field
        // that doesn't have focus.
        Focus::List => Some(Swallow),
        _ => None,
    }
}

/// The Ctrl-Shift-D confirm may only open over a bare list that is not closing: its dry-run
/// probe answers asynchronously, and must not clobber an overlay opened meanwhile.
pub fn can_open_app_confirm(overlay: Overlay, closing: bool) -> bool {
    overlay == Overlay::None && !closing
}

/// Key names in shown text, in the platform's own spelling: on macOS `Ctrl+` is `⌃`, `Alt+`
/// is `⌘` (Command, which [`map_with_command`] accepts for Alt; Option still works) and
/// `Shift+` is `⇧`, so `Ctrl+Shift+X` reads `⌃⇧X`. Labels only: the matching above is on the
/// modifier flags and the base key, not on what the key types (`⌥P` types `π`).
///
/// Hint strings are written once, in the Linux spelling, and pass through here at render
/// time; elsewhere this is the identity.
pub fn platform_keys(text: &str) -> std::borrow::Cow<'_, str> {
    if cfg!(target_os = "macos") {
        mac_keys(text)
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

fn mac_keys(text: &str) -> std::borrow::Cow<'_, str> {
    if !(text.contains("Ctrl+") || text.contains("Alt+") || text.contains("Shift+")) {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(
        text.replace("Ctrl+", "⌃")
            .replace("Alt+", "⌘")
            .replace("Shift+", "⇧"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use Cmd::*;

    #[test]
    fn mac_key_names() {
        assert_eq!(mac_keys("Ctrl+Shift+X bulk delete"), "⌃⇧X bulk delete");
        assert_eq!(
            mac_keys("Alt+P pin  ·  Ctrl+A actions"),
            "⌘P pin  ·  ⌃A actions"
        );
        assert_eq!(mac_keys("Alt+[ / Alt+] switch tab"), "⌘[ / ⌘] switch tab");
        assert_eq!(mac_keys("Settings  (Ctrl+,)"), "Settings  (⌃,)");
        assert_eq!(
            mac_keys("▶ playing · Ctrl+Space pause"),
            "▶ playing · ⌃Space pause"
        );
        // vim-style keys and plain text are left alone
        assert_eq!(
            mac_keys("j/k ^d/^u g/G  ·  Esc leave"),
            "j/k ^d/^u g/G  ·  Esc leave"
        );
        assert!(matches!(mac_keys("plain"), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn command_stands_in_for_alt_only_on_popup_shortcuts() {
        let s = State::default();
        let cmd = |name: &str| Key {
            key: name.into(),
            text: Some(name.into()),
            ..Default::default()
        };
        // the Alt shortcuts answer to Command
        assert_eq!(map_with_command(&cmd("]"), true, &s), Some(TabNext));
        assert_eq!(map_with_command(&cmd("["), true, &s), Some(TabPrev));
        assert_eq!(map_with_command(&cmd("3"), true, &s), Some(TabGoto(2)));
        assert_eq!(
            map_with_command(&cmd("p"), true, &s),
            map(&Key::parse("alt-p"), &s)
        );
        // Cmd+V / Cmd+C are not popup shortcuts: they map as before, with no Alt added
        for k in ["v", "c", "a", "x", "z"] {
            assert_eq!(
                map_with_command(&cmd(k), true, &s),
                map(&cmd(k), &s),
                "cmd-{k}"
            );
        }
        // without Command nothing changes
        assert_eq!(map_with_command(&cmd("]"), false, &s), map(&cmd("]"), &s));
        // Ctrl and Option combinations are left alone
        assert_eq!(
            map_with_command(&Key::parse("ctrl-l"), true, &s),
            Some(OpenLlm)
        );
        assert_eq!(
            map_with_command(&Key::parse("alt-]"), true, &s),
            Some(TabNext)
        );
    }

    fn st(focus: Focus) -> State {
        State {
            focus,
            ..Default::default()
        }
    }

    fn m(spec: &str, s: State) -> Option<Cmd> {
        map(&Key::parse(spec), &s)
    }

    #[test]
    fn filter_focus_lets_letters_type() {
        let s = st(Focus::Filter);
        assert_eq!(m("j", s), None);
        assert_eq!(m("shift-g", s), None);
        assert_eq!(m("down", s), Some(Move(1)));
        assert_eq!(m("ctrl-n", s), Some(Move(1)));
        assert_eq!(m("ctrl-p", s), Some(Move(-1)));
        assert_eq!(m("enter", s), Some(Copy));
        assert_eq!(m("escape", s), Some(Close));
        assert_eq!(m("pagedown", s), Some(Page(1)));
    }

    #[test]
    fn list_focus_vim_keys() {
        let s = st(Focus::List);
        assert_eq!(m("j", s), Some(Move(1)));
        assert_eq!(m("k", s), Some(Move(-1)));
        assert_eq!(m("shift-g", s), Some(Bottom));
        assert_eq!(m("g", s), Some(PendingG));
        assert_eq!(
            m(
                "g",
                State {
                    pending_g: true,
                    ..s
                }
            ),
            Some(Top)
        );
        assert_eq!(m("ctrl-u", s), Some(Page(-1)));
        assert_eq!(m("ctrl-d", s), Some(Delete));
        assert_eq!(m("/", s), Some(FocusFilter));
        assert_eq!(m("x", s), Some(Swallow));
    }

    #[test]
    fn preview_focus_scrolls_only() {
        let s = st(Focus::Preview);
        assert_eq!(m("j", s), Some(PreviewScroll(1.0)));
        assert_eq!(m("ctrl-d", s), Some(PreviewPage(0.9)));
        assert_eq!(m("ctrl-u", s), Some(PreviewPage(-0.9)));
        assert_eq!(m("shift-g", s), Some(PreviewBottom));
        assert_eq!(m("g", s), Some(PreviewTop));
        assert_eq!(m("enter", s), Some(Swallow));
        assert_eq!(m("tab", s), Some(FocusNext));
        assert_eq!(m("escape", s), Some(Close));
    }

    #[test]
    fn global_bindings() {
        let s = st(Focus::Filter);
        assert_eq!(m("alt-]", s), Some(TabNext));
        assert_eq!(m("alt-[", s), Some(TabPrev));
        assert_eq!(m("alt-3", s), Some(TabGoto(2)));
        assert_eq!(m("ctrl-t", s), Some(ToggleTree));
        assert_eq!(m("ctrl-shift-x", s), Some(ToggleBulk));
        assert_eq!(m("ctrl-shift-d", s), Some(DeleteApp));
        assert_eq!(m("alt-p", s), Some(OpenPinPicker));
        assert_eq!(m("ctrl-a", s), Some(OpenActions));
        assert_eq!(m("ctrl-l", s), Some(OpenLlm));
        assert_eq!(m("ctrl-l", st(Focus::List)), Some(OpenLlm));
        assert_eq!(
            m("ctrl-l", st(Focus::Preview)),
            Some(Swallow),
            "list keys only"
        );
        // tree folding only in tree mode, like QML
        assert_eq!(m("alt-h", s), None);
        assert_eq!(m("alt-h", State { tree: true, ..s }), Some(Collapse));
        assert_eq!(m("alt-r", s), Some(ExpandAll));
        assert_eq!(m("ctrl-i", s), Some(FetchRemote));
        assert_eq!(m("ctrl-i", st(Focus::List)), Some(FetchRemote));
        assert_eq!(m("ctrl-i", st(Focus::Preview)), Some(FetchRemote));
        assert_eq!(m("shift-tab", s), Some(FocusPrev));
    }

    #[test]
    fn sub_modes_steal_input() {
        let a = State {
            overlay: Overlay::Actions,
            ..Default::default()
        };
        assert_eq!(m("escape", a), Some(OverlayClose));
        assert_eq!(m("ctrl-n", a), Some(OverlayMove(1)));
        assert_eq!(m("enter", a), Some(OverlayAccept));
        assert_eq!(m("q", a), Some(Swallow));

        let d = State {
            overlay: Overlay::PinDuration,
            ..Default::default()
        };
        assert_eq!(m("2", d), Some(DurationPush("2".into())));
        assert_eq!(m("backspace", d), Some(DurationPop));

        let c = State {
            overlay: Overlay::BulkConfirm,
            ..Default::default()
        };
        assert_eq!(m("y", c), Some(OverlayAccept));
        assert_eq!(m("n", c), Some(OverlayClose));

        let b = State {
            bulk: true,
            ..Default::default()
        };
        assert_eq!(m("space", b), Some(BulkToggle));
        assert_eq!(m("a", b), Some(BulkAll));
        assert_eq!(m("shift-a", b), Some(BulkNone));
        assert_eq!(m("escape", b), Some(ToggleBulk));
        assert_eq!(m("enter", b), Some(BulkAccept));
        assert_eq!(m("z", b), Some(Swallow));
    }

    #[test]
    fn app_confirm_never_clobbers_another_overlay() {
        assert!(can_open_app_confirm(Overlay::None, false));
        assert!(!can_open_app_confirm(Overlay::None, true));
        for o in [
            Overlay::Settings,
            Overlay::ShellConfirm,
            Overlay::BulkConfirm,
            Overlay::AppConfirm,
            Overlay::Actions,
        ] {
            assert!(!can_open_app_confirm(o, false), "{o:?}");
        }
    }

    #[test]
    fn delete_app_asks_first_and_only_y_confirms() {
        // Ctrl-Shift-D maps to DeleteApp, which only probes the count and opens the
        // confirm; it never deletes by itself.
        assert_eq!(m("ctrl-shift-d", State::default()), Some(DeleteApp));
        for overlay in [Overlay::AppConfirm, Overlay::BulkConfirm] {
            let s = State {
                overlay,
                ..Default::default()
            };
            assert_eq!(m("y", s), Some(OverlayAccept));
            // Enter opened the bulk prompt, so it must not also confirm it.
            for k in ["enter", "n", "escape", "space", "ctrl-shift-d", "ctrl-d"] {
                assert_eq!(m(k, s), Some(OverlayClose), "{k} cancels");
            }
        }
    }

    #[test]
    fn settings_panel_modes() {
        let st = State {
            overlay: Overlay::Settings,
            ..Default::default()
        };
        assert_eq!(m("l", st), Some(SettingsAdjust(1)));
        assert_eq!(m("left", st), Some(SettingsAdjust(-1)));
        assert_eq!(m("j", st), Some(OverlayMove(1)));
        assert_eq!(m("r", st), Some(SettingsReset));
        assert_eq!(m("enter", st), Some(SettingsEdit), "Enter never saves");
        assert_eq!(m("i", st), Some(SettingsEdit));
        assert_eq!(m("escape", st), Some(SettingsLeave));
        let colon = Key {
            key: ";".into(),
            shift: true,
            text: Some(":".into()),
            ..Default::default()
        };
        assert_eq!(map(&colon, &st), Some(CommandStart));
        assert_eq!(m("ctrl-,", State::default()), Some(OpenSettings));

        let ed = State {
            settings: SettingsMode::Edit,
            ..st
        };
        assert_eq!(m("j", ed), None, "the field editor types it");
        assert_eq!(m("ctrl-a", ed), None);
        assert_eq!(m("enter", ed), Some(EditCommit));
        assert_eq!(m("escape", ed), Some(EditCancel));

        let cmd = State {
            cmdline: true,
            ..st
        };
        assert_eq!(m("w", cmd), Some(CommandPush("w".into())));
        assert_eq!(m("backspace", cmd), Some(CommandPop));
        assert_eq!(m("enter", cmd), Some(CommandRun));
        assert_eq!(m("escape", cmd), Some(CommandCancel));
    }

    #[test]
    fn command_line() {
        let colon = Key {
            key: ";".into(),
            shift: true,
            text: Some(":".into()),
            ..Default::default()
        };
        assert_eq!(map(&colon, &st(Focus::List)), Some(CommandStart));
        assert_eq!(map(&colon, &st(Focus::Preview)), Some(CommandStart));
        assert_eq!(map(&colon, &st(Focus::Filter)), None, "mid-search it types");
        let empty = State {
            query_empty: true,
            ..st(Focus::Filter)
        };
        assert_eq!(
            map(&colon, &empty),
            Some(CommandStart),
            "empty search: command line"
        );
        let c = State {
            cmdline: true,
            ..st(Focus::List)
        };
        assert_eq!(m("tab", c), Some(CommandComplete));
        assert_eq!(m("up", c), Some(CommandHistory(-1)));
        assert_eq!(m("ctrl-n", c), Some(CommandHistory(1)));
        assert_eq!(m("ctrl-c", c), Some(Interrupt));
        assert_eq!(m("escape", c), Some(CommandCancel));
        assert_eq!(m("ctrl-y", c), Some(OutputYank));
        assert_eq!(m("ctrl-s", c), Some(OutputSave));
        assert_eq!(m("pagedown", c), Some(OutputScroll(0.9)));
        let sc = State {
            overlay: Overlay::ShellConfirm,
            ..Default::default()
        };
        assert_eq!(m("y", sc), Some(OverlayAccept));
        assert_eq!(m("enter", sc), Some(OverlayClose), "Enter does not confirm");
        let lc = State {
            overlay: Overlay::LlmConfirm,
            ..Default::default()
        };
        assert_eq!(m("y", lc), Some(OverlayAccept));
        assert_eq!(m("enter", lc), Some(OverlayClose), "Enter does not send");
        assert_eq!(m("shift-y", lc), Some(OverlayClose), "only a bare y sends");
        assert_eq!(
            m("j", c),
            Some(CommandPush("j".into())),
            "the command line beats list keys"
        );
        let sc = State {
            cmdline: true,
            overlay: Overlay::Settings,
            ..Default::default()
        };
        assert_eq!(m("l", sc), Some(CommandPush("l".into())));
    }

    #[test]
    fn llm_panels() {
        let p = State {
            overlay: Overlay::LlmPrompts,
            ..st(Focus::Filter)
        };
        assert_eq!(m("enter", p), Some(OverlayAccept));
        assert_eq!(m("t", p), Some(LlmTmux));
        assert_eq!(m("h", p), Some(LlmBackendPicker));
        assert_eq!(m("j", p), Some(OverlayMove(1)));
        assert_eq!(m("ctrl-p", p), Some(OverlayMove(-1)));
        assert_eq!(m("escape", p), Some(OverlayClose));
        assert_eq!(m("x", p), Some(Swallow), "nothing types into the search");
        assert_eq!(m("shift-t", p), Some(Swallow));

        let b = State {
            overlay: Overlay::LlmBackends,
            ..p
        };
        assert_eq!(m("down", b), Some(OverlayMove(1)));
        assert_eq!(m("k", b), Some(OverlayMove(-1)));
        assert_eq!(m("enter", b), Some(OverlayAccept));
        assert_eq!(m("t", b), Some(Swallow), "t only on the prompt list");
        assert_eq!(m("escape", b), Some(OverlayClose));

        let r = State {
            overlay: Overlay::LlmResult,
            ..p
        };
        assert_eq!(m("c", r), Some(LlmCopy));
        assert_eq!(m("y", r), Some(LlmCopy));
        assert_eq!(m("i", r), Some(LlmInsert));
        assert_eq!(m("enter", r), Some(LlmCopyClose));
        assert_eq!(m("escape", r), Some(OverlayClose));
        assert_eq!(m("j", r), Some(LlmScroll(1.0)));
        assert_eq!(m("up", r), Some(LlmScroll(-1.0)));
        assert_eq!(m("pagedown", r), Some(LlmPage(0.9)));
        assert_eq!(m("ctrl-d", r), Some(LlmPage(0.9)), "a page, not delete");
        assert_eq!(m("ctrl-u", r), Some(LlmPage(-0.9)));
        assert_eq!(m("ctrl-l", r), Some(Swallow));
        let colon = Key {
            key: ";".into(),
            shift: true,
            text: Some(":".into()),
            ..Default::default()
        };
        assert_eq!(map(&colon, &r), Some(Swallow));
    }

    #[test]
    fn built_in_editor_owns_the_keys() {
        let e = State {
            overlay: Overlay::Editor,
            focus: Focus::List,
            ..Default::default()
        };
        assert_eq!(m("ctrl-s", e), Some(EditorSave));
        assert_eq!(m("escape", e), Some(EditorLeave));
        assert_eq!(
            m("j", e),
            None,
            "typed into the editor, not list navigation"
        );
        assert_eq!(m("enter", e), None, "a newline, not copy-and-close");
        let colon = Key {
            key: ";".into(),
            shift: true,
            text: Some(":".into()),
            ..Default::default()
        };
        assert_eq!(map(&colon, &e), None, "a colon, not the command line");
    }

    #[test]
    fn ctrl_space_toggles_media_from_any_pane() {
        for focus in [Focus::Filter, Focus::List, Focus::Preview] {
            let media = State {
                media: true,
                ..st(focus)
            };
            assert_eq!(m("ctrl-space", media), Some(MediaToggle), "{focus:?}");
            // not a media clip: swallowed, so the filter gets no space
            assert_eq!(m("ctrl-space", st(focus)), Some(Swallow), "{focus:?}");
        }
    }

    #[test]
    fn media_keys_only_on_a_media_clip_in_the_preview() {
        let media = State {
            media: true,
            ..st(Focus::Preview)
        };
        assert_eq!(m("space", media), Some(MediaToggle));
        assert_eq!(m("left", media), Some(MediaSeek(-5000)));
        assert_eq!(m("right", media), Some(MediaSeek(5000)));
        assert_eq!(m("m", media), Some(MediaMute));
        // j/k still scroll
        assert_eq!(m("j", media), Some(PreviewScroll(1.0)));
        // not a media clip, or not the preview: unchanged
        assert_eq!(m("space", st(Focus::Preview)), Some(Swallow));
        let list = State {
            media: true,
            ..st(Focus::List)
        };
        assert_ne!(m("m", list), Some(MediaMute));
        assert_eq!(
            m(
                "space",
                State {
                    media: true,
                    ..st(Focus::Filter)
                }
            ),
            None
        );
    }
}
