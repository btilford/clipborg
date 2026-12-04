//! The popup window's view: GPUI rendering + IPC wiring over the pure [`Model`] and
//! [`keymap`]. Layout follows the QuickShell dialog: header (wordmark · search · count),
//! tab bar, list | preview, with sub-mode overlays drawn over the body.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clipborg_ipc::client::{self, Client};
use clipborg_ipc::empty::{self, EmptyState};
use clipborg_ipc::theme::Rgb;
use clipborg_ipc::{
    ActionRef, ActionsResp, ConfigResp, DeleteReq, Entry, EntryReq, FetchKind, FetchReq, FetchResp,
    GetResp, InsertReq, InsertResp, InspectResp, ListResp, OkResp, RegistersResp, RemoteMode,
    Request,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::text::TextView;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::de::DeserializeOwned;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::keymap::{self, Cmd, Focus, Key, Overlay, SettingsMode};
use crate::media_slot::{MediaPlayer, PlayState};
use crate::model::{Click, Model, Row, RowKind, parse_duration_secs};
use crate::preview;
use crate::settings;
use crate::shell;

mod llm;

/// What a `:!` command runs on.
#[derive(Clone)]
enum ShellTarget {
    Clip(i64),
    /// A live nvim register: no entry, just its text.
    Register(String),
}

/// The output block over the command line. Shown, never stored: closing it discards the
/// output unless it was `:yank`ed or `:save`d first.
struct ShellView {
    cmd: String,
    /// "`%s` passed through as-is" — a likely typo for the clip, worth pointing out.
    note: Option<String>,
    /// `None` while running.
    outcome: Option<shell::Outcome>,
    cancel: Arc<AtomicBool>,
}

/// How a command reaches the clip.
#[derive(Clone)]
enum Launch {
    /// `:!` — piped, output shown in the block.
    Pipe,
    /// `:term` — in a terminal window; the popup closes.
    Term,
    /// `:edit` / `:gedit` with an external editor; the result is stored if changed.
    /// `terminal`: `:edit`'s editor, which opens in the terminal unless it is a known
    /// graphical one; `:gedit`'s opens directly unless it is a known terminal program.
    Editor { terminal: bool },
}

struct PendingShell {
    /// The command for Pipe/Term, the editor for Editor.
    cmd: String,
    target: ShellTarget,
    reason: String,
    launch: Launch,
}

/// The built-in `:edit` editor.
struct EditView {
    state: Entity<gpui_component::input::EditorState>,
    filetype: Option<String>,
    base: u64,
    title: String,
    /// Esc once with unsaved text arms this; Esc again discards.
    confirm_discard: bool,
}
use crate::theme::{Backdrop, GuiConfig, Tokens};

const PIN_MODES: [&str; 4] = ["none", "session", "until", "forever"];
/// Rows per Page step. The list is virtualized, so this is a step size, not a measurement.
const PAGE_ROWS: isize = 10;
use clipborg_ipc::theme::{hint_size, overlay_bottom, overlay_top, preview_line, row_height};
/// Content beyond this is cut from the preview: laying out megabytes of text to show the
/// first screenful is the one way a picker can feel slow.
const PREVIEW_MAX_BYTES: usize = 256 * 1024;

fn hsla(c: Rgb) -> Hsla {
    rgb(c.to_u32()).into()
}

/// Map Theme.qml's CSS-generic family names (`sans-serif`, `monospace`) to a concrete family:
/// GPUI loads fonts by family name and does not understand the generics, so passing them
/// through renders in whatever its fallback is. Anything else is a real family name and
/// passes through. Resolved once per name.
fn font_family(name: &str) -> SharedString {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, SharedString>>> = OnceLock::new();
    let generic = matches!(
        name,
        "sans-serif" | "sans" | "serif" | "monospace" | "mono" | "system-ui"
    );
    if !generic {
        return SharedString::from(name.to_string());
    }
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache
        .entry(name.to_string())
        .or_insert_with(|| resolve_generic(name).into())
        .clone()
}

#[cfg(target_os = "macos")]
fn resolve_generic(name: &str) -> String {
    match name {
        "monospace" | "mono" => "Menlo".into(),
        _ => ".SystemUIFont".into(),
    }
}

/// fontconfig is the authority on Linux for what `monospace` means on this machine.
#[cfg(not(target_os = "macos"))]
fn resolve_generic(name: &str) -> String {
    let q = if name == "mono" {
        "monospace"
    } else if name == "system-ui" {
        "sans-serif"
    } else {
        name
    };
    std::process::Command::new("fc-match")
        .args(["-f", "%{family[0]}", q])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| name.to_string())
}

/// Push the tokens into gpui-component's global theme so its widgets (the search input,
/// scrollbars) match the hand-drawn parts.
pub fn apply_component_theme(t: &Tokens, cx: &mut App) {
    // Start from gpui-component's stock palette of the same lightness, so every colour not
    // mapped below (Markdown tables, inline code, links…) fits the bg instead of falling
    // through to the light defaults. `change` resets the colours; the overrides follow.
    let mode = if t.is_dark() {
        gpui_component::ThemeMode::Dark
    } else {
        gpui_component::ThemeMode::Light
    };
    if gpui_component::Theme::global(cx).mode != mode {
        gpui_component::Theme::change(mode, None, cx);
    }
    let theme = gpui_component::Theme::global_mut(cx);
    let c = &mut theme.colors;
    c.background = hsla(t.bg);
    c.foreground = hsla(t.fg);
    c.border = hsla(t.surface);
    c.input = hsla(t.surface);
    c.ring = hsla(t.accent);
    c.caret = hsla(t.accent);
    c.primary = hsla(t.accent);
    c.selection = hsla(t.accent).opacity(0.35);
    c.muted = hsla(t.surface);
    c.muted_foreground = hsla(t.subtext);
    c.popover = hsla(t.bg);
    c.scrollbar = transparent_black();
    c.scrollbar_thumb = hsla(t.subtext).opacity(0.5);
    c.scrollbar_thumb_hover = hsla(t.subtext);
    c.list = transparent_black();
    c.list_hover = hsla(t.accent).opacity(0.08);
    c.list_active = hsla(t.accent).opacity(0.2);
    c.list_active_border = hsla(t.accent);
    // Markdown preview. gpui-component's `accent` is a hover/chip fill, not our accent colour.
    c.accent = hsla(t.accent).opacity(0.18);
    c.accent_foreground = hsla(t.fg);
    c.link = hsla(t.accent);
    c.link_hover = hsla(t.accent);
    c.link_active = hsla(t.accent);
    c.table = transparent_black();
    c.table_even = hsla(t.surface).opacity(0.4);
    c.table_head = hsla(t.surface);
    c.table_head_foreground = hsla(t.fg);
    c.table_hover = hsla(t.accent).opacity(0.08);
    c.table_row_border = hsla(t.subtext).opacity(0.3);
    theme.font_family = font_family(&t.font_ui);
    theme.mono_font_family = font_family(&t.font_mono);
    theme.font_size = px(t.font_size);
    theme.mono_font_size = px(t.font_size);
    theme.radius = px(t.radius);
    // Code blocks in the preview: the bundled dark/light syntax palette matching the bg.
    theme.highlight_theme = if t.is_dark() {
        gpui_component::highlighter::HighlightTheme::default_dark()
    } else {
        gpui_component::highlighter::HighlightTheme::default_light()
    };
    // Root (gpui-kit's window root) paints `tokens.background` OPAQUE under everything,
    // which would defeat `surface_opacity`; the frame draws its own translucent surface, so
    // the root's must be clear. Tokens are rebuilt from the colours set above first — editing
    // `colors` alone leaves the tokens, which most widgets read, on the stock theme.
    theme.colors.window_border = transparent_black();
    theme.tokens = (&theme.colors).into();
    theme.tokens.background = transparent_black().into();
    // Field edits on the global don't reach the Base layer (scrollbars) or the text-view
    // defaults (the code-block highlighter, which captures `highlight_theme`) until this.
    gpui_component::Theme::sync_base(cx);
}

pub struct Options {
    pub close_on_blur: bool,
    /// Search text to open with (`--query`).
    pub query: Option<String>,
    /// gui.toml — watched, and where the settings screen saves.
    pub config_path: Option<PathBuf>,
    /// Open straight into the settings screen (`--settings`).
    pub open_settings: bool,
    /// `-c` commands, run in order once the first page of history has loaded (so a `:!`
    /// has a selected clip to run on).
    pub commands: Vec<String>,
}

/// The window backdrop for these tokens. Mica is a Windows 11 material; elsewhere it is plain
/// blur, so one gui.toml works on every machine.
pub fn window_background(t: &Tokens) -> WindowBackgroundAppearance {
    match t.effective_backdrop() {
        None | Some(Backdrop::None) => WindowBackgroundAppearance::Transparent,
        Some(Backdrop::Blur) => WindowBackgroundAppearance::Blurred,
        Some(Backdrop::Mica) if cfg!(windows) => WindowBackgroundAppearance::MicaBackdrop,
        Some(Backdrop::MicaAlt) if cfg!(windows) => WindowBackgroundAppearance::MicaAltBackdrop,
        Some(Backdrop::Mica | Backdrop::MicaAlt) => WindowBackgroundAppearance::Blurred,
    }
}

pub struct Popup {
    model: Model,
    input: Entity<InputState>,
    focus: Focus,
    focus_handle: FocusHandle,
    overlay: Overlay,
    pending_g: bool,
    list_scroll: UniformListScrollHandle,
    preview_scroll: ScrollHandle,

    preview: Option<Entry>,
    preview_task: Option<Task<()>>,
    /// `fetch` answers for the previewed clip, by entry id: its remote images as cached files.
    remote_images: Option<(i64, FetchResp)>,
    /// Bumped by every `fetch` answer: the preview's TextView id, so a re-fetch that changes
    /// which images loaded is re-parsed even when the item count is the same.
    fetch_seq: u64,
    /// The media `fetch` answer for a URL clip (`[remote] media`), by entry id.
    media_fetch: Option<(i64, FetchResp)>,
    media_fetching: Option<i64>,
    /// Space / `:play` before the clip's preview loaded: play when it lands.
    play_pending: Option<i64>,
    /// Space / `:play` on a clip while another clip's media fetch was running (one at a
    /// time): fetch and play this one when the slot frees, if it is still the clip shown.
    media_queued: Option<i64>,
    /// The previewed clip's player, when it has one open.
    player: MediaPlayer,
    /// The entry a `fetch` is running for, so the preview can say so.
    fetching: Option<i64>,
    /// Ctrl-I / `:fetch` pressed before this entry's preview loaded: fetch when it lands.
    fetch_pending: Option<i64>,
    query_task: Option<Task<()>>,
    query_seq: u64,

    actions: Vec<ActionRef>,
    actions_index: usize,
    actions_for: i64,
    pin_index: usize,
    pin_for: i64,
    duration_buf: String,
    bulk_confirm: Vec<i64>,
    /// Ctrl-Shift-D's pending confirm: the app and how many unpinned clips would go.
    app_confirm: Option<(String, usize)>,
    /// A delete result stays up until the next keypress; the requery it triggers must not
    /// wipe it.
    status_sticky: bool,

    config: ConfigResp,
    gui_config: GuiConfig,
    /// `colors.json` text as last read, `None` when the wallust source is off or unreadable.
    palette: Option<String>,
    /// gui.toml text as last read; the watcher reloads when it changes.
    gui_text: Option<String>,
    /// The config as saved, for Esc in the settings screen to revert to.
    saved_config: GuiConfig,
    settings_index: usize,
    /// The rows list; the selected row is kept scrolled into view.
    settings_scroll: ScrollHandle,
    settings_mode: SettingsMode,
    /// The text-field editor (a gpui-component Input: cursor, selection, paste, undo).
    settings_input: Entity<InputState>,
    /// The config as it was when a field edit started, for Esc to restore.
    edit_before: Option<GuiConfig>,
    /// The `:` command line is open.
    cmdline: bool,
    command_buf: String,
    /// This session's commands, for ↑/↓.
    history: Vec<String>,
    history_pos: Option<usize>,
    /// What was typed before ↑ started walking the history.
    history_draft: String,
    shell: Option<ShellView>,
    history_loaded: bool,
    /// The last request failed to reach the daemon (`client::is_unreachable`); the next one
    /// that gets through clears it. The list pane says so instead of showing rows.
    daemon_down: bool,
    /// The first list/registers answer has arrived. Until then an empty list is not "nothing
    /// copied", it is "not asked yet".
    answered: bool,
    /// The last list/registers query got an error reply from a live daemon. The list then
    /// shows no empty state: "Nothing copied yet" under an error status would be a guess.
    list_failed: bool,
    /// `empty::LOADING_DELAY_MS` have passed since opening: a first answer still missing now
    /// is slow enough to say "Loading…" without it flashing on every open.
    loading_shown: bool,
    /// When "Loading…" actually went up (the first answer was still missing at the delay).
    /// It then stays at least `empty::LOADING_MIN_MS`, so a reply landing just after the
    /// delay doesn't flash it for one frame.
    loading_shown_at: Option<Instant>,
    shell_scroll: ScrollHandle,
    pending_shell: Option<PendingShell>,
    editor: Option<EditView>,
    /// Text fetched for `:edit`, waiting for `render` (which has the window) to mount it.
    editor_pending: Option<(Option<Entry>, String)>,
    /// Panel-local message: a rejected value, an unknown command, unsaved-changes warnings.
    settings_msg: Option<SharedString>,
    /// What the window was last told; `render` re-applies when the tokens disagree.
    applied_background: WindowBackgroundAppearance,
    pub tokens: Tokens,
    status: Option<SharedString>,
    was_active: bool,
    /// app_class → its freedesktop icon file (`None` = looked up, nothing found). Filled off
    /// the UI thread by [`Popup::request_icons`].
    app_icons: HashMap<String, Option<PathBuf>>,
    /// Lookups in flight, so a requery doesn't start the same one twice.
    icons_pending: HashSet<String>,
    /// For the open fade.
    opened_at: Instant,
    /// Set once the popup is closing: it fades out for `anim_med`, then the process exits.
    closing: Option<Instant>,
    /// The LLM panel: prompt list, backend picker, result view.
    llm: llm::LlmState,
    opts: Options,
}

impl Popup {
    pub fn new(
        gui_config: GuiConfig,
        opts: Options,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(hint(&Model::new(), false).0));
        cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _window, cx| {
            if let InputEvent::Change = ev {
                this.schedule_query(Duration::from_millis(60), cx);
            }
        })
        .detach();

        let settings_input = cx.new(|cx| InputState::new(window, cx));
        // Values preview while typed: every time the text parses, the popup repaints with it.
        // Not the palette path, where a half-typed path would flip the theme to the fallback
        // palette on each keystroke.
        cx.subscribe_in(
            &settings_input,
            window,
            |this, input, ev: &InputEvent, _window, cx| {
                if let InputEvent::Change = ev
                    && this.settings_mode == SettingsMode::Edit
                {
                    let field = settings::FIELDS[this.settings_index];
                    let text = input.read(cx).value().to_string();
                    if field != settings::Field::PalettePath
                        && let Some(base) = this.edit_before.clone()
                    {
                        let mut cfg = base;
                        if field.set_text(&mut cfg, &text).is_ok() {
                            this.gui_config = cfg;
                            this.retheme(cx);
                        }
                    }
                }
            },
        )
        .detach();

        let palette = gui_config
            .wallust_source()
            .and_then(|p| std::fs::read_to_string(p).ok());
        let tokens = gui_config.tokens(palette.as_deref(), &ConfigResp::default().theme);

        let mut this = Self {
            model: Model::new(),
            input,
            focus: Focus::Filter,
            focus_handle: cx.focus_handle(),
            overlay: Overlay::None,
            pending_g: false,
            list_scroll: UniformListScrollHandle::new(),
            preview_scroll: ScrollHandle::new(),
            preview: None,
            preview_task: None,
            remote_images: None,
            fetch_seq: 0,
            media_fetch: None,
            media_fetching: None,
            play_pending: None,
            media_queued: None,
            player: MediaPlayer::new(),
            fetching: None,
            fetch_pending: None,
            query_task: None,
            query_seq: 0,
            actions: Vec::new(),
            actions_index: 0,
            actions_for: -1,
            pin_index: 0,
            pin_for: -1,
            duration_buf: String::new(),
            bulk_confirm: Vec::new(),
            app_confirm: None,
            status_sticky: false,
            config: ConfigResp::default(),
            saved_config: gui_config.clone(),
            gui_text: opts
                .config_path
                .as_deref()
                .and_then(|p| std::fs::read_to_string(p).ok()),
            settings_index: 0,
            settings_scroll: ScrollHandle::new(),
            settings_mode: SettingsMode::Normal,
            settings_input,
            edit_before: None,
            cmdline: false,
            command_buf: String::new(),
            history: Vec::new(),
            history_pos: None,
            history_draft: String::new(),
            shell: None,
            history_loaded: false,
            daemon_down: false,
            answered: false,
            list_failed: false,
            loading_shown: false,
            loading_shown_at: None,
            shell_scroll: ScrollHandle::new(),
            pending_shell: None,
            editor: None,
            editor_pending: None,
            settings_msg: None,
            applied_background: window_background(&tokens),
            gui_config,
            palette,
            tokens,
            status: None,
            was_active: false,
            app_icons: HashMap::new(),
            icons_pending: HashSet::new(),
            opened_at: Instant::now(),
            closing: None,
            llm: Default::default(),
            opts,
        };
        apply_component_theme(&this.tokens, cx);

        // Capabilities first (they gate tabs and keys), then the first page of history.
        this.request(Request::Config, cx, |this, cfg: ConfigResp, cx| {
            this.model.apply_features(&cfg);
            this.config = cfg;
            this.retheme(cx);
        });
        this.schedule_query(Duration::ZERO, cx);
        this.watch_daemon(cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(empty::LOADING_DELAY_MS))
                .await;
            let shown = this.update(cx, |this, cx| {
                this.loading_shown = true;
                if !this.answered && !this.daemon_down {
                    this.loading_shown_at = Some(Instant::now());
                }
                cx.notify();
                this.loading_shown_at.is_some()
            });
            // Redraw once the minimum is up, so a held "Loading…" gives way to the answer.
            if shown.unwrap_or(false) {
                cx.background_executor()
                    .timer(Duration::from_millis(empty::LOADING_MIN_MS))
                    .await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
        this.watch_files(cx);
        if this.opts.open_settings {
            this.open_settings();
        }

        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.was_active = true;
            } else if this.was_active && this.opts.close_on_blur {
                this.close(cx);
            }
        })
        .detach();

        if let Some(q) = this.opts.query.clone() {
            this.input.update(cx, |s, cx| s.set_value(q, window, cx));
        }
        this.input.update(cx, |s, cx| s.focus(window, cx));
        this
    }

    /// Close the popup: fade out over `anim_med` (the QML dialog's close animation), then
    /// exit. Everything that used to `cx.quit()` comes through here. Whatever the popup was
    /// closing *for* (a copy, an action) has already reached the daemon by now, so the fade
    /// only delays the exit, never the work. Keys are ignored while it runs.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.closing.is_some() {
            return;
        }
        let ms = self.tokens.anim_med;
        if ms == 0 {
            return cx.quit();
        }
        self.closing = Some(Instant::now());
        cx.notify();
        cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ms as u64))
                .await;
            cx.update(|cx| cx.quit());
        })
        .detach();
    }

    /// Opacity for this frame: 0 → 1 over `anim_med` after opening, 1 → 0 while closing.
    /// Asks for another frame while either fade is still running.
    fn fade(&self, window: &mut Window) -> f32 {
        let ms = self.tokens.anim_med as f32;
        if ms <= 0. {
            return 1.;
        }
        let since = self.closing.unwrap_or(self.opened_at);
        let p = (since.elapsed().as_secs_f32() * 1000. / ms).min(1.);
        if p < 1. {
            window.request_animation_frame();
        }
        // Ease out (quadratic): most of the change up front.
        let eased = 1. - (1. - p) * (1. - p);
        if self.closing.is_some() {
            1. - eased
        } else {
            eased
        }
    }

    /// Resolve the app icons of the rows on screen that haven't been looked up yet. The first
    /// lookup scans every `.desktop` file, so it runs on the background executor; rows show
    /// their glyph until it lands.
    fn request_icons(&mut self, cx: &mut Context<Self>) {
        let want: Vec<String> = self
            .model
            .entries
            .iter()
            .map(|e| e.app_class.clone())
            .filter(|a| {
                !a.is_empty() && !self.app_icons.contains_key(a) && !self.icons_pending.contains(a)
            })
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if want.is_empty() {
            return;
        }
        self.icons_pending.extend(want.iter().cloned());
        let task = cx.background_executor().spawn(async move {
            want.into_iter()
                .map(|a| {
                    let p = crate::appicon::lookup(&a);
                    (a, p)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let found = task.await;
            let _ = this.update(cx, |this, cx| {
                for (app, path) in found {
                    this.icons_pending.remove(&app);
                    this.app_icons.insert(app, path);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A click on list row `i` (see [`Model::click`]): a header folds or unfolds, a clip or
    /// register copies and closes by Enter's path, bulk mode toggles the mark.
    fn click_row(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.closing.is_some() || self.overlay != Overlay::None {
            return;
        }
        match self.model.click(i) {
            Click::Copy => self.copy_current(cx),
            Click::Folded => self.moved(cx),
            Click::Toggled | Click::Nothing => cx.notify(),
        }
    }

    /// A click on item `i` of the open picker: select it and accept, as Enter would.
    fn click_overlay_item(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.closing.is_some() {
            return;
        }
        match self.overlay {
            Overlay::Actions if i < self.actions.len() => self.actions_index = i,
            Overlay::PinPicker if i < PIN_MODES.len() => self.pin_index = i,
            Overlay::LlmPrompts | Overlay::LlmBackends => {
                self.llm_click(i, cx);
                return cx.notify();
            }
            _ => return,
        }
        self.accept_overlay(cx);
        cx.notify();
    }

    // ---- IPC ----------------------------------------------------------------------------

    /// One request on its own connection, off the main thread. Errors land in the status
    /// line — the most likely one is "daemon not running", and the user should see it.
    fn request<T: DeserializeOwned + Send + 'static>(
        &mut self,
        req: Request,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        self.request_or(req, None, cx, done, |_, _| {});
    }

    /// [`Self::request`], plus `failed` after the error has gone to the status line.
    /// `seq` is a list/registers query's [`Self::query_seq`]: once a newer query has gone
    /// out, this one's failure no longer says whether the daemon is down.
    fn request_or<T: DeserializeOwned + Send + 'static>(
        &mut self,
        req: Request,
        seq: Option<u64>,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        failed: impl FnOnce(&mut Self, &anyhow::Error) + 'static,
    ) {
        let task = cx
            .background_executor()
            .spawn(async move { call::<T>(&req) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(v) => {
                        this.daemon_down = false;
                        done(this, v, cx)
                    }
                    Err(e) => {
                        let unreachable = client::is_unreachable(&e);
                        this.daemon_down |= failure_marks_down(unreachable, seq, this.query_seq);
                        this.status = failure_status(
                            this.daemon_down,
                            unreachable,
                            seq.is_some(),
                            format!("{e:#}"),
                        )
                        .map(Into::into);
                        failed(this, &e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn schedule_query(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.query_seq += 1;
        let seq = self.query_seq;
        self.query_task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let _ = this.update(cx, |this, cx| this.run_query(seq, cx));
        }));
    }

    fn run_query(&mut self, seq: u64, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let req = self.model.query(&text);
        // A failed query is an answer too: "Loading…" must not outlive it. Only an error
        // reply from a live daemon is `list_failed`; an unreachable one is `daemon_down`.
        let failed = move |this: &mut Self, e: &anyhow::Error| {
            if seq == this.query_seq {
                this.answered = true;
                this.list_failed = !client::is_unreachable(e);
            }
        };
        if matches!(req, Request::Registers) {
            self.request_or(
                req,
                Some(seq),
                cx,
                move |this, r: RegistersResp, cx| {
                    if seq == this.query_seq {
                        this.answered = true;
                        this.list_failed = false;
                        this.model.set_registers(r.registers);
                        this.after_rows_changed(cx);
                    }
                },
                failed,
            );
            return;
        }
        self.request_or(
            req,
            Some(seq),
            cx,
            move |this, r: ListResp, cx| {
                // A slow answer to a query the user has since typed past is dropped.
                if seq == this.query_seq {
                    if !this.status_sticky {
                        this.status = None;
                    }
                    this.history_loaded = true;
                    this.answered = true;
                    this.list_failed = false;
                    this.model.set_entries(r.entries);
                    this.after_rows_changed(cx);
                }
            },
            failed,
        );
    }

    fn requery(&mut self, cx: &mut Context<Self>) {
        self.schedule_query(Duration::ZERO, cx);
    }

    /// The `subscribe` feed: requery whenever the daemon says the db changed. Reconnects
    /// once a second while the daemon is down.
    ///
    /// The feed is also how the list learns the daemon went away and came back: the feed
    /// ending triggers a requery, whose failure puts up "daemon not running"; every
    /// reconnect requeries, which takes it down again. Every one, not only while
    /// `daemon_down` is up: in a fast restart the requery fired by the feed ending can land
    /// in the gap and fail *after* the reconnect, which a guarded requery would never undo.
    /// The first connect's requery duplicates the opening query, which costs one `list`.
    fn watch_daemon(&mut self, cx: &mut Context<Self>) {
        type Feed = Box<dyn Iterator<Item = clipborg_ipc::Event> + Send>;
        cx.spawn(async move |this, cx| {
            let mut feed: Option<Feed> = None;
            loop {
                let bg = cx.background_executor().clone();
                let Some(mut f) = feed.take() else {
                    feed = bg
                        .spawn(async move {
                            match Client::connect().and_then(Client::subscribe) {
                                Ok(i) => Some(Box::new(i) as Feed),
                                Err(_) => {
                                    std::thread::sleep(Duration::from_secs(1));
                                    None
                                }
                            }
                        })
                        .await;
                    if feed.is_some() && this.update(cx, |this, cx| this.requery(cx)).is_err() {
                        return;
                    }
                    continue;
                };
                feed = bg
                    .spawn(async move {
                        let ev = f.next();
                        ev.map(|_| f)
                    })
                    .await;
                // An event: the db changed. No event: the feed ended, so the daemon is
                // likely gone, and the requery is what finds out and says so.
                if this.update(cx, |this, cx| this.requery(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Poll gui.toml and `colors.json`, and repaint when either changes. Polling rather than
    /// inotify: both files are tiny, wallust replaces its file by rename (which a naive watch
    /// on the inode misses), editors do the same on save, and this works unchanged on macOS.
    /// The palette path is re-read from the config each tick, so turning wallust on, or
    /// pointing it elsewhere, takes effect live too.
    fn watch_files(&mut self, cx: &mut Context<Self>) {
        let config_path = self.opts.config_path.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                let Ok(palette_path) = this.update(cx, |this, _| this.gui_config.wallust_source())
                else {
                    return;
                };
                let cp = config_path.clone();
                let (gui_text, palette) = cx
                    .background_executor()
                    .spawn(async move {
                        let read =
                            |p: Option<PathBuf>| p.and_then(|p| std::fs::read_to_string(p).ok());
                        (read(cp), read(palette_path))
                    })
                    .await;
                let alive = this.update(cx, |this, cx| {
                    let mut changed = false;
                    if gui_text != this.gui_text {
                        this.gui_text = gui_text;
                        changed |= this.reload_config();
                    }
                    if palette != this.palette {
                        this.palette = palette;
                        changed = true;
                    }
                    if changed {
                        this.retheme(cx);
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Re-parse gui.toml after it changed on disk. A broken file keeps the last good config
    /// and says why, rather than snapping the popup back to defaults mid-edit.
    fn reload_config(&mut self) -> bool {
        let parsed = match &self.gui_text {
            Some(text) => toml::from_str::<GuiConfig>(text).map_err(|e| e.to_string()),
            None => Ok(GuiConfig::default()),
        };
        match parsed {
            Ok(cfg) => {
                self.status = None;
                self.saved_config = cfg.clone();
                // Don't yank values out from under an open settings screen.
                if self.overlay != Overlay::Settings {
                    self.gui_config = cfg;
                }
                true
            }
            Err(e) => {
                self.status = Some(format!("gui.toml: {e}").into());
                false
            }
        }
    }

    fn open_settings(&mut self) {
        self.saved_config = self.gui_config.clone();
        self.settings_index = 0;
        self.settings_scroll.set_offset(point(px(0.), px(0.)));
        self.settings_mode = SettingsMode::Normal;
        self.settings_msg = None;
        self.overlay = Overlay::Settings;
    }

    fn settings_dirty(&self) -> bool {
        self.gui_config != self.saved_config
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = Overlay::None;
        self.settings_mode = SettingsMode::Normal;
        self.settings_msg = None;
        // Back to wherever the user was before the panel took the keys.
        self.set_focus(self.focus, window, cx);
    }

    fn start_field_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = settings::FIELDS[self.settings_index];
        let text = field.edit_text(&self.gui_config, &self.tokens);
        self.edit_before = Some(self.gui_config.clone());
        self.settings_mode = SettingsMode::Edit;
        self.settings_msg = None;
        self.settings_input.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            s.focus(window, cx);
        });
    }

    fn finish_field_edit(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let field = settings::FIELDS[self.settings_index];
        let base = self
            .edit_before
            .take()
            .unwrap_or_else(|| self.gui_config.clone());
        if commit {
            let text = self.settings_input.read(cx).value().to_string();
            let mut cfg = base.clone();
            if let Err(e) = field.set_text(&mut cfg, &text) {
                // Stay in the editor so the value can be fixed.
                self.edit_before = Some(base);
                self.settings_msg = Some(e.into());
                return;
            }
            self.gui_config = cfg;
        } else {
            self.gui_config = base;
        }
        self.settings_mode = SettingsMode::Normal;
        self.retheme(cx);
        window.focus(&self.focus_handle, cx);
    }

    /// A message for whichever place the command was typed: the settings panel's bottom line,
    /// or the popup's status line.
    fn say(&mut self, msg: impl Into<SharedString>) {
        if self.overlay == Overlay::Settings {
            self.settings_msg = Some(msg.into());
        } else {
            self.status = Some(msg.into());
        }
    }

    fn history_step(&mut self, dir: i32) {
        if self.history.is_empty() {
            return;
        }
        let last = self.history.len() - 1;
        let next = match (self.history_pos, dir < 0) {
            (None, true) => {
                self.history_draft = self.command_buf.clone();
                Some(last)
            }
            (None, false) => None,
            (Some(p), true) => Some(p.saturating_sub(1)),
            (Some(p), false) if p >= last => None,
            (Some(p), false) => Some(p + 1),
        };
        self.history_pos = next;
        self.command_buf = match next {
            Some(p) => self.history[p].clone(),
            None => self.history_draft.clone(),
        };
    }

    /// Run the `:` line. The same commands work in the main popup and in the settings panel;
    /// only `:q` & co. mean different things — close the panel there, the popup here.
    fn run_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::command::{self, Command, Pin, SetAction};
        let line = std::mem::take(&mut self.command_buf);
        self.cmdline = false;
        self.history_pos = None;
        if !line.trim().is_empty() && self.history.last() != Some(&line) {
            self.history.push(line.clone());
        }
        let in_settings = self.overlay == Overlay::Settings;
        let leave = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            if in_settings {
                this.close_settings(window, cx);
            } else {
                this.close(cx);
            }
        };
        self.status = None;
        let cmd = match command::parse(&line) {
            Ok(c) => c,
            Err(e) if e.is_empty() => return,
            Err(e) => return self.say(e),
        };
        match cmd {
            Command::Write => {
                self.save_settings();
            }
            Command::WriteQuit => {
                if self.save_settings() {
                    leave(self, window, cx);
                }
            }
            Command::Quit if self.settings_dirty() => {
                self.say("E37: No write since last change (add ! to override)");
            }
            Command::Quit => leave(self, window, cx),
            Command::ForceQuit => {
                self.gui_config = self.saved_config.clone();
                self.retheme(cx);
                leave(self, window, cx);
            }
            Command::Set(op) => {
                let f = op.field;
                let name = command::option_name(f);
                let result = match op.action {
                    SetAction::Show => {
                        let v = f.display(&self.gui_config, &self.tokens, &self.config.theme);
                        return self.say(format!("{name}={v}"));
                    }
                    SetAction::Reset => {
                        f.reset(&mut self.gui_config);
                        Ok(())
                    }
                    SetAction::Assign(v) => f.set_text(&mut self.gui_config, &v),
                    SetAction::Add(n) => {
                        let cur: f32 = f
                            .edit_text(&self.gui_config, &self.tokens)
                            .parse()
                            .unwrap_or(0.0);
                        let v = ((cur + n) * 100.0).round() / 100.0;
                        f.set_text(&mut self.gui_config, &v.to_string())
                    }
                    SetAction::Switch(to) => {
                        let on = to.unwrap_or_else(|| !self.switch_is_on(f));
                        f.set_text(&mut self.gui_config, if on { "on" } else { "off" })
                    }
                };
                match result {
                    Ok(()) => {
                        self.retheme(cx);
                        let v = f.display(&self.gui_config, &self.tokens, &self.config.theme);
                        let hint = if self.settings_dirty() {
                            "  [+] :w to save"
                        } else {
                            ""
                        };
                        self.say(format!("{name}={v}{hint}"));
                    }
                    Err(e) => self.say(format!("E474: {e}")),
                }
            }
            Command::Settings => self.open_settings(),
            Command::Tab(name) => {
                let i = match name.parse::<usize>() {
                    Ok(n) if n >= 1 => Some(n - 1),
                    _ => self.model.tabs.iter().position(|t| t.label == name),
                };
                match i {
                    Some(i) if i < self.model.tabs.len() => {
                        let changed = self.model.switch_tab(i);
                        self.tab_changed(changed, cx);
                    }
                    _ => {
                        let names: Vec<&str> = self.model.tabs.iter().map(|t| t.label).collect();
                        self.say(format!("E474: no tab {name} ({})", names.join(", ")));
                    }
                }
            }
            Command::Tree => {
                self.model.toggle_tree();
                self.refresh_hint(window, cx);
                self.requery(cx);
            }
            Command::Pin(pin) => {
                let Some(id) = self.model.current_clip().map(|e| e.id) else {
                    return self.say("E35: no clip selected");
                };
                if !self.config.feature("pinning") {
                    return self.say("pinning is disabled in clipborg's config");
                }
                let mut req = EntryReq::id(id);
                match pin {
                    Pin::Mode(m) => req.pin_mode = Some(m.into()),
                    Pin::UntilSecs(secs) => {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        req.pin_mode = Some("until".into());
                        req.expires_at = Some(now + secs);
                    }
                }
                self.request(Request::Pin(req), cx, |this, _: OkResp, cx| {
                    this.requery(cx)
                });
            }
            Command::Delete => {
                if let Some(id) = self.model.current_clip().map(|e| e.id) {
                    self.delete(
                        DeleteReq {
                            ids: vec![id],
                            ..Default::default()
                        },
                        None,
                        cx,
                    );
                } else {
                    self.say("E35: no clip selected");
                }
            }
            Command::Help => self.say(command::help()),
            Command::Fetch => self.fetch_remote(true, cx),
            Command::Play => self.play_media(cx),
            Command::Meta(mut edit) => {
                let Some(id) = self.model.current_clip().map(|e| e.id) else {
                    return self.say("E35: no clip selected");
                };
                edit.id = Some(id);
                self.request(Request::MetaEdit(edit), cx, |this, _: OkResp, cx| {
                    this.requery(cx)
                });
            }
            Command::Shell(cmd) => self.shell_command(cmd, cx),
            Command::Yank => self.yank_output(cx),
            Command::SaveOutput => self.save_output(cx),
            Command::Term(cmd) => self.launch(cmd, Launch::Term, cx),
            Command::Edit(editor) => {
                let editor = editor
                    .or_else(|| nonblank(&self.gui_config.commands.editor))
                    .or_else(|| {
                        std::env::var("EDITOR")
                            .ok()
                            .filter(|v| !v.trim().is_empty())
                    });
                match editor {
                    Some(ed) if ed != "builtin" => {
                        self.launch(ed, Launch::Editor { terminal: true }, cx)
                    }
                    _ => {
                        self.close_shell();
                        self.open_editor(cx);
                    }
                }
            }
            Command::Llm { prompt, backend } => self.llm_command(prompt, backend, cx),
            Command::GEdit(editor) => {
                match editor.or_else(|| nonblank(&self.gui_config.commands.gui_editor)) {
                    Some(ed) => self.launch(ed, Launch::Editor { terminal: false }, cx),
                    None => self.say(
                        "E: no graphical editor — set [commands] gui_editor in gui.toml (e.g. \"idea\"), or :gedit EDITOR",
                    ),
                }
            }
        }
        // While an output block is showing, the command line under it stays open (it is what
        // Esc closes, discarding the output) — unless a confirm prompt has the keys.
        if self.shell.is_some() && self.overlay != Overlay::ShellConfirm {
            self.cmdline = true;
        }
    }

    /// `:!cmd`: check the clip first (pinned, or credential-shaped → y/N), then run.
    /// The terminal emulator argv prefix: gui.toml, then the daemon's `terminal`, then
    /// `$TERMINAL`, then ghostty — the daemon's own chain, so actions and `:term` agree.
    fn terminal_argv(&self) -> Vec<String> {
        let t = self
            .gui_config
            .commands
            .terminal
            .clone()
            .or_else(|| self.config.terminal.clone())
            .or_else(|| std::env::var("TERMINAL").ok().filter(|t| !t.is_empty()))
            .unwrap_or_else(|| "ghostty".into());
        let mut argv: Vec<String> = t.split_whitespace().map(String::from).collect();
        argv.push("-e".into());
        argv
    }

    fn shell_command(&mut self, cmd: String, cx: &mut Context<Self>) {
        // The command line stays open under the output, vim style.
        self.cmdline = true;
        // A program that needs a terminal would hang on our pipes until the timeout.
        if let Some(prog) = shell::interactive_program(&cmd) {
            return self.say(format!(
                "E: {prog} needs a terminal — :term {cmd}{}",
                if shell::is_terminal_editor(prog) {
                    format!("  or :edit {prog}")
                } else {
                    String::new()
                }
            ));
        }
        self.launch(cmd, Launch::Pipe, cx);
    }

    /// Check the selected clip (pinned, credential-shaped → y-only confirm), then launch.
    fn launch(&mut self, cmd: String, launch: Launch, cx: &mut Context<Self>) {
        let (target, pinned) = match self.model.current().map(|r| &r.kind) {
            Some(RowKind::Clip(e)) => (ShellTarget::Clip(e.id), e.pin_mode != "none"),
            Some(RowKind::Register(r)) => (ShellTarget::Register(r.content.clone()), false),
            _ => return self.say("E35: no clip selected"),
        };
        let ShellTarget::Clip(id) = target else {
            return self.start_launch_cx(
                PendingShell {
                    cmd,
                    target,
                    reason: String::new(),
                    launch,
                },
                cx,
            );
        };
        let check = cx
            .background_executor()
            .spawn(async move { call::<InspectResp>(&Request::Inspect(EntryReq::id(id))) });
        cx.spawn(async move |this, cx| {
            let res = check.await;
            let _ = this.update(cx, |this, cx| {
                let reason = match (&res, pinned) {
                    (Ok(InspectResp { secret: Some(rule) }), _) => {
                        Some(format!("looks like a credential ({rule})"))
                    }
                    (_, true) => Some("is pinned".to_string()),
                    // A daemon too old to answer, or not answering: assume the worst.
                    (Err(_), _) => Some("couldn't be checked for secrets".to_string()),
                    _ => None,
                };
                match reason {
                    Some(reason) => {
                        // The confirm owns the keyboard; the command line comes back after.
                        this.cmdline = false;
                        this.pending_shell = Some(PendingShell {
                            cmd,
                            target,
                            reason,
                            launch,
                        });
                        this.overlay = Overlay::ShellConfirm;
                    }
                    None => this.start_launch_cx(
                        PendingShell {
                            cmd,
                            target,
                            reason: String::new(),
                            launch,
                        },
                        cx,
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_launch_cx(&mut self, p: PendingShell, cx: &mut Context<Self>) {
        match p.launch {
            Launch::Pipe => self.start_shell(p.cmd, p.target, cx),
            Launch::Term => self.start_external(p.cmd, p.target, None, cx),
            Launch::Editor { terminal } => self.start_external(p.cmd, p.target, Some(terminal), cx),
        }
    }

    /// The clip's full entry and text, off the main thread.
    fn fetch_target(target: ShellTarget) -> Result<(Option<Entry>, Option<String>), String> {
        match target {
            ShellTarget::Clip(id) => call::<GetResp>(&Request::Get(EntryReq::id(id)))
                .map(|r| {
                    let c = r.entry.content.clone();
                    (Some(r.entry), c)
                })
                .map_err(|e| format!("{e:#}")),
            ShellTarget::Register(text) => Ok((None, Some(text))),
        }
    }

    /// `:term cmd` (`editor` = None) or `:edit` / `:gedit` (`editor` = `Some(terminal)`, see
    /// [`Launch::Editor`]; `cmd` is the editor): launch detached and close the popup, which
    /// would lose focus to it anyway. The temp file is handed over — the terminal script or
    /// the `--store-edit` helper removes it.
    fn start_external(
        &mut self,
        cmd: String,
        target: ShellTarget,
        editor: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let edit = editor.is_some();
        let terminal = self.terminal_argv();
        let exe = std::env::current_exe().map(|p| p.display().to_string());
        let task = cx.background_executor().spawn(async move {
            let (entry, content) = Self::fetch_target(target)?;
            if edit && entry.as_ref().is_some_and(|e| e.kind == "image") {
                return Err("E: an image clip can't be edited as text".to_string());
            }
            let ext = match (&entry, &content) {
                (Some(e), Some(c)) => shell::extension(e, c),
                _ => "txt",
            };
            let image = entry
                .as_ref()
                .filter(|e| e.kind == "image")
                .and_then(|e| e.image_path.clone())
                .map(PathBuf::from);
            let needs_file = edit || shell::wants_file(&cmd);
            let tmp: Option<PathBuf> = match (needs_file, &image, &content) {
                (false, _, _) => None,
                (true, Some(_), _) => None,
                (true, None, Some(c)) => Some(
                    shell::TempClip::write(c, ext)
                        .map_err(|e| format!("writing the clip to a temp file: {e}"))?
                        .keep(),
                ),
                (true, None, None) => return Err("this clip has no text or file for %".into()),
            };
            let file = tmp.clone().or(image);
            let env = entry
                .as_ref()
                .map(|e| shell::env_for(e, file.as_deref()))
                .unwrap_or_default();
            let argv: Vec<String> = if edit {
                let file = file.expect("edit always has a file");
                let exe = exe.map_err(|e| format!("locating clipborg-gui: {e}"))?;
                let mut store = vec![
                    exe,
                    "--store-edit".into(),
                    file.display().to_string(),
                    "--hash".into(),
                    shell::content_hash(content.as_deref().unwrap_or("")).to_string(),
                ];
                if let Some(ft) = entry.as_ref().and_then(|e| e.filetype.clone()) {
                    store.extend(["--filetype".into(), ft]);
                }
                let script = format!(
                    "{}{}",
                    shell::exports(&env),
                    shell::edit_script(&cmd, &file, &store)
                );
                // `:edit` is for terminal editors: any program not known to be graphical
                // gets a terminal (`emacsclient -t`, `vis`, … aren't in the guard's list).
                let in_terminal = shell::needs_terminal(&cmd)
                    || (editor == Some(true) && !shell::is_gui_editor(&cmd));
                if in_terminal {
                    terminal
                        .into_iter()
                        .chain(["sh".into(), "-c".into(), script])
                        .collect()
                } else {
                    vec!["sh".into(), "-c".into(), script]
                }
            } else {
                let quoted = file
                    .as_ref()
                    .map(|f| shell::quote(&f.display().to_string()));
                let line = shell::expand(&cmd, quoted.as_deref().unwrap_or(""));
                let script = shell::term_script(&env, &line, tmp.as_deref());
                terminal
                    .into_iter()
                    .chain(["sh".into(), "-c".into(), script])
                    .collect()
            };
            shell::spawn_detached(&argv).map_err(|e| {
                // Nothing will clean the handed-over file up now.
                if let Some(t) = &tmp {
                    let _ = std::fs::remove_file(t);
                }
                format!("launching {}: {e}", argv[0])
            })
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(()) => this.close(cx),
                Err(e) => {
                    this.say(e);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// `:edit` — the clip in the popup's own code editor.
    fn open_editor(&mut self, cx: &mut Context<Self>) {
        let target = match self.model.current().map(|r| &r.kind) {
            Some(RowKind::Clip(e)) if e.kind == "image" => {
                return self.say("E: an image clip can't be edited as text");
            }
            Some(RowKind::Clip(e)) => ShellTarget::Clip(e.id),
            Some(RowKind::Register(r)) => ShellTarget::Register(r.content.clone()),
            _ => return self.say("E35: no clip selected"),
        };
        let task = cx
            .background_executor()
            .spawn(async move { Self::fetch_target(target) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok((entry, content)) => {
                        this.editor_pending = Some((entry, content.unwrap_or_default()))
                    }
                    Err(e) => this.say(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Builds the editor once the text has arrived; needs the window, so `render` calls it.
    fn mount_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((entry, text)) = self.editor_pending.take() else {
            return;
        };
        let lang = match entry.as_ref().map(|e| preview::classify(e, &text)) {
            Some(preview::Kind::Code(l)) if !l.is_empty() => l,
            Some(preview::Kind::Markdown) => "markdown".into(),
            _ => "text".into(),
        };
        let base = shell::content_hash(&text);
        let state = cx.new(|cx| {
            gpui_component::input::EditorState::new(window, cx)
                .language(lang.clone())
                .soft_wrap(true)
        });
        state.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            s.focus(window, cx);
        });
        let title = match &entry {
            Some(e) => format!("clip {}  ·  {}", e.id, lang),
            None => format!("register  ·  {lang}"),
        };
        self.editor = Some(EditView {
            state,
            filetype: entry.and_then(|e| e.filetype),
            base,
            title,
            confirm_discard: false,
        });
        self.cmdline = false;
        self.overlay = Overlay::Editor;
    }

    fn editor_text(&self, cx: &App) -> Option<String> {
        self.editor
            .as_ref()
            .map(|v| v.state.read(cx).value().to_string())
    }

    fn editor_dirty(&self, cx: &App) -> bool {
        match (&self.editor, self.editor_text(cx)) {
            (Some(v), Some(t)) => shell::content_hash(&t) != v.base,
            _ => false,
        }
    }

    fn close_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        self.overlay = Overlay::None;
        self.set_focus(self.focus, window, cx);
    }

    /// Ctrl-S in the editor: store the text as a new clip (the original is left as it was —
    /// history is append-only), through the daemon's `insert` and its credential filter.
    fn save_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editor_dirty(cx) {
            self.say("unchanged, nothing saved");
            return self.close_editor(window, cx);
        }
        let text = self.editor_text(cx).unwrap_or_default();
        let filetype = self.editor.as_ref().and_then(|v| v.filetype.clone());
        let req = Request::Insert(InsertReq {
            text,
            source: Some("gui-edit".into()),
            filetype,
        });
        self.close_editor(window, cx);
        self.request(req, cx, |this, r: InsertResp, cx| {
            match (r.entry_id, r.skipped) {
                (Some(id), _) => this.say(format!("saved as clip {id}")),
                (_, Some(why)) => this.say(format!("not saved: {why}")),
                _ => this.say("not saved"),
            }
            this.requery(cx);
        });
    }

    fn start_shell(&mut self, cmd: String, target: ShellTarget, cx: &mut Context<Self>) {
        if let Some(old) = &self.shell {
            old.cancel.store(true, Ordering::Relaxed);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.shell = Some(ShellView {
            note: shell::stuck_percent(&cmd)
                .map(|t| format!("{t} passed through as-is — % alone is the clip")),
            cmd: cmd.clone(),
            outcome: None,
            cancel: cancel.clone(),
        });
        self.cmdline = true;
        self.shell_scroll.set_offset(point(px(0.), px(0.)));
        let run_cancel = cancel.clone();
        let task = cx.background_executor().spawn(async move {
            let failed = |msg: String| shell::Outcome {
                stdout: String::new(),
                stderr: String::new(),
                status: shell::Status::Failed(msg),
                truncated: false,
            };
            // The full entry: list rows carry no content.
            let (entry, content) = match target {
                ShellTarget::Clip(id) => match call::<GetResp>(&Request::Get(EntryReq::id(id))) {
                    Ok(r) => {
                        let c = r.entry.content.clone();
                        (Some(r.entry), c)
                    }
                    Err(e) => return failed(format!("{e:#}")),
                },
                ShellTarget::Register(text) => (None, Some(text)),
            };
            // Held until the command exits; dropping it deletes the temp file.
            let mut _tmp = None;
            let file: Option<PathBuf> = if shell::wants_file(&cmd) {
                match (&entry, &content) {
                    (Some(e), _) if e.kind == "image" && e.image_path.is_some() => {
                        e.image_path.as_ref().map(PathBuf::from)
                    }
                    (_, Some(c)) => {
                        let ext = entry
                            .as_ref()
                            .map(|e| shell::extension(e, c))
                            .unwrap_or("txt");
                        match shell::TempClip::write(c, ext) {
                            Ok(t) => {
                                let p = t.path().to_path_buf();
                                _tmp = Some(t);
                                Some(p)
                            }
                            Err(e) => {
                                return failed(format!("writing the clip to a temp file: {e}"));
                            }
                        }
                    }
                    _ => return failed("this clip has no text or file for %".into()),
                }
            } else {
                None
            };
            let quoted = file
                .as_ref()
                .map(|f| shell::quote(&f.display().to_string()));
            let line = shell::expand(&cmd, quoted.as_deref().unwrap_or(""));
            let env = entry
                .as_ref()
                .map(|e| shell::env_for(e, file.as_deref()))
                .unwrap_or_default();
            shell::run(&line, &env, content, run_cancel, shell::TIMEOUT)
        });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let _ = this.update(cx, |this, cx| {
                // Only if this run's block is still the one showing; a closed block (Esc)
                // means the output is discarded unread.
                if let Some(view) = this.shell.as_mut()
                    && Arc::ptr_eq(&view.cancel, &cancel)
                {
                    view.outcome = Some(outcome);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn shell_output(&self) -> Option<&shell::Outcome> {
        self.shell.as_ref().and_then(|v| v.outcome.as_ref())
    }

    fn close_shell(&mut self) {
        if let Some(v) = self.shell.take() {
            v.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// `:yank` / Ctrl-Y. Puts the output on the clipboard — where the daemon captures it like
    /// any other copy, through the same credential filter.
    fn yank_output(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self
            .shell_output()
            .map(|o| o.stdout.clone())
            .filter(|t| !t.is_empty())
        else {
            return self.say("E353: Nothing to yank");
        };
        let lines = text.lines().count();
        self.request(Request::CopyText { text }, cx, move |this, _: OkResp, _| {
            this.say(format!(
                "{lines} line{} yanked",
                if lines == 1 { "" } else { "s" }
            ));
        });
    }

    /// `:save` / Ctrl-S. Stores the output as a clip; the daemon refuses a credential, by name.
    fn save_output(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self
            .shell_output()
            .map(|o| o.stdout.clone())
            .filter(|t| !t.trim().is_empty())
        else {
            return self.say("E353: Nothing to save");
        };
        let req = Request::Insert(InsertReq {
            text,
            source: Some("gui-command".into()),
            filetype: None,
        });
        self.request(req, cx, |this, r: InsertResp, cx| {
            match (r.entry_id, r.skipped) {
                (Some(id), _) => this.say(format!("saved as clip {id}")),
                (_, Some(why)) => this.say(format!("not saved: {why}")),
                _ => this.say("not saved"),
            }
            this.requery(cx);
        });
    }

    /// The effective state of a switch, for `:set opt!` to toggle.
    fn switch_is_on(&self, f: settings::Field) -> bool {
        let w = &self.gui_config.wallust;
        match f {
            settings::Field::Wallust => self.gui_config.wallust_source().is_some(),
            settings::Field::WarmBase => w.warm_base.unwrap_or(self.config.theme.warm_base),
            settings::Field::PinAccent => w.pin_accent.unwrap_or(self.config.theme.pin_accent),
            _ => false,
        }
    }

    /// Write gui.toml. Returns whether it worked; the panel stays open either way.
    fn save_settings(&mut self) -> bool {
        let Some(path) = self.opts.config_path.clone() else {
            self.say("no gui.toml path to save to");
            return false;
        };
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        match settings::write(&self.gui_config, &existing).and_then(|text| {
            settings::save(&path, &text)?;
            Ok(text)
        }) {
            Ok(text) => {
                self.gui_text = Some(text);
                self.saved_config = self.gui_config.clone();
                self.say(format!("\"{}\" written", path.display()));
                true
            }
            Err(e) => {
                self.say(format!("{e:#}"));
                false
            }
        }
    }

    fn retheme(&mut self, cx: &mut Context<Self>) {
        self.tokens = self
            .gui_config
            .tokens(self.palette.as_deref(), &self.config.theme);
        apply_component_theme(&self.tokens, cx);
        cx.refresh_windows();
    }

    // ---- selection + preview --------------------------------------------------------------

    fn after_rows_changed(&mut self, cx: &mut Context<Self>) {
        self.request_icons(cx);
        if let Some(i) = self.model.cursor {
            self.list_scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        }
        self.load_preview(cx);
        cx.notify();
    }

    /// Debounced `get` for the selected clip. Register rows already carry their content.
    fn load_preview(&mut self, cx: &mut Context<Self>) {
        // a player belongs to the clip it was opened for, and a pending Space to the clip it
        // was pressed on: moving away forgets it, so coming back later never plays by itself
        self.sync_player(cx);
        if self.play_pending.is_some()
            && self.play_pending != self.model.current_clip().map(|c| c.id)
        {
            self.play_pending = None;
        }
        if self.media_queued.is_some()
            && self.media_queued != self.model.current_clip().map(|c| c.id)
        {
            self.media_queued = None;
        }
        let Some(row) = self.model.current().cloned() else {
            self.preview = None;
            self.preview_task = None;
            return;
        };
        let RowKind::Clip(e) = &row.kind else {
            self.preview_task = None;
            return;
        };
        if self
            .preview
            .as_ref()
            // metadata edits leave `modified_at` alone (it dates the content)
            .is_some_and(|p| {
                p.id == e.id
                    && p.modified_at == e.modified_at
                    && p.meta == e.meta
                    && p.tags == e.tags
                    && p.category == e.category
            })
        {
            return;
        }
        let id = e.id;
        self.preview_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(80))
                .await;
            let res = cx
                .background_executor()
                .spawn(async move { call::<GetResp>(&Request::Get(EntryReq::id(id))) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // late response after the selection moved on — drop it
                if this.model.current_clip().map(|e| e.id) == Some(id) {
                    if let Ok(r) = res {
                        this.preview = Some(r.entry);
                        this.sync_player(cx);
                        if this.play_pending.take() == Some(id) {
                            this.play_media(cx);
                        }
                        this.preview_scroll.set_offset(point(px(0.), px(0.)));
                        // `on`: load the clip's remote images as soon as it is previewed
                        // (`ask` waits for Ctrl-I / `:fetch`).
                        let on = this.preview.as_ref().is_some_and(|p| {
                            this.config.remote_mode(clipborg_ipc::remote::mode_key(p))
                                == RemoteMode::On
                        });
                        if this.fetch_pending == Some(id) {
                            this.fetch_remote(true, cx);
                        } else if on {
                            this.fetch_remote(false, cx);
                        }
                    }
                    cx.notify();
                }
            });
        }));
    }

    /// The previewed clip's remote images, downloaded **by the daemon** (`fetch`) under
    /// `[remote]`, which answers with cached local files — this process never opens a network
    /// connection. `manual` = Ctrl-I / `:fetch`, which says why when there is nothing to do;
    /// the automatic call (`on`) stays quiet.
    fn fetch_remote(&mut self, manual: bool, cx: &mut Context<Self>) {
        let current = self.model.current_clip().map(|c| c.id);
        let Some(e) = self.preview.as_ref().filter(|p| current == Some(p.id)) else {
            match current {
                // its preview is still loading: fetch once it lands
                Some(id) if manual => self.fetch_pending = Some(id),
                None if manual => self.say("E35: no clip selected"),
                _ => {}
            }
            return;
        };
        self.fetch_pending = None;
        let id = e.id;
        // A URL clip gets a page card; anything else, its Markdown images.
        let page = clipborg_ipc::remote::page_url(e).is_some();
        let key = clipborg_ipc::remote::mode_key(e);
        if self.config.remote_mode(key) == RemoteMode::Off {
            if manual {
                let what = if page {
                    "page previews"
                } else {
                    "remote images"
                };
                self.say(format!(
                    "{what} are off — set [remote] {key} = \"ask\" (or \"on\") in clipborg's config.toml"
                ));
            }
            return;
        }
        let count = e
            .content
            .as_deref()
            .map_or(0, |t| clipborg_ipc::remote::image_urls(t).len());
        if !page && count == 0 {
            if manual {
                self.say("no remote images in this clip");
            }
            return;
        }
        if self.fetching == Some(id) || (!manual && self.remote_images_for(id).is_some()) {
            return;
        }
        self.fetching = Some(id);
        let pane = self.preview_scroll.bounds().size;
        let req = Request::Fetch(FetchReq {
            id: Some(id),
            kind: if page {
                FetchKind::PageThumb
            } else {
                FetchKind::Image
            },
            urls: Vec::new(),
            // the thumbnail takes the pane's shape
            viewport: page.then(|| clipborg_ipc::Viewport {
                width: f32::from(pane.width).max(1.) as u32,
                height: f32::from(pane.height).max(1.) as u32,
            }),
        });
        // Its own connection, off the main thread (as every request here): a slow host holds
        // up only this.
        let task = cx.background_executor().spawn(async move { fetch(&req) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.fetching == Some(id) {
                    this.fetching = None;
                }
                match res {
                    Ok(resp) => {
                        let loaded = resp.items.iter().filter(|i| i.path.is_some()).count();
                        let refused: Vec<&str> = resp
                            .items
                            .iter()
                            .filter_map(|i| i.refused.as_deref())
                            .collect();
                        if page {
                            if manual || !refused.is_empty() {
                                this.say(preview::page_summary(&resp));
                            }
                        } else if manual || !refused.is_empty() {
                            this.say(preview::fetch_summary(loaded, &refused));
                        }
                        this.remote_images = Some((id, resp));
                        this.fetch_seq += 1;
                    }
                    Err(e) => this.say(format!("fetch: {e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // ---- media --------------------------------------------------------------------------

    /// The previewed clip, if it is something the player can play: a local media file, or a
    /// URL clip with `[remote] media = "ask"`.
    fn media_entry(&self) -> Option<&Entry> {
        let current = self.model.current_clip().map(|c| c.id);
        self.preview.as_ref().filter(|p| {
            current == Some(p.id)
                && (preview::local_media(p).is_some()
                    || (clipborg_ipc::remote::page_url(p).is_some()
                        && self.config.remote_mode("media") == RemoteMode::Ask))
        })
    }

    fn player_open_for(&self, id: i64) -> bool {
        self.player.is_open_for(id)
    }

    fn media_fetch_for(&self, id: i64) -> Option<&FetchResp> {
        self.media_fetch
            .as_ref()
            .filter(|(for_id, _)| *for_id == id)
            .map(|(_, r)| r)
    }

    /// What the player opens for `e` — a local file, the daemon's download, or a stream — and
    /// whether it is a stream (never opened before it is asked for: opening prerolls, and a
    /// stream's preroll is a network request).
    fn media_uri(&self, e: &Entry) -> Option<(String, bool)> {
        if let Some(p) = preview::local_media(e) {
            return Some((preview::file_uri_of(&p), false));
        }
        let item = self.media_fetch_for(e.id)?.items.first()?;
        if let Some(p) = &item.path {
            return Some((preview::file_uri_of(p), false));
        }
        item.stream.clone().map(|s| (s, true))
    }

    /// After the preview changes: close a player that belongs to another clip. Nothing is
    /// opened here — not even paused for a first frame: opening a stream is a network
    /// request, and a file's container is checked first. Space opens it.
    fn sync_player(&mut self, cx: &mut Context<Self>) {
        let keep = self.media_entry().map(|e| e.id);
        self.player.sync(keep, cx);
    }

    /// Space / `:play`: play or pause; for a URL clip with nothing fetched yet, fetch it from
    /// the daemon first (yt-dlp) and start it when it lands. Never runs on its own.
    fn play_media(&mut self, cx: &mut Context<Self>) {
        // no player in this build: say so before anything is fetched for it
        if !MediaPlayer::AVAILABLE {
            self.say("E: this clipborg-gui was built without the media player (feature `media`)");
            return;
        }
        let current = self.model.current_clip().map(|c| c.id);
        if current.is_some() && self.preview.as_ref().map(|p| p.id) != current {
            // its preview is still loading: play once it lands
            self.play_pending = current;
            return;
        }
        let Some(e) = self.media_entry().cloned() else {
            self.say(
                "E: not a media clip (a media file path, or a URL with [remote] media = \"ask\")",
            );
            return;
        };
        if self.media_uri(&e).is_some() {
            self.toggle_player(&e, cx);
            return;
        }
        match preview::fetch_slot(self.media_fetching, e.id) {
            preview::FetchSlot::Free => {}
            preview::FetchSlot::Same => {
                self.say("still fetching this clip's media…");
                return;
            }
            preview::FetchSlot::Queue => {
                // not lost: it plays when the running fetch finishes
                self.media_queued = Some(e.id);
                self.say("another clip's media is being fetched — this one plays right after");
                return;
            }
        }
        let id = e.id;
        self.media_fetching = Some(id);
        let req = Request::Fetch(FetchReq {
            id: Some(id),
            kind: FetchKind::Media,
            urls: Vec::new(),
            viewport: None,
        });
        let task = cx.background_executor().spawn(async move { fetch(&req) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                this.media_fetching = None;
                match res {
                    Ok(resp) => {
                        let ok = resp
                            .items
                            .first()
                            .is_some_and(|i| i.path.is_some() || i.stream.is_some());
                        if !ok {
                            this.say(format!(
                                "no media: {}",
                                resp.items
                                    .first()
                                    .and_then(|i| i.refused.as_deref())
                                    .unwrap_or("nothing came back")
                            ));
                        }
                        this.media_fetch = Some((id, resp));
                        // Space asked for it: start it, if it is still the clip shown
                        if ok && let Some(e) = this.media_entry().filter(|p| p.id == id).cloned() {
                            this.toggle_player(&e, cx);
                        }
                    }
                    Err(e) => this.say(format!("media: {e:#}")),
                }
                // a Space pressed on another clip meanwhile: its turn now
                if let Some(q) = this.media_queued.take()
                    && this.model.current_clip().map(|c| c.id) == Some(q)
                {
                    this.play_media(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn toggle_player(&mut self, e: &Entry, cx: &mut Context<Self>) {
        let Some((uri, _)) = self.media_uri(e) else {
            return;
        };
        match self.player.ensure_open(e.id, uri) {
            Ok(true) => self.tick_player(e.id, cx),
            Ok(false) => {}
            Err(msg) => return self.say(msg),
        }
        self.player.toggle();
    }

    /// While a clip's player is open, drain its bus a few times a second and repaint: paint
    /// only polls (and animates) while playing, so an end of media or an error that lands
    /// while paused would otherwise sit unseen. Ends when the player is closed or replaced.
    fn tick_player(&mut self, id: i64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let alive = this
                    .update(cx, |this, cx| {
                        let alive = this.player.poll_for(id);
                        if alive {
                            cx.notify();
                        }
                        alive
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn media_key(&mut self, cmd: &Cmd) {
        self.player.key(cmd);
    }

    fn remote_images_for(&self, id: i64) -> Option<&FetchResp> {
        self.remote_images
            .as_ref()
            .filter(|(for_id, _)| *for_id == id)
            .map(|(_, r)| r)
    }

    fn moved(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.model.cursor {
            self.list_scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        }
        self.load_preview(cx);
        cx.notify();
    }

    fn scroll_preview(&mut self, dy: Pixels) {
        let off = self.preview_scroll.offset();
        let max = self.preview_scroll.max_offset();
        let y = (off.y - dy).clamp(-max.y, px(0.));
        self.preview_scroll.set_offset(point(off.x, y));
    }

    // ---- keys -------------------------------------------------------------------------------

    /// Returns true when the key was consumed (the caller stops propagation, so the filter
    /// input never sees it).
    pub fn on_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // Fading out: the popup is already gone as far as the user is concerned.
        if self.closing.is_some() {
            return true;
        }
        // vim: a message stays up until the next key.
        if std::mem::take(&mut self.status_sticky) {
            self.status = None;
        }
        let key = Key {
            key: ks.key.to_lowercase(),
            ctrl: ks.modifiers.control,
            alt: ks.modifiers.alt,
            shift: ks.modifiers.shift,
            text: ks.key_char.clone(),
        };
        let state = keymap::State {
            focus: self.focus,
            overlay: self.overlay,
            bulk: self.model.bulk.is_some(),
            tree: self.model.tree_mode,
            pending_g: self.pending_g,
            settings: self.settings_mode,
            cmdline: self.cmdline,
            query_empty: self.input.read(cx).value().is_empty(),
            media: self.media_entry().is_some(),
        };
        // macOS: Command also counts as Alt for the popup's own shortcuts (see
        // `map_with_command`); GPUI calls Command `platform`.
        let command = cfg!(target_os = "macos") && ks.modifiers.platform;
        let Some(cmd) = keymap::map_with_command(&key, command, &state) else {
            self.pending_g = false;
            return false;
        };
        self.pending_g = matches!(cmd, Cmd::PendingG);
        self.run(cmd, window, cx);
        cx.notify();
        true
    }

    fn set_focus(&mut self, f: Focus, window: &mut Window, cx: &mut Context<Self>) {
        self.focus = f;
        match f {
            Focus::Filter => self.input.update(cx, |s, cx| s.focus(window, cx)),
            _ => window.focus(&self.focus_handle, cx),
        }
    }

    fn run(&mut self, cmd: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        let pinning = self.config.feature("pinning");
        let actions_on = self.config.feature("actions");
        match cmd {
            Cmd::Close => self.close(cx),
            Cmd::Move(d) => {
                self.model.move_by(d);
                self.moved(cx);
            }
            Cmd::Page(d) => {
                self.model.move_by(d * PAGE_ROWS);
                self.moved(cx);
            }
            Cmd::Top => {
                self.model.top();
                self.moved(cx);
            }
            Cmd::Bottom => {
                self.model.bottom();
                self.moved(cx);
            }
            Cmd::PendingG | Cmd::Swallow => {}
            Cmd::Copy => self.copy_current(cx),
            Cmd::FocusFilter => self.set_focus(Focus::Filter, window, cx),
            Cmd::FocusNext | Cmd::FocusPrev => {
                let order = [Focus::Filter, Focus::List, Focus::Preview];
                let i = order.iter().position(|f| *f == self.focus).unwrap_or(0);
                let next = if cmd == Cmd::FocusNext {
                    (i + 1) % 3
                } else {
                    (i + 2) % 3
                };
                self.set_focus(order[next], window, cx);
            }
            Cmd::PreviewScroll(n) => {
                self.scroll_preview(px(preview_line(self.tokens.font_size) * n))
            }
            Cmd::PreviewPage(f) => {
                let h = self.preview_scroll.bounds().size.height;
                self.scroll_preview(h * f);
            }
            Cmd::PreviewTop => self.preview_scroll.set_offset(point(px(0.), px(0.))),
            Cmd::PreviewBottom => {
                let max = self.preview_scroll.max_offset();
                self.preview_scroll.set_offset(point(px(0.), -max.y));
            }
            Cmd::TabGoto(i) => {
                let changed = self.model.switch_tab(i);
                self.tab_changed(changed, cx);
            }
            Cmd::TabNext => {
                let changed = self.model.next_tab();
                self.tab_changed(changed, cx);
            }
            Cmd::TabPrev => {
                let changed = self.model.prev_tab();
                self.tab_changed(changed, cx);
            }
            Cmd::Collapse => {
                self.model.collapse_or_up();
                self.moved(cx);
            }
            Cmd::Expand => {
                self.model.expand_or_into();
                self.moved(cx);
            }
            Cmd::ExpandAll => {
                self.model.expand_all();
                self.moved(cx);
            }
            Cmd::CollapseAll => {
                self.model.collapse_all();
                self.moved(cx);
            }
            Cmd::ToggleTree => {
                self.model.toggle_tree();
                self.refresh_hint(window, cx);
                self.requery(cx);
            }
            Cmd::ToggleBulk => {
                self.model.toggle_bulk();
                self.refresh_hint(window, cx);
            }
            Cmd::Delete => {
                if let Some(id) = self.model.current_clip().map(|e| e.id) {
                    self.delete(
                        DeleteReq {
                            ids: vec![id],
                            ..Default::default()
                        },
                        None,
                        cx,
                    );
                }
            }
            Cmd::DeleteApp => {
                if let Some(app) = self.model.current_clip().map(|e| e.app_class.clone())
                    && !app.is_empty()
                {
                    // Ask the daemon how many it would delete (it keeps pinned clips), then
                    // confirm; nothing is deleted until `y`.
                    let probe = DeleteReq {
                        app: Some(app.clone()),
                        dry_run: true,
                        ..Default::default()
                    };
                    self.request(
                        Request::Delete(probe),
                        cx,
                        move |this, r: clipborg_ipc::DeleteResp, _cx| {
                            // The probe is async: if another overlay opened (or the popup
                            // started closing) meanwhile, don't clobber it.
                            if !keymap::can_open_app_confirm(this.overlay, this.closing.is_some()) {
                                return;
                            }
                            if r.count == 0 {
                                this.say(format!("no unpinned clips from {app}"));
                            } else {
                                this.app_confirm = Some((app, r.count));
                                this.overlay = Overlay::AppConfirm;
                            }
                        },
                    );
                }
            }
            Cmd::OpenPinPicker => {
                if let Some(e) = self.model.current_clip().filter(|_| pinning) {
                    self.pin_for = e.id;
                    self.pin_index = PIN_MODES.iter().position(|m| *m == e.pin_mode).unwrap_or(0);
                    self.overlay = Overlay::PinPicker;
                }
            }
            Cmd::OpenActions => {
                if let Some(id) = self
                    .model
                    .current_clip()
                    .filter(|_| actions_on)
                    .map(|e| e.id)
                {
                    self.actions_for = id;
                    self.request(
                        Request::Actions(EntryReq::id(id)),
                        cx,
                        |this, r: ActionsResp, _| {
                            this.actions = r.actions;
                            this.actions_index = 0;
                            if !this.actions.is_empty() {
                                this.overlay = Overlay::Actions;
                            }
                        },
                    );
                }
            }
            Cmd::OpenLlm => self.open_llm(cx),
            Cmd::FetchRemote => self.fetch_remote(true, cx),
            Cmd::MediaToggle => self.play_media(cx),
            Cmd::MediaSeek(_) | Cmd::MediaMute => self.media_key(&cmd),
            Cmd::LlmTmux => self.llm_tmux(cx),
            Cmd::LlmBackendPicker => self.llm_backend_picker(cx),
            Cmd::LlmCopy => self.llm_copy(cx),
            Cmd::LlmInsert => self.llm_insert(cx),
            Cmd::LlmCopyClose => self.llm_copy_close(cx),
            Cmd::LlmScroll(n) => self.llm_scroll(n),
            Cmd::LlmPage(f) => self.llm_page(f),
            Cmd::OpenSettings => self.open_settings(),
            Cmd::SettingsEdit => self.start_field_edit(window, cx),
            Cmd::EditCommit => self.finish_field_edit(true, window, cx),
            Cmd::EditCancel => self.finish_field_edit(false, window, cx),
            Cmd::SettingsLeave => {
                if self.settings_dirty() {
                    self.settings_msg = Some("unsaved changes  ·  :w save  ·  :q! discard".into());
                } else {
                    self.close_settings(window, cx);
                }
            }
            Cmd::CommandStart => {
                self.command_buf.clear();
                self.cmdline = true;
                self.history_pos = None;
                self.settings_msg = None;
                self.status = None;
            }
            Cmd::CommandPush(t) => self.command_buf.push_str(&t),
            Cmd::CommandPop => {
                // Backspace on an empty line leaves it, as in vim — and takes the output with it.
                if self.command_buf.pop().is_none() {
                    self.cmdline = false;
                    self.close_shell();
                }
            }
            Cmd::CommandCancel => {
                self.command_buf.clear();
                self.cmdline = false;
                // Closing the command line discards the output block, unkept.
                self.close_shell();
            }
            Cmd::Interrupt => match &self.shell {
                Some(v) if v.outcome.is_none() => v.cancel.store(true, Ordering::Relaxed),
                _ => {
                    self.command_buf.clear();
                    self.cmdline = false;
                    self.close_shell();
                }
            },
            Cmd::EditorSave => self.save_editor(window, cx),
            Cmd::EditorLeave => {
                let dirty = self.editor_dirty(cx);
                match self.editor.as_mut() {
                    Some(v) if dirty && !v.confirm_discard => {
                        v.confirm_discard = true;
                        self.say(
                            "unsaved edits  ·  Ctrl-S save as a new clip  ·  Esc again to discard",
                        );
                    }
                    _ => self.close_editor(window, cx),
                }
            }
            Cmd::OutputYank => self.yank_output(cx),
            Cmd::OutputSave => self.save_output(cx),
            Cmd::OutputScroll(f) => {
                let off = self.shell_scroll.offset();
                let max = self.shell_scroll.max_offset();
                let h = self.shell_scroll.bounds().size.height;
                let y = (off.y - h * f).clamp(-max.y, px(0.));
                self.shell_scroll.set_offset(point(off.x, y));
            }
            Cmd::CommandComplete => {
                if let Some(done) = crate::command::complete(&self.command_buf) {
                    self.command_buf = done;
                }
            }
            Cmd::CommandHistory(d) => self.history_step(d),
            Cmd::CommandRun => self.run_command(window, cx),
            Cmd::SettingsAdjust(d) => {
                let field = settings::FIELDS[self.settings_index];
                field.adjust(&mut self.gui_config, &self.tokens, d);
                self.retheme(cx);
            }
            Cmd::SettingsReset => {
                settings::FIELDS[self.settings_index].reset(&mut self.gui_config);
                self.retheme(cx);
            }
            Cmd::OverlayMove(d) => {
                let (idx, len) = match self.overlay {
                    Overlay::Settings => (&mut self.settings_index, settings::FIELDS.len()),
                    Overlay::Actions => (&mut self.actions_index, self.actions.len()),
                    Overlay::PinPicker => (&mut self.pin_index, PIN_MODES.len()),
                    Overlay::LlmPrompts | Overlay::LlmBackends => return self.llm_move(d),
                    _ => return,
                };
                *idx = (*idx as isize + d).clamp(0, len.saturating_sub(1) as isize) as usize;
                if self.overlay == Overlay::Settings {
                    self.settings_scroll.scroll_to_item(self.settings_index);
                }
            }
            Cmd::OverlayClose => {
                if self.overlay == Overlay::ShellConfirm {
                    self.pending_shell = None;
                    self.cmdline = true;
                    self.say("not run");
                }
                if self.overlay == Overlay::Settings {
                    // Esc in settings = discard the unsaved edits.
                    self.gui_config = self.saved_config.clone();
                    self.retheme(cx);
                }
                if self.overlay == Overlay::LlmResult {
                    self.llm_discard();
                }
                if self.overlay == Overlay::LlmConfirm {
                    self.llm_confirm_cancel();
                }
                self.overlay = Overlay::None;
                self.bulk_confirm.clear();
                self.app_confirm = None;
            }
            Cmd::OverlayAccept => self.accept_overlay(cx),
            Cmd::BulkToggle => self.model.bulk_toggle_current(),
            Cmd::BulkAll => self.model.bulk_select_all(),
            Cmd::BulkNone => self.model.bulk_clear(),
            Cmd::BulkAccept => {
                let ids: Vec<i64> = self.model.bulk.iter().flatten().copied().collect();
                if !ids.is_empty() {
                    self.bulk_confirm = ids;
                    self.overlay = Overlay::BulkConfirm;
                }
            }
            Cmd::DurationPush(s) => self.duration_buf.push_str(&s),
            Cmd::DurationPop => {
                self.duration_buf.pop();
            }
        }
    }

    fn tab_changed(&mut self, changed: bool, cx: &mut Context<Self>) {
        if changed {
            self.preview = None;
            self.requery(cx);
        }
    }

    fn refresh_hint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text: SharedString = hint(&self.model, self.model.bulk.is_some()).0.into();
        self.input
            .update(cx, |s, cx| s.set_placeholder(text, window, cx));
    }

    fn accept_overlay(&mut self, cx: &mut Context<Self>) {
        match self.overlay {
            Overlay::Actions => {
                if let Some(a) = self.actions.get(self.actions_index) {
                    let req = Request::Act(EntryReq {
                        id: Some(self.actions_for),
                        action: Some(a.id.clone()),
                        ..Default::default()
                    });
                    // QML runAction: fire, then close the dialog. Blocking so the request is
                    // on the wire before the process exits.
                    self.fire_and_quit(req, cx);
                }
            }
            Overlay::PinPicker => {
                let mode = PIN_MODES[self.pin_index];
                self.overlay = Overlay::None;
                if mode == "until" {
                    self.duration_buf.clear();
                    self.overlay = Overlay::PinDuration;
                } else {
                    let req = Request::Pin(EntryReq {
                        id: Some(self.pin_for),
                        pin_mode: Some(mode.into()),
                        ..Default::default()
                    });
                    self.request(req, cx, |this, _: OkResp, cx| this.requery(cx));
                }
            }
            Overlay::PinDuration => {
                // An unparseable duration keeps the prompt open, as in QML.
                if let Some(secs) = parse_duration_secs(&self.duration_buf) {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    let req = Request::Pin(EntryReq {
                        id: Some(self.pin_for),
                        pin_mode: Some("until".into()),
                        expires_at: Some(now + secs),
                        ..Default::default()
                    });
                    self.overlay = Overlay::None;
                    self.request(req, cx, |this, _: OkResp, cx| this.requery(cx));
                }
            }
            // Enter in the settings panel edits a field; saving is `:w`. Never reached.
            Overlay::Settings => {}
            Overlay::BulkConfirm => {
                let ids = std::mem::take(&mut self.bulk_confirm);
                self.overlay = Overlay::None;
                self.model.bulk = None;
                self.delete(
                    DeleteReq {
                        ids,
                        ..Default::default()
                    },
                    None,
                    cx,
                );
            }
            Overlay::AppConfirm => {
                self.overlay = Overlay::None;
                if let Some((app, _)) = self.app_confirm.take() {
                    self.delete(
                        DeleteReq {
                            app: Some(app.clone()),
                            ..Default::default()
                        },
                        Some(app),
                        cx,
                    );
                }
            }
            Overlay::ShellConfirm => {
                self.overlay = Overlay::None;
                if let Some(p) = self.pending_shell.take() {
                    self.start_launch_cx(p, cx);
                }
            }
            // Ctrl-S saves the editor; Enter is a newline there.
            Overlay::LlmPrompts | Overlay::LlmBackends => self.llm_accept(cx),
            Overlay::LlmConfirm => self.llm_confirm_accept(cx),
            // The result view's Enter is LlmCopyClose.
            Overlay::LlmResult | Overlay::Editor | Overlay::None => {}
        }
    }

    fn delete(&mut self, req: DeleteReq, from: Option<String>, cx: &mut Context<Self>) {
        self.request(
            Request::Delete(req),
            cx,
            move |this, r: clipborg_ipc::DeleteResp, cx| {
                this.status = Some(
                    match from {
                        Some(app) => format!("deleted {} from {app}", r.deleted),
                        None => format!("deleted {}", r.deleted),
                    }
                    .into(),
                );
                this.status_sticky = true;
                this.requery(cx);
            },
        );
    }

    fn fire_and_quit(&mut self, req: Request, cx: &mut Context<Self>) {
        match call::<serde_json::Value>(&req) {
            Ok(_) => self.close(cx),
            Err(e) => {
                self.overlay = Overlay::None;
                self.status = Some(format!("{e:#}").into());
            }
        }
    }

    /// Enter: the same `copy` op the QML dialog sends (the daemon owns the clipboard
    /// source, so this process may exit right after), or `copy_text` for a register.
    fn copy_current(&mut self, cx: &mut Context<Self>) {
        let req = match self.model.current().map(|r| &r.kind) {
            Some(RowKind::Clip(e)) => Request::Copy(EntryReq::id(e.id)),
            Some(RowKind::Register(r)) => Request::CopyText {
                text: r.content.clone(),
            },
            _ => return,
        };
        self.fire_and_quit(req, cx);
    }
}

/// A gui.toml string that is actually set: `editor = ""` means unset, not "run nothing".
fn nonblank(v: &Option<String>) -> Option<String> {
    v.clone().filter(|s| !s.trim().is_empty())
}

pub(super) fn call<T: DeserializeOwned>(req: &Request) -> anyhow::Result<T> {
    let mut c = Client::connect()?;
    c.set_timeout(Some(Duration::from_secs(5)))?;
    c.call(req)
}

/// A `fetch`, which may legitimately run far past [`call`]'s 5 s: a yt-dlp download is
/// allowed `media_timeout_secs` (default 120), a page screenshot `screenshot_timeout_secs`.
/// With 5 s the read timed out first and every slow fetch failed as "Resource temporarily
/// unavailable (os error 11)". The daemon keeps those limits private and enforces them
/// itself, answering with an error when one runs out, so this waits out the longest value
/// the config validation accepts plus a margin: a backstop for a daemon that never answers.
fn fetch(req: &Request) -> anyhow::Result<FetchResp> {
    let mut c = Client::connect()?;
    c.set_timeout(Some(fetch_wait(req)))?;
    c.call(req)
}

fn fetch_wait(req: &Request) -> Duration {
    // the upper bounds in `src/config.rs`'s `[remote]` validation
    const MEDIA_MAX_SECS: u64 = 1800;
    const PAGE_OR_IMAGE_MAX_SECS: u64 = 120;
    let secs = match req {
        Request::Fetch(f) if f.kind == FetchKind::Media => MEDIA_MAX_SECS,
        _ => PAGE_OR_IMAGE_MAX_SECS,
    };
    Duration::from_secs(secs + 10)
}

/// The footer's left side: which pane has focus, the player state, the mode's keys, then the
/// pane's own navigation. Ordered so a narrow footer, which truncates at the right, drops the
/// navigation keys (also listed in `:help`) before the actions.
/// [`footer_line`] with its key names in the platform's spelling ([`keymap::platform_keys`]).
fn platform_footer(line: String) -> String {
    keymap::platform_keys(&line).into_owned()
}

fn footer_line(focus: Focus, media: Option<&str>, keys: &str) -> String {
    let (pane, nav) = match focus {
        Focus::Filter => ("filter", ": command (empty search)  ·  Tab: list"),
        Focus::List => (
            "list",
            "j/k gg/G ^u PgUp/PgDn  ·  / filter  ·  : command  ·  Tab: preview",
        ),
        Focus::Preview => ("preview", "j/k ^d/^u g/G  ·  : command  ·  Tab: filter"),
    };
    let mut parts = vec![pane];
    parts.extend(media);
    parts.push(keys);
    parts.push(nav);
    parts.join("  ·  ")
}

/// The mode's name, for the search field's placeholder, and its keys, for the footer.
///
/// The keys used to be the placeholder too, as in QML. A placeholder is gone as soon as one
/// character is typed, and the popup opens into the search field, so the keys were hidden
/// whenever a search was active, and cut at the field's width otherwise (Alt+P pin was never
/// visible). The footer is always there. Keys are in priority order: the footer truncates
/// at its right end, so the least used ones go first.
fn hint(model: &Model, bulk: bool) -> (&'static str, &'static str) {
    if bulk {
        (
            "Bulk delete",
            "Space toggle  ·  a all  ·  A none  ·  Enter delete  ·  Esc leave",
        )
    } else if model.tab().registers {
        (
            "Live nvim registers",
            "Enter copies  ·  Alt+[ / Alt+] switch tab",
        )
    } else if model.tree_mode {
        (
            "Clipboard (tree)",
            "Alt+H/L fold  ·  Alt+R/M all  ·  Ctrl+T flat  ·  Ctrl+Shift+X bulk delete",
        )
    } else {
        (
            "Search",
            "Enter copies  ·  Alt+P pin  ·  Ctrl+A actions  ·  Ctrl+L llm  ·  Ctrl+D delete  ·  Alt+[ ] tabs  ·  Ctrl+T tree  ·  Ctrl+, settings",
        )
    }
}

fn fmt_ts(secs: i64) -> String {
    if secs <= 0 {
        return "?".into();
    }
    // Local time via libc: no date crate for one format string.
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: localtime_r writes only into `tm`, which outlives the call.
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return "?".into();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

fn glyph(category: &str) -> &'static str {
    match category {
        "url" => "🔗",
        "color" => "🎨",
        "email" => "✉",
        "file-path" | "files" => "🗂",
        "code" => "💻",
        "image" | "image-path" => "🖼",
        _ => "📝",
    }
}

impl Focusable for Popup {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Popup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.tokens.clone();
        // Rounds the compositor blur region (and the transparent corners) to the frame.
        window.set_client_corner_radii(Corners::all(px(t.radius)));
        // `-c` commands, once there is a history to run them against. Here because running a
        // command can need the window (focus, closing the panel), and render has it.
        if self.history_loaded && !self.opts.commands.is_empty() {
            for c in std::mem::take(&mut self.opts.commands) {
                self.command_buf = c.trim_start_matches(':').to_string();
                self.run_command(window, cx);
            }
        }
        if self.editor_pending.is_some() {
            self.mount_editor(window, cx);
        }
        // Backdrop changes (settings screen, gui.toml edits) apply live.
        let background = window_background(&t);
        if background != self.applied_background {
            window.set_background_appearance(background);
            self.applied_background = background;
        }

        let (fg, sub, accent, surface, bg) = (
            hsla(t.fg),
            hsla(t.subtext),
            hsla(t.accent),
            hsla(t.surface),
            hsla(t.bg),
        );
        let mono = font_family(&t.font_mono);
        let fs = px(t.font_size);

        let count = self.model.rows.iter().filter(|r| !r.is_header()).count();
        let header = div()
            .flex()
            .items_center()
            .gap(px(t.pad))
            .pb(px(8.))
            .border_b_1()
            .border_color(accent)
            // The app icon, immediately left of the wordmark — the QML dialog's `brandIcon` slot.
            .children(
                crate::icons::image(&t.icon, t.accent)
                    .map(|i| img(i).size(px(t.font_size + 9.)).flex_none()),
            )
            .child(
                div()
                    .text_color(accent)
                    .font_weight(FontWeight::BOLD)
                    .child("clipborg"),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(sub))
            .child(
                div()
                    .flex_1()
                    .child(Input::new(&self.input).appearance(false).cleanable(false)),
            )
            .child(
                div()
                    .text_size(px(hint_size(t.font_size)))
                    .text_color(sub)
                    // no count while the daemon is down: the rows are the last answer's
                    .child(result_count(count, self.daemon_down)),
            )
            // The way into settings for a mouse, and a reminder of the key for everyone else.
            .child(
                div()
                    .id("settings")
                    .px(px(6.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_color(if self.overlay == Overlay::Settings {
                        accent
                    } else {
                        sub
                    })
                    .hover(|d| d.text_color(accent).bg(accent.opacity(0.12)))
                    .tooltip(|window, cx| {
                        gpui_component::tooltip::Tooltip::new(
                            keymap::platform_keys("Settings  (Ctrl+,)").into_owned(),
                        )
                        .build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.overlay == Overlay::None {
                            this.open_settings();
                            cx.notify();
                        }
                    }))
                    .child("⚙"),
            );

        let tabs =
            div()
                .flex()
                .gap(px(4.))
                .py(px(6.))
                .children(self.model.tabs.iter().enumerate().map(|(i, tab)| {
                    let active = i == self.model.tab_index;
                    div()
                        .id(("tab", i))
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .text_size(px(hint_size(t.font_size)))
                        .text_color(if active { accent } else { sub })
                        .when(active, |d| {
                            d.bg(accent.opacity(0.15)).border_b_2().border_color(accent)
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let changed = this.model.switch_tab(i);
                            this.tab_changed(changed, cx);
                            cx.notify();
                        }))
                        .child(tab.label)
                }));

        // Under the editor the list would ghost through its panel; it isn't usable there anyway.
        let list = (self.overlay != Overlay::Editor).then(|| match self.list_placeholder(cx) {
            Some((title, hint)) => render_placeholder(&t, title, hint).into_any_element(),
            None => self.render_list(&t, cx).into_any_element(),
        });
        // The Markdown TextView paints its text in a later layer than our overlays, so it would
        // show through the settings panel that sits over it. The panel covers the pane anyway.
        let preview = (self.overlay != Overlay::Settings
            && self.overlay != Overlay::Editor
            && !self.llm_is_open())
        .then(|| self.render_preview(&t));

        let focus_ring = |f: Focus| {
            if self.focus == f {
                accent.opacity(0.5)
            } else {
                transparent_black()
            }
        };
        let body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap(px(t.pad))
            .child(
                div()
                    .flex_basis(relative(0.55))
                    .min_w_0()
                    .h_full()
                    .border_1()
                    .rounded(px(t.radius))
                    .border_color(focus_ring(Focus::List))
                    .children(list),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .rounded(px(t.radius))
                    .border_1()
                    .border_color(focus_ring(Focus::Preview))
                    .bg(bg.opacity(0.5))
                    .children(preview),
            );

        // Vim's bottom line: the command being typed, else the focus hint and the last message.
        let status = if self.cmdline && self.overlay != Overlay::Settings {
            div()
                .pt(px(6.))
                .flex()
                .justify_between()
                .gap(px(12.))
                .text_size(fs)
                .text_color(fg)
                .child(div().flex_none().child(format!(":{}▏", self.command_buf)))
                .children(self.status.clone().map(|s| {
                    let c = if is_error(&s) { hsla(t.urgent) } else { sub };
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(hint_size(t.font_size)))
                        .text_color(c)
                        .child(s)
                }))
        } else {
            div()
                .pt(px(6.))
                .flex()
                .justify_between()
                .gap(px(12.))
                .text_size(px(hint_size(t.font_size)))
                .text_color(sub)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(platform_footer(footer_line(
                            self.focus,
                            // visible from any pane, and for audio-only clips (no video surface);
                            // left out while a status message is up, so it never squeezes that out
                            self.media_entry()
                                .filter(|_| self.status.is_none())
                                .and_then(|e| self.player.state_for(e.id))
                                .map(PlayState::hint)
                                .filter(|h| !h.is_empty()),
                            hint(&self.model, self.model.bulk.is_some()).1,
                        ))),
                )
                // the message wins over the keys, but never takes more than half the line
                .children(self.status.clone().map(|s| {
                    let c = if is_error(&s) { hsla(t.urgent) } else { fg };
                    div()
                        .flex_none()
                        .max_w(relative(0.5))
                        .truncate()
                        .text_color(c)
                        .child(s)
                }))
        };

        let frame = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .p(px(t.pad))
            .bg(surface.opacity(t.surface_opacity))
            .border_1()
            .border_color(accent)
            .rounded(px(t.radius))
            .text_color(fg)
            .text_size(fs)
            .font_family(mono)
            .child(header)
            .child(tabs)
            .child(body)
            .children(self.render_shell(&t))
            .child(status)
            .children(self.render_overlay(&t, cx));

        let alpha = self.fade(window);
        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .opacity(alpha)
            .child(frame)
    }
}

/// What decides the list pane before the model is asked.
#[derive(Debug, PartialEq, Eq)]
enum ListGate {
    /// Draw the list as it is (blank before the loading delay, or under an error status).
    List,
    Loading,
    /// Ask `Model::empty_state`: the list is empty for a reason it can name.
    EmptyState,
}

/// Whether a failed request puts up "daemon not running": only an unreachable daemon, and for
/// a list/registers query (`seq`) only the latest one — a slow failure must not undo the
/// answer of a newer query that got through. Other requests carry no sequence.
fn failure_marks_down(unreachable: bool, seq: Option<u64>, query_seq: u64) -> bool {
    unreachable && seq.is_none_or(|s| s == query_seq)
}

/// The status line after a failed request: the error, except a list/registers query's
/// (`list_query`) connect error while the list already says "clipborg daemon not running" —
/// the same news twice, the raw one louder. Any other request (an action, a prompt fetch, a
/// save) keeps its error: the user asked for it, and an overlay may hide the list.
fn failure_status(
    daemon_down: bool,
    unreachable: bool,
    list_query: bool,
    error: String,
) -> Option<String> {
    (!(daemon_down && unreachable && list_query)).then_some(error)
}

/// Where the list query stands, as [`list_gate`] reads it: the popup's own flags, by name.
#[derive(Debug, Clone, Copy)]
struct ListPhase {
    /// The latest query has an answer (rows, or an error), and no "Loading…" is being held.
    answered: bool,
    /// "Loading…" is up: the loading delay has passed.
    loading_shown: bool,
    /// The last request could not reach the daemon.
    daemon_down: bool,
    /// The latest query's answer was a running daemon's error reply.
    list_failed: bool,
}

/// A down daemon always gets its state. Otherwise: nothing to say before the first answer
/// (then "Loading…"), and nothing after a daemon's error reply: the status line has the
/// error, and "Nothing copied yet" under it would be a guess.
fn list_gate(phase: ListPhase) -> ListGate {
    let ListPhase {
        answered,
        loading_shown,
        daemon_down,
        list_failed,
    } = phase;
    if daemon_down {
        ListGate::EmptyState
    } else if !answered {
        if loading_shown {
            ListGate::Loading
        } else {
            ListGate::List
        }
    } else if list_failed {
        ListGate::List
    } else {
        ListGate::EmptyState
    }
}

/// The header's "N results", or nothing while the daemon is down.
fn result_count(count: usize, daemon_down: bool) -> String {
    if daemon_down {
        String::new()
    } else {
        format!("{count} {}", if count == 1 { "result" } else { "results" })
    }
}

/// An empty-state message, centred in the list pane: the title, and the hint dimmed below.
fn render_placeholder(t: &Tokens, title: String, hint: Option<String>) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(4.))
        .p(px(t.pad))
        .text_center()
        .child(div().text_color(hsla(t.fg)).child(title))
        .children(hint.map(|h| {
            // Full width so a long hint (the daemon one) wraps in the narrow popup.
            div()
                .w_full()
                .text_size(px(hint_size(t.font_size)))
                .text_color(hsla(t.subtext))
                .child(h)
        }))
}

impl Popup {
    /// What the list pane shows instead of rows, if anything. Before the first answer an
    /// empty list means "not asked yet": blank, then "Loading…" once the delay has passed.
    fn list_placeholder(&self, cx: &App) -> Option<(String, Option<String>)> {
        // A "Loading…" still inside its minimum counts as not answered yet.
        let held = empty::loading_held(
            self.loading_shown_at
                .map(|at| at.elapsed().as_millis().min(u64::MAX as u128) as u64),
        );
        match list_gate(ListPhase {
            answered: self.answered && !held,
            loading_shown: self.loading_shown,
            daemon_down: self.daemon_down,
            list_failed: self.list_failed,
        }) {
            ListGate::List => None,
            ListGate::Loading => Some((empty::LOADING.to_string(), None)),
            ListGate::EmptyState => {
                let search = self.input.read(cx).value().to_string();
                let on_tab = !self.model.tab().categories.is_empty();
                self.model
                    .empty_state(&search, self.daemon_down)
                    .map(|s: EmptyState| {
                        // No key clears the search box (it is plain text); Alt+1 is `all`.
                        let hint = s
                            .hint_with(!search.trim().is_empty(), on_tab, None, Some("Alt+1"))
                            .map(|h| keymap::platform_keys(&h).into_owned());
                        (s.title(), hint)
                    })
            }
        }
    }

    fn render_list(&self, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.model.rows.clone();
        let cursor = self.model.cursor;
        let bulk = self.model.bulk.clone();
        // QML's placement: flat rows carry their app's icon; in tree mode the app header does
        // and the rows under it don't repeat it — except under a site header, which names no
        // app, so the row keeps it.
        let row_icons = !self.model.tree_mode || self.model.tab().by_host;
        let icons = self.app_icons.clone();
        let icon_for = move |app: &str| icons.get(app).cloned().flatten();
        let (fg, sub, accent) = (hsla(t.fg), hsla(t.subtext), hsla(t.accent));
        let hint_px = px(hint_size(t.font_size));
        let row_h = row_height(t.font_size);
        uniform_list(
            "history",
            rows.len(),
            cx.processor(move |_this, range: std::ops::Range<usize>, _window, cx| {
                range
                    .map(|i| {
                        let row: &Row = &rows[i];
                        let selected = Some(i) == cursor;
                        let marked = row
                            .clip()
                            .is_some_and(|e| bulk.as_ref().is_some_and(|b| b.contains(&e.id)));
                        let indent = match row.kind {
                            RowKind::HeaderApp | RowKind::HeaderHost => 0.,
                            RowKind::HeaderWindow => 14.,
                            _ if row.clip().is_some() && rows.iter().any(Row::is_header) => 28.,
                            _ => 0.,
                        };
                        let base = div()
                            .id(i)
                            .h(px(row_h))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .pl(px(8. + indent))
                            .pr(px(8.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(|d| d.bg(accent.opacity(0.08)))
                            .when(selected, |d| {
                                d.bg(accent.opacity(0.2)).border_l_2().border_color(accent)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| this.click_row(i, cx)));
                        let app_icon =
                            |app: &str| icon_for(app).map(|p| img(p).size(px(16.)).flex_none());
                        if row.is_header() {
                            let lead: Option<AnyElement> = match row.kind {
                                RowKind::HeaderApp => {
                                    let app = row.key.trim_start_matches("app:");
                                    app_icon(app).map(IntoElement::into_any_element)
                                }
                                // A site header has no app icon; the site glyph stands in.
                                RowKind::HeaderHost => Some(div().child("🔗").into_any_element()),
                                _ => None,
                            };
                            base.text_color(accent)
                                .font_weight(FontWeight::BOLD)
                                .child(if row.collapsed { "▸" } else { "▾" })
                                .children(lead)
                                .child(div().truncate().child(row.label.clone()))
                        } else {
                            let icon = match &row.kind {
                                RowKind::Clip(e) => glyph(&e.category),
                                _ => "⌨",
                            };
                            let app = row
                                .clip()
                                .filter(|_| row_icons)
                                .and_then(|e| app_icon(&e.app_class));
                            base.children(app)
                                .child(
                                    div()
                                        .w(px(18.))
                                        .text_color(if marked { accent } else { sub })
                                        .child(if bulk.is_some() {
                                            if marked { "■" } else { "□" }
                                        } else {
                                            icon
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .min_w_0()
                                        .child(div().truncate().text_color(fg).child(
                                            row.label.lines().next().unwrap_or("").to_string(),
                                        ))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(hint_px)
                                                .text_color(sub)
                                                .child(row.sub.clone()),
                                        ),
                                )
                        }
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.list_scroll)
        .size_full()
    }

    fn render_preview(&self, t: &Tokens) -> impl IntoElement {
        let sub = hsla(t.subtext);
        let small = px(hint_size(t.font_size));
        let meta_line = |k: &str, v: String| {
            div()
                .flex()
                .gap(px(6.))
                .child(div().text_color(sub).child(format!("{k}:")))
                .child(v)
        };

        // With the daemon down the list shows its state, not rows: a detail pane still
        // holding the last entry would describe a list that isn't there.
        let current = (!self.daemon_down).then(|| self.model.current()).flatten();
        let content = match current.map(|r| &r.kind) {
            Some(RowKind::Register(r)) => div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(small)
                        .child(meta_line("register", format!("\"{}", r.register))),
                )
                .child(div().h(px(1.)).bg(sub.opacity(0.4)).my(px(6.)))
                .child(div().whitespace_normal().child(clip_text(&r.content))),
            Some(RowKind::Clip(e)) => {
                let full = self.preview.as_ref().filter(|p| p.id == e.id);
                let e = full.unwrap_or(e);
                let pin = if e.pin_mode == "until" {
                    format!(
                        "until ({})",
                        e.expires_at.map(fmt_ts).unwrap_or_else(|| "?".into())
                    )
                } else {
                    e.pin_mode.clone()
                };
                // What the clip is called and what was said about it: its own title, note and
                // tags (`:title`, `:note`, `:tag`), or a fetched page title.
                let note = e.meta("note").map(String::from);
                // a URL clip's card shows the title itself
                let card_meta = clipborg_ipc::remote::page_url(e).and_then(|_| {
                    preview::card_meta(
                        e,
                        self.remote_images_for(e.id).and_then(|r| r.page.as_ref()),
                    )
                });
                let title = e.title().filter(|_| card_meta.is_none());
                let annotations =
                    (title.is_some() || note.is_some() || !e.tags.is_empty()).then(|| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .mb(px(6.))
                            .children(title.map(|title| {
                                div()
                                    .font_weight(FontWeight::BOLD)
                                    .whitespace_normal()
                                    .child(title.to_string())
                            }))
                            .children(note.map(|n| div().whitespace_normal().child(n)))
                            .children((!e.tags.is_empty()).then(|| {
                                div()
                                    .text_size(small)
                                    .text_color(hsla(t.accent))
                                    .child(preview::tag_line(&e.tags))
                            }))
                    });
                let meta = div()
                    .flex()
                    .flex_col()
                    .text_size(small)
                    .child(
                        div()
                            .flex()
                            .gap(px(12.))
                            .child(meta_line("id", e.id.to_string()))
                            .child(meta_line("kind", e.kind.clone()))
                            .child(meta_line("category", e.category.clone())),
                    )
                    .child(meta_line("app", e.app_class.clone()))
                    .child(meta_line(
                        "window",
                        if e.window_title.is_empty() {
                            "(none)".into()
                        } else {
                            e.window_title.clone()
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .gap(px(12.))
                            .child(meta_line("source", e.source.clone()))
                            .child(meta_line("pin", pin)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(12.))
                            .child(meta_line("created", fmt_ts(e.created_at)))
                            .child(meta_line(
                                "used",
                                format!("{} (x{})", fmt_ts(e.last_used_at), e.use_count),
                            )),
                    );
                let fetched = self.remote_images_for(e.id);
                let page_url = clipborg_ipc::remote::page_url(e);
                // media: what there is to play and how, then the player itself
                let media_hint = page_url
                    .as_ref()
                    .filter(|_| self.media_uri(e).is_none())
                    .and_then(|_| {
                        preview::media_hint(
                            self.config.remote_mode("media"),
                            self.media_fetch_for(e.id),
                            self.media_fetching == Some(e.id),
                        )
                    })
                    .or_else(|| {
                        // there to play (a local file, or fetched) but not opened yet
                        let ready = self.media_entry().is_some_and(|m| m.id == e.id)
                            && self.media_uri(e).is_some()
                            && !self.player_open_for(e.id);
                        ready.then(|| preview::READY_MEDIA_HINT.to_string())
                    })
                    .map(|h| {
                        div()
                            .text_size(small)
                            .text_color(sub)
                            .mb(px(6.))
                            .child(keymap::platform_keys(&h).into_owned())
                    });
                let media_view = {
                    let pane = self.preview_scroll.bounds().size;
                    let w = if pane.width > px(0.) {
                        pane.width - px(t.pad * 2.)
                    } else {
                        px(480.)
                    };
                    self.player.view_for(
                        e.id,
                        w,
                        (pane.height * 0.6).max(px(160.)),
                        small,
                        sub,
                        hsla(t.accent),
                    )
                };
                // A URL clip's card: the page's first screen (taken by the daemon's headless
                // browser), then what the page says about itself. Opening it is Ctrl-A.
                let thumb_h = (self.preview_scroll.bounds().size.height * 0.5).max(px(120.));
                // Before a fetch, the card is what the entry has saved (`[remote] metadata`);
                // the thumbnail only ever comes from a fetch. An open player replaces it: both
                // show the same page, and together they push the player out of view.
                let thumb = fetched
                    .filter(|_| !self.player_open_for(e.id))
                    .and_then(|r| r.items.first())
                    .and_then(|i| i.path.clone());
                let card = page_url.as_ref().and_then(|url| {
                    let meta = card_meta.clone();
                    (meta.is_some() || fetched.is_some()).then_some((url, meta.unwrap_or_default()))
                });
                let card = card.map(|(url, meta)| {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .mb(px(8.))
                        .children(thumb.map(|p| {
                            img(PathBuf::from(p))
                                .w_full()
                                // an explicit box: the thumbnail has the pane's shape, so half the
                                // pane's height shows its top half-screen; unsized, it collapsed
                                // the column
                                .h(thumb_h)
                                .object_fit(ObjectFit::Contain)
                                .rounded(px(t.radius / 2.))
                        }))
                        .children(meta.title.map(|title| {
                            div()
                                .font_weight(FontWeight::BOLD)
                                .whitespace_normal()
                                .child(title)
                        }))
                        .child(
                            div()
                                .text_size(small)
                                .text_color(sub)
                                .child(preview::site_line(meta.site.as_deref(), url)),
                        )
                        .children(meta.description.map(|d| div().whitespace_normal().child(d)))
                });
                // `[remote]`: a line saying what there is to load, and how — or, with its mode `off`,
                // that it is off and where to turn it on.
                let off_hint = || preview::entry_remote_off_hint(e, &self.config).map(String::from);
                let remote_hint = match (&e.content, e.kind.as_str()) {
                    _ if page_url.is_some() => preview::page_hint(
                        self.config.remote_mode("page_thumbnails"),
                        fetched,
                        self.fetching == Some(e.id),
                    )
                    .or_else(off_hint),
                    (Some(text), "text")
                        if matches!(preview::classify(e, text), preview::Kind::Markdown) =>
                    {
                        preview::remote_hint(
                            self.config.remote_mode("preview_images"),
                            clipborg_ipc::remote::image_urls(text).len(),
                            fetched,
                            self.fetching == Some(e.id),
                        )
                        .or_else(off_hint)
                    }
                    _ => None,
                }
                .map(|h| {
                    div()
                        .text_size(small)
                        .text_color(sub)
                        .mb(px(6.))
                        .child(keymap::platform_keys(&h).into_owned())
                });
                let body: AnyElement = match (&e.image_path, &e.content) {
                    (Some(path), _) if e.kind == "image" => img(PathBuf::from(path))
                        .max_w_full()
                        .object_fit(ObjectFit::Contain)
                        .into_any_element(),
                    (_, Some(text)) => match preview::classify(e, text) {
                        preview::Kind::Plain => div()
                            .whitespace_normal()
                            .child(clip_text(text))
                            .into_any_element(),
                        kind => TextView::markdown(
                            // The TextView keeps its first source per id, so a fetch that
                            // swapped images in needs a new one.
                            ElementId::NamedInteger(
                                format!(
                                    "preview-md-{}",
                                    if fetched.is_some() { self.fetch_seq } else { 0 }
                                )
                                .into(),
                                e.id as u64,
                            ),
                            preview::markdown_source(&kind, text, &|url| {
                                fetched.and_then(|r| r.path_for(url)).map(String::from)
                            }),
                        )
                        // The second guard: only local files ever load, whatever the
                        // Markdown says (`preview::disarm_images` is the first). Images the
                        // daemon fetched are local files too: its cache.
                        .image_source(|uri| match preview::local_image_path(uri) {
                            Some(path) => ImageSource::from(path),
                            None => ImageSource::Custom(Arc::new(|_, _| {
                                Some(Err(ImageCacheError::Asset(
                                    "remote images are not loaded in the preview".into(),
                                )))
                            })),
                        })
                        .selectable(true)
                        .w_full()
                        .into_any_element(),
                    },
                    _ => div()
                        .text_color(sub)
                        .child(e.preview.clone())
                        .into_any_element(),
                };
                div()
                    .flex()
                    .flex_col()
                    .children(annotations)
                    .child(meta)
                    .child(div().h(px(1.)).bg(sub.opacity(0.4)).my(px(8.)))
                    .children(remote_hint)
                    .children(card)
                    .children(media_hint)
                    .children(media_view)
                    .child(body)
            }
            _ => div().text_color(sub).child("nothing selected"),
        };

        div()
            .id("preview")
            .size_full()
            .p(px(t.pad))
            .overflow_y_scroll()
            .track_scroll(&self.preview_scroll)
            .child(content)
    }

    fn render_overlay(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (fg, sub, accent, urgent, bg) = (
            hsla(t.fg),
            hsla(t.subtext),
            hsla(t.accent),
            hsla(t.urgent),
            hsla(t.bg),
        );
        // Items are clickable: a click selects and accepts, as Enter would.
        let picker = |title: String, items: Vec<String>, sel: usize| {
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_color(accent)
                        .font_weight(FontWeight::BOLD)
                        .pb(px(6.))
                        .child(title),
                )
                .children(items.into_iter().enumerate().map(|(i, label)| {
                    div()
                        .id(("picker-item", i))
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_color(if i == sel { fg } else { sub })
                        .when(i == sel, |d| d.bg(accent.opacity(0.2)))
                        .hover(|d| d.bg(accent.opacity(0.1)))
                        .on_click(cx.listener(move |this, _, _, cx| this.click_overlay_item(i, cx)))
                        .child(label)
                }))
        };
        if self.overlay == Overlay::Settings {
            return Some(self.render_settings(t).into_any_element());
        }
        if self.overlay == Overlay::Editor {
            return self.render_editor(t).map(IntoElement::into_any_element);
        }
        let inner: AnyElement = match self.overlay {
            Overlay::None | Overlay::Settings | Overlay::Editor => return None,
            Overlay::LlmPrompts
            | Overlay::LlmBackends
            | Overlay::LlmResult
            | Overlay::LlmConfirm => self.render_llm(t, cx)?,
            Overlay::ShellConfirm => {
                let (what, reason) = self
                    .pending_shell
                    .as_ref()
                    .map(|p| {
                        let what = match p.launch {
                            Launch::Pipe => format!("Run  :!{}  on it?", p.cmd),
                            Launch::Term => format!("Run  :term {}  on it?", p.cmd),
                            Launch::Editor { .. } => format!("Open it in {}?", p.cmd),
                        };
                        (what, p.reason.clone())
                    })
                    .unwrap_or_default();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .max_w(px(560.))
                    .child(
                        div()
                            .text_color(urgent)
                            .font_weight(FontWeight::BOLD)
                            .child(format!("This clip {reason}.")),
                    )
                    .child(div().child(what))
                    .child(
                        div()
                            .text_color(sub)
                            .child("y run  ·  any other key cancels"),
                    )
                    .into_any_element()
            }
            Overlay::Actions => picker(
                "Actions  ·  Enter run  ·  Esc".into(),
                self.actions.iter().map(|a| a.label.clone()).collect(),
                self.actions_index,
            )
            .into_any_element(),
            Overlay::PinPicker => picker(
                "Pin  ·  Enter set  ·  Esc".into(),
                PIN_MODES.iter().map(|m| m.to_string()).collect(),
                self.pin_index,
            )
            .into_any_element(),
            Overlay::PinDuration => div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_color(accent)
                        .font_weight(FontWeight::BOLD)
                        .child("Pin until  ·  e.g. 30m 24h 7d 1w"),
                )
                .child(
                    div()
                        .px(px(8.))
                        .py(px(4.))
                        .border_1()
                        .border_color(if parse_duration_secs(&self.duration_buf).is_some() {
                            accent
                        } else {
                            sub
                        })
                        .rounded(px(4.))
                        .child(format!("{}▏", self.duration_buf)),
                )
                .into_any_element(),
            Overlay::BulkConfirm => div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_color(urgent)
                        .font_weight(FontWeight::BOLD)
                        .child(match self.bulk_confirm.len() {
                            1 => "Delete 1 entry?".to_string(),
                            n => format!("Delete {n} entries?"),
                        }),
                )
                .child(
                    div()
                        .text_color(sub)
                        .child("y delete  ·  any other key cancels"),
                )
                .into_any_element(),
            Overlay::AppConfirm => {
                let (app, n) = self.app_confirm.clone().unwrap_or_default();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_color(urgent)
                            .font_weight(FontWeight::BOLD)
                            .child(format!(
                                "Delete all {n} {} from {app}?",
                                if n == 1 { "clip" } else { "clips" }
                            )),
                    )
                    .child(div().text_color(sub).child("Pinned clips are kept."))
                    .child(
                        div()
                            .text_color(sub)
                            .child("y delete  ·  any other key cancels"),
                    )
                    .into_any_element()
            }
        };
        Some(
            div()
                .absolute()
                .inset_0()
                // The scrim takes the mouse: rows under it mustn't be clickable.
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                // a margin round the card, and a ceiling for it: a card taller than the popup
                // (a long backend list) spilled past its edges; now its list scrolls instead
                .p(px(t.pad))
                .bg(bg.opacity(0.4))
                .child(
                    div()
                        .min_w(px(320.))
                        .max_h_full()
                        .flex()
                        .flex_col()
                        .p(px(t.pad))
                        .bg(bg)
                        .border_1()
                        .border_color(accent)
                        .rounded(px(t.radius))
                        .child(inner),
                )
                .into_any_element(),
        )
    }
}

impl Popup {
    /// The settings panel. Docked over the preview pane with no dimming scrim, unlike the
    /// other sub-modes: the list behind it stays visible as the live preview of the edits.
    fn render_settings(&self, t: &Tokens) -> impl IntoElement {
        let (fg, sub, accent, bg, urgent) = (
            hsla(t.fg),
            hsla(t.subtext),
            hsla(t.accent),
            hsla(t.bg),
            hsla(t.urgent),
        );
        let small = px(hint_size(t.font_size));
        let rows = settings::FIELDS.iter().enumerate().map(|(i, f)| {
            let sel = i == self.settings_index;
            let set = f.is_set(&self.gui_config);
            let editing = sel && self.settings_mode == SettingsMode::Edit;
            let value: AnyElement = if editing {
                div()
                    .flex_1()
                    .min_w_0()
                    .border_b_1()
                    .border_color(accent)
                    .child(
                        Input::new(&self.settings_input)
                            .appearance(false)
                            .cleanable(false),
                    )
                    .into_any_element()
            } else {
                let arrows = sel && f.kind() == settings::Kind::Stepped;
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_color(if set { accent } else { fg })
                    .children(f.color(&self.tokens).map(|c| {
                        div()
                            .size(px(12.))
                            .rounded(px(3.))
                            .border_1()
                            .border_color(sub)
                            .bg(hsla(c))
                    }))
                    .min_w_0()
                    .child(div().truncate().child(format!(
                        "{}{}{}",
                        if arrows { "◂ " } else { "" },
                        f.display(&self.gui_config, &self.tokens, &self.config.theme),
                        if arrows { " ▸" } else { "" }
                    )))
                    .into_any_element()
            };
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.))
                .px(px(8.))
                .py(px(2.))
                .rounded(px(4.))
                .when(sel, |d| d.bg(accent.opacity(0.2)))
                .child(
                    div()
                        .flex_none()
                        .text_color(if sel { fg } else { sub })
                        .child(f.label()),
                )
                .child(value)
        });

        let hint = match self.settings_mode {
            SettingsMode::Normal => {
                "j/k move  ·  h/l step  ·  Enter type a value  ·  r reset  ·  :w save  ·  :q close  ·  :set …"
            }
            SettingsMode::Edit => "Enter apply  ·  Esc cancel  ·  empty = inherited",
        };
        // Bottom line, vim style: the command being typed, else the last message.
        let bottom: Option<AnyElement> = if self.cmdline {
            Some(
                div()
                    .text_color(fg)
                    .child(format!(":{}▏", self.command_buf))
                    .into_any_element(),
            )
        } else {
            self.settings_msg.clone().map(|m| {
                let bad = is_error(&m) || m.contains("unsaved");
                div()
                    .text_color(if bad { urgent } else { sub })
                    .child(m)
                    .into_any_element()
            })
        };
        let path = self
            .opts
            .config_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(no config path)".into());

        div()
            .id("settings-panel")
            .absolute()
            .occlude()
            .top(px(t.pad + overlay_top(t.font_size)))
            .bottom(px(t.pad + overlay_bottom(t.font_size)))
            .right(px(t.pad))
            .w(px(440.))
            .flex()
            .flex_col()
            .p(px(t.pad))
            .gap(px(1.))
            .bg(bg.opacity(0.97))
            .border_1()
            .border_color(accent)
            .rounded(px(t.radius))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap(px(12.))
                    .pb(px(6.))
                    .child(
                        div()
                            .flex_none()
                            .text_color(accent)
                            .font_weight(FontWeight::BOLD)
                            // vim's modified flag
                            .child(if self.settings_dirty() {
                                "Settings [+]"
                            } else {
                                "Settings"
                            }),
                    )
                    .child(
                        div()
                            .text_size(small)
                            .text_color(sub)
                            .truncate()
                            .child(path),
                    ),
            )
            .child(
                div()
                    .id("settings-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.settings_scroll)
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .children(rows),
            )
            .child(
                div()
                    .pt(px(6.))
                    .text_size(small)
                    .text_color(sub)
                    .child(hint),
            )
            .child(
                div()
                    .h(px(t.font_size + 6.))
                    .text_size(px(t.font_size))
                    .children(bottom),
            )
    }
}

/// Vim-numbered errors (`E492: …`) and failures read as errors; everything else is info.
fn is_error(msg: &str) -> bool {
    let mut c = msg.chars();
    (c.next() == Some('E') && c.next().is_some_and(|d| d.is_ascii_digit()))
        || msg.contains("error")
        || msg.contains("failed")
        || msg.starts_with("clipborg:")
}

impl Popup {
    /// The `:edit` editor, over the list and preview.
    fn render_editor(&self, t: &Tokens) -> Option<impl IntoElement> {
        let v = self.editor.as_ref()?;
        let (sub, accent, bg) = (hsla(t.subtext), hsla(t.accent), hsla(t.bg));
        let small = px(hint_size(t.font_size));
        Some(
            div()
                .absolute()
                .occlude()
                .top(px(t.pad + overlay_top(t.font_size)))
                .bottom(px(t.pad + overlay_bottom(t.font_size)))
                .left(px(t.pad))
                .right(px(t.pad))
                .flex()
                .flex_col()
                .bg(bg.opacity(0.97))
                .border_1()
                .border_color(accent)
                .rounded(px(t.radius))
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .px(px(t.pad))
                        .py(px(6.))
                        .text_size(small)
                        .border_b_1()
                        .border_color(accent.opacity(0.4))
                        .child(
                            div()
                                .text_color(accent)
                                .font_weight(FontWeight::BOLD)
                                .child(format!("Editing {}", v.title)),
                        )
                        .child(
                            div()
                                .text_color(sub)
                                .child("Ctrl-S save as a new clip  ·  Esc close"),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(gpui_component::input::Editor::new(&v.state).h_full()),
                ),
        )
    }

    /// The `:!` output block, directly above the command line.
    fn render_shell(&self, t: &Tokens) -> Option<impl IntoElement> {
        let view = self.shell.as_ref()?;
        let (fg, sub, accent, urgent) =
            (hsla(t.fg), hsla(t.subtext), hsla(t.accent), hsla(t.urgent));
        let small = px(hint_size(t.font_size));
        let (state, state_color) = match view.outcome.as_ref().map(|o| &o.status) {
            None => ("running…  ^C stop".to_string(), accent),
            Some(shell::Status::Exited(0)) => ("exit 0".to_string(), sub),
            Some(shell::Status::Exited(c)) => (format!("exit {c}"), urgent),
            Some(shell::Status::Signaled) => ("killed by a signal".to_string(), urgent),
            Some(shell::Status::Killed) => ("stopped".to_string(), urgent),
            Some(shell::Status::TimedOut) => (
                format!("timed out after {}s", shell::TIMEOUT.as_secs()),
                urgent,
            ),
            Some(shell::Status::Failed(e)) => (e.clone(), urgent),
        };
        let body = view.outcome.as_ref().map(|o| {
            div()
                .flex()
                .flex_col()
                .children((!o.stdout.is_empty()).then(|| {
                    div()
                        .text_color(fg)
                        .whitespace_normal()
                        .child(o.stdout.clone())
                }))
                .children((!o.stderr.is_empty()).then(|| {
                    div()
                        .text_color(urgent.opacity(0.85))
                        .whitespace_normal()
                        .child(o.stderr.clone())
                }))
                .children(
                    (o.stdout.is_empty() && o.stderr.is_empty())
                        .then(|| div().text_color(sub).child("(no output)")),
                )
                .children(
                    view.note
                        .clone()
                        .map(|n| div().text_color(sub).child(format!("note: {n}"))),
                )
                .children(o.truncated.then(|| {
                    div().text_color(sub).child(format!(
                        "… output capped at {} KiB",
                        shell::OUTPUT_CAP / 1024
                    ))
                }))
        });
        Some(
            div()
                .mt(px(6.))
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(accent.opacity(0.5))
                .pt(px(4.))
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .gap(px(12.))
                        .text_size(small)
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(accent)
                                .child(format!(":!{}", view.cmd)),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .gap(px(12.))
                                .child(div().text_color(state_color).child(state))
                                .child(
                                    div()
                                        .text_color(sub)
                                        .child("^Y copy  ^S save  PgUp/PgDn  Esc discard"),
                                ),
                        ),
                )
                .child(
                    div()
                        .id("shell-output")
                        .max_h(px(260.))
                        .overflow_y_scroll()
                        .track_scroll(&self.shell_scroll)
                        .pt(px(4.))
                        .children(body),
                ),
        )
    }
}

fn clip_text(s: &str) -> String {
    if s.len() <= PREVIEW_MAX_BYTES {
        return s.to_string();
    }
    let mut end = PREVIEW_MAX_BYTES;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n\n… ({} more bytes)", &s[..end], s.len() - end)
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in gpui's own `test` macro.
    use super::{
        ListGate, ListPhase, failure_marks_down, failure_status, fetch_wait, footer_line, hint,
        list_gate, result_count,
    };
    use crate::keymap::Focus;
    use crate::model::Model;
    use clipborg_ipc::{FetchKind, FetchReq, Request};
    use std::time::Duration;

    /// Nothing answered, nothing shown, nothing failed: each test sets what it is about.
    const FRESH: ListPhase = ListPhase {
        answered: false,
        loading_shown: false,
        daemon_down: false,
        list_failed: false,
    };

    #[test]
    fn a_down_daemon_always_gets_its_state() {
        for (answered, shown, failed) in [(false, false, false), (true, true, true)] {
            assert_eq!(
                list_gate(ListPhase {
                    answered,
                    loading_shown: shown,
                    daemon_down: true,
                    list_failed: failed,
                }),
                ListGate::EmptyState
            );
        }
    }

    #[test]
    fn before_the_first_answer_blank_then_loading() {
        assert_eq!(list_gate(FRESH), ListGate::List);
        assert_eq!(
            list_gate(ListPhase {
                loading_shown: true,
                ..FRESH
            }),
            ListGate::Loading
        );
    }

    /// An error reply from a running daemon already says what went wrong in the status
    /// line; "Nothing copied yet" under it would claim the history is empty.
    #[test]
    fn a_daemon_error_reply_shows_no_empty_state() {
        let answered = ListPhase {
            answered: true,
            loading_shown: true,
            ..FRESH
        };
        assert_eq!(
            list_gate(ListPhase {
                list_failed: true,
                ..answered
            }),
            ListGate::List
        );
        assert_eq!(list_gate(answered), ListGate::EmptyState);
    }

    /// While the list says "clipborg daemon not running", a list query's raw connect error is
    /// not repeated in the status line; any other failure still is.
    #[test]
    fn a_down_daemon_is_said_once() {
        assert_eq!(failure_status(true, true, true, "connect".into()), None);
        assert_eq!(
            failure_status(false, true, true, "connect".into()).as_deref(),
            Some("connect")
        );
        assert_eq!(
            failure_status(true, false, true, "bad request".into()).as_deref(),
            Some("bad request")
        );
    }

    /// An action the user asked for (pin, a prompt fetch, save-as-clip) never fails silently:
    /// its connect error shows even while the daemon is already marked down.
    #[test]
    fn a_failed_action_still_says_so_while_the_daemon_is_down() {
        assert_eq!(
            failure_status(true, true, false, "connect".into()).as_deref(),
            Some("connect")
        );
    }

    /// A query sent while the daemon was down can fail after a newer one got through: that
    /// late failure must not put "daemon not running" back over the newer answer.
    /// The header's count is of a live answer: none while the daemon is down.
    #[test]
    fn no_result_count_while_the_daemon_is_down() {
        assert_eq!(result_count(100, false), "100 results");
        assert_eq!(result_count(1, false), "1 result");
        assert_eq!(result_count(100, true), "");
    }

    #[test]
    fn only_the_latest_query_failure_marks_the_daemon_down() {
        assert!(failure_marks_down(true, Some(4), 4));
        assert!(!failure_marks_down(true, Some(3), 4));
        // a live daemon's error reply never does
        assert!(!failure_marks_down(false, Some(4), 4));
        // a request with no sequence (an action, a get) still does
        assert!(failure_marks_down(true, None, 4));
        assert!(!failure_marks_down(false, None, 4));
    }

    /// The keys live in the footer, which a search never hides. The default mode's keys
    /// must include the ones the old placeholder cut off (`Alt+P pin` was never visible).
    #[test]
    fn the_footer_carries_every_key_the_placeholder_used_to() {
        let (title, keys) = hint(&Model::new(), false);
        assert_eq!(title, "Search");
        for k in [
            "Enter copies",
            "Alt+P pin",
            "Ctrl+A actions",
            "Ctrl+L llm",
            "Ctrl+D delete",
            "Ctrl+T tree",
            "Ctrl+, settings",
        ] {
            assert!(keys.contains(k), "{k} missing from {keys:?}");
        }
        let line = footer_line(Focus::Filter, None, keys);
        assert!(
            line.starts_with("filter  ·  Enter copies  ·  Alt+P pin"),
            "{line}"
        );
        // the pane's own navigation comes last, so a narrow footer cuts it first
        assert!(line.ends_with("Tab: list"), "{line}");
    }

    #[test]
    fn the_player_state_sits_right_after_the_pane() {
        let line = footer_line(
            Focus::Preview,
            Some("▶ playing · Ctrl+Space pause"),
            "Enter copies",
        );
        assert!(
            line.starts_with("preview  ·  ▶ playing · Ctrl+Space pause  ·  Enter copies"),
            "{line}"
        );
    }

    /// The 5 s that every other request gets is what made slow media fetches fail with
    /// "Resource temporarily unavailable (os error 11)".
    #[test]
    fn fetches_outwait_the_daemons_own_limits() {
        let req = |kind| {
            Request::Fetch(FetchReq {
                id: Some(1),
                kind,
                urls: Vec::new(),
                viewport: None,
            })
        };
        assert!(fetch_wait(&req(FetchKind::Media)) > Duration::from_secs(1800));
        assert!(fetch_wait(&req(FetchKind::PageThumb)) > Duration::from_secs(120));
        assert!(fetch_wait(&req(FetchKind::Image)) > Duration::from_secs(120));
    }
}
