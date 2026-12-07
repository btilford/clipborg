use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::io::Stdout;
use std::path::PathBuf;
use std::time::Duration;

use ratatui_image::StatefulImage;

use crate::actions::Action;
use crate::config::Config;
use crate::db::{self, DeleteFilter, Entry, ListFilter, PinMode};
use crate::highlight::Highlighter;
use crate::imagepreview::{self, ImagePreview, Preview};
mod appicon;

use crate::theme::Theme;
use crate::{copyback, editing};
use appicon::IconMap;

/// Wordmark for the list title and the help header. Once there's an app icon, it goes
/// immediately left of this (a Nerd Font glyph plus a space) — every site that brands
/// the UI renders `BRAND`, so prefixing it here covers all of them.
const BRAND: &str = "clipborg";

enum Mode {
    Normal,
    /// One-shot `z`-prefix chord (vim-style): next key resolves to za/zR/zM, else cancels.
    PendingZ,
    Search(String),
    Filter(String),
    /// Typing a duration (e.g. "24h") to apply as a manual `until` pin on `id`.
    PinDuration {
        id: i64,
        buf: String,
    },
    ConfirmDelete {
        ids: Vec<i64>,
        label: String,
    },
    /// "This clip looks like a credential — send it to <backend>?" before an llm run
    /// whose backend isn't provably local (see `crate::llm::send_needs_confirm`).
    /// Only `y` sends; every other key cancels, as with the GUIs' shell confirm. The
    /// run's inputs wait here and go back through `start_llm_run` on `y`.
    ConfirmLlmSend {
        run: LlmRunRequest,
        /// The status-line question, built once: rule and backend cue.
        question: String,
    },
    /// Stronger confirmation for "delete everything matching the current filter":
    /// requires typing the exact count or "yes", not just y/N.
    ConfirmDeleteAll {
        filter: DeleteFilter,
        count: usize,
        typed: String,
    },
    ActionPicker {
        actions: Vec<Action>,
        selected: usize,
    },
    /// Multi-select bulk-delete screen; operates on the same `app.entries`/`app.rows`
    /// as the main list, layering a selection set + its own filter-edit sub-state.
    BulkDelete,
    /// Live Neovim register browser (`R`) — separate from clipboard history entirely,
    /// queried fresh from a running nvim instance's RPC socket each time it's opened.
    Registers {
        entries: Vec<(String, String)>,
        selected: usize,
    },
    /// LLM prompt picker (`i`), filtered to prompts matching the entry's category. Each prompt
    /// carries its availability: `None` is runnable, `Some` is greyed with a reason (a config
    /// mistake — an api prompt with no provider, a harness prompt with no harness).
    LlmPicker {
        prompts: Vec<(crate::llm::Prompt, Option<crate::llm::Unavailable>)>,
        selected: usize,
        /// Why the last Enter/e/t/T was refused (a greyed prompt). Shown in the status line
        /// in place of the pick hint; cleared when the selection moves.
        notice: Option<String>,
    },
    /// Per-invocation backend override (`h` from `LlmPicker`): every harness and
    /// every provider/model pair, with the prompt's resolved default marked, so
    /// one run can go somewhere else without editing config.
    LlmBackendPicker {
        prompt: crate::llm::Prompt,
        choices: Vec<crate::llm::BackendRef>,
        selected: usize,
        force_edit: bool,
        requested: Option<crate::llm::LlmMode>,
        /// The choice this prompt would have used on its own, by `key()`.
        default_key: String,
    },
    /// Shown after an edit-before-send hop (explicit `e` or a pinned
    /// `edit_before_send` prompt) instead of dispatching immediately — the
    /// point of editing is often to change what you're about to run.
    /// `options` is pre-filtered to the prompt's pinned mode when it has one.
    LlmDispatch {
        prompt: crate::llm::Prompt,
        harness: crate::llm::Harness,
        composed: String,
        options: Vec<crate::llm::LlmMode>,
        selected: usize,
    },
    /// A prompt run: in flight and finished are one mode, because the only
    /// difference between them was ever whether more text is still coming.
    /// `stream` is `Some` while it is; when it clears this is the result
    /// dialog, and `c` / `i` / `Esc` mean what they always meant.
    ///
    /// The worker never touches the db (`rusqlite::Connection` isn't `Sync`) —
    /// the 250ms tick drains `stream` on this thread and routes the output.
    /// `inserted` is set once, by an `insert_result = true` auto-insert or by
    /// `i`, and then guards against a duplicate insert.
    LlmRun {
        title: String,
        /// Everything received so far — rendered as it arrives, not at the end.
        buf: String,
        stream: Option<LlmStream>,
        scroll: u16,
        started: std::time::Instant,
        /// Effective routing flags (per-prompt override or `[llm]` default),
        /// resolved at launch — the prompt itself isn't kept around.
        insert_result: bool,
        copy_result: bool,
        inserted: Option<i64>,
        copied: bool,
        /// The run ended with this error. Shown inside the dialog, in `urgent`, and the
        /// title says the run failed rather than "not inserted".
        failed: Option<String>,
    },
    /// `?` — the keymap plus the parts that aren't guessable from it (llm modes,
    /// content types, where the db lives).
    Help {
        scroll: u16,
    },
}

/// The live half of an `LlmRun`. Both backends produce this: a harness sends one
/// `Text` at the end, an api provider sends one per token.
pub struct LlmStream {
    rx: std::sync::mpsc::Receiver<crate::llm::api::Delta>,
    /// Setting this kills a harness child within ~50ms, and ends an api stream
    /// at the next line — the same `Esc` for both.
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum View {
    /// Everything, flat, sorted by recency (default).
    Flat,
    /// Grouped, drill-down with fold state. What it groups *by* depends on the tab —
    /// see `Grouping`.
    Tree,
}

/// How the list is actually grouped, once the tab has had its say. `View` is what the user
/// toggles with `t`; this is what `build_rows` needs.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Grouping {
    /// Flat list of items, no headers.
    Flat,
    /// app -> window -> item.
    AppWindow,
    /// site -> item. Only the url tab.
    Host,
}

// The tab bar used to be a `const TABS` here, hand-mirrored by a copy of the same array in the
// quickshell QML — with a comment asking the two to stay in sync. They didn't: the QML had
// grown a registers tab this never learned about. It is now `[[tui.tabs]]`, resolved by
// `Config::tabs()`, and the dialog draws its own bar from its own QML, because presentation is
// each front-end's business. What the two share is `[features]`, the capabilities.
//
// The set is still fixed at startup rather than derived from what's in the db, so the bar
// doesn't reshuffle as entries come and go.

/// Which pane has keyboard focus. `Tab` toggles; the list pane owns j/k/h/l navigation as
/// before, the detail pane repurposes j/k/Up/Down plus vim-style paging (Ctrl-d/u half page,
/// Ctrl-f/b and PageDown/PageUp full page, g/G top/bottom) to scroll instead. List-mutating
/// keys (d/D/e/p/s/u/a) only fire with list focus.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Pane {
    List,
    Detail,
}

#[derive(Default)]
struct TreeState {
    /// Collapsed node keys: `display_app_class` for an app node,
    /// `display_app_class\0display_window_title` for a window node.
    collapsed: HashSet<String>,
}

/// Which text field bulk-delete mode is currently editing, if any. Bulk mode narrows the
/// same `app.filter` the main list uses, so both a token filter and a full-text search are
/// available here.
#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum BulkInput {
    #[default]
    None,
    Filter,
    Search,
}

#[derive(Default)]
struct BulkDeleteState {
    selected: HashSet<i64>,
    filter_buf: String,
    search_buf: String,
    editing: BulkInput,
}

/// A navigable line in the list pane. In `View::Flat` this is always `Item`; in
/// `View::Tree` headers are real rows too so hjkl can move onto/through them.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    AppHeader {
        key: String,
        label: String,
        collapsed: bool,
        /// Entries under this app, counted from `entries` rather than emitted rows so a
        /// collapsed node still reports what it holds.
        count: usize,
    },
    WindowHeader {
        key: String,
        label: String,
        collapsed: bool,
        count: usize,
    },
    /// A single-level group header, used by `Grouping::Host`. Distinct from `AppHeader`
    /// because that one looks its label up in the app-glyph table, which would hand back a
    /// generic window glyph for a hostname and imply we know an app we don't.
    GroupHeader {
        key: String,
        label: String,
        collapsed: bool,
        count: usize,
    },
    /// Index into `App.entries`.
    Item(usize),
}

/// Detail-pane preview render, cached per selected entry (rebuilding markdown/syntax/image
/// previews every frame would be wasted work — `run_app`'s loop polls every 250ms).
enum PreviewCache {
    Markdown(ratatui::text::Text<'static>),
    Highlighted(Vec<Line<'static>>),
    /// On-disk path of an image entry. The decoded/encoded image itself lives in
    /// `App::image_preview`, which loads it off-thread and caches it across selections.
    Image(String),
    /// Entry is an image but has no usable path — fall back to the `[path]` text.
    ImageFailed,
    /// Entry references a single file on disk (a `files`/`file-path` entry) whose content
    /// could not be read for preview — fall back to the plain path text.
    FileUnreadable(String),
    /// Any other text entry: its content line by line, unstyled.
    Plain(Vec<Line<'static>>),
}

struct App {
    entries: Vec<Entry>,
    rows: Vec<Row>,
    cursor: usize,
    mode: Mode,
    view: View,
    /// The tab bar, resolved from `[[tui.tabs]]` at startup. Never empty.
    tabs: Vec<crate::config::ResolvedTab>,
    /// Index into `tabs`.
    tab: usize,
    tree: TreeState,
    bulk: BulkDeleteState,
    filter: ListFilter,
    status: String,
    /// `status` is an error: drawn in `urgent`, and cleared by the next key (the TUI's
    /// `status_sticky`; other statuses stay until replaced).
    status_error: bool,
    all_actions: Vec<Action>,
    llm: crate::llm::LlmConfig,
    features: crate::config::Features,
    /// Builtin app glyphs with `[tui.icons]` merged over them. Built once — consulted
    /// per row, per frame.
    icons: IconMap,
    /// Configured terminal for `Terminal`-mode actions; `None` = `$TERMINAL`/ghostty.
    terminal: Option<String>,
    focus: Pane,
    detail_scroll: u16,
    /// Inner height of the detail pane, refreshed every draw. Drives page sizes for
    /// Ctrl-d/u/f/b; one frame stale after a resize, self-healing on the next draw.
    detail_view_height: u16,
    /// Rendered (wrapped) line count minus viewport height — the largest useful scroll
    /// offset. Refreshed every draw; zero for image/empty previews so paging is a no-op.
    detail_max_scroll: u16,
    theme: Theme,
    highlighter: Highlighter,
    image_preview: ImagePreview,
    /// clipborg's icon for the tab row; `None` without a graphics protocol or when
    /// `[tui] brand_icon = false`.
    brand_icon: Option<ratatui_image::protocol::StatefulProtocol>,
    /// (entry id, cached render) — `None` or a mismatched id means "needs rebuilding".
    preview: Option<(i64, PreviewCache)>,
}

/// Pure over `entries` (`db::list` hands them back already grouped contiguously), so it can
/// be unit-tested without an `App`.
fn build_rows(entries: &[Entry], grouping: Grouping, tree: &TreeState) -> Vec<Row> {
    match grouping {
        Grouping::Flat => (0..entries.len()).map(Row::Item).collect(),
        Grouping::Host => build_host_rows(entries, tree),
        Grouping::AppWindow => build_app_rows(entries, tree),
    }
}

/// Site header -> url items. One level, so no `WindowHeader` equivalent.
fn build_host_rows(entries: &[Entry], tree: &TreeState) -> Vec<Row> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for e in entries {
        *counts.entry(host_label(e)).or_default() += 1;
    }

    let mut rows = Vec::with_capacity(entries.len());
    let mut prev: Option<String> = None;
    for (i, e) in entries.iter().enumerate() {
        let host = host_label(e);
        let key = host_key(&host);
        if prev.as_deref() != Some(host.as_str()) {
            rows.push(Row::GroupHeader {
                collapsed: tree.collapsed.contains(&key),
                count: counts.get(&host).copied().unwrap_or(0),
                label: host.clone(),
                key: key.clone(),
            });
            prev = Some(host);
        }
        if !tree.collapsed.contains(&key) {
            rows.push(Row::Item(i));
        }
    }
    rows
}

fn build_app_rows(entries: &[Entry], tree: &TreeState) -> Vec<Row> {
    // Count first: a collapsed node emits no item rows, but its header still has to say how
    // many entries are hiding under it.
    let mut counts: HashMap<String, usize> = HashMap::new();
    for e in entries {
        let app = display_app_class(e);
        let win = display_window_title(e);
        *counts.entry(window_key(&app, &win)).or_default() += 1;
        *counts.entry(app).or_default() += 1;
    }

    // `db::list` groups by the *stored* app and title, but headers are by the displayed ones:
    // an empty `app_class` is "nvim" for a yank and "(unknown app)" otherwise, and those
    // arrive interleaved. Walked in SQL order, "(unknown app)" split around an nvim group into
    // two headers, each claiming the whole count. So order by first appearance of the
    // displayed app, then of its window, keeping SQL order within a window.
    let keys: Vec<(String, String)> = entries
        .iter()
        .map(|e| (display_app_class(e), display_window_title(e)))
        .collect();
    let mut app_rank: HashMap<&str, usize> = HashMap::new();
    let mut win_rank: HashMap<(&str, &str), usize> = HashMap::new();
    for (app, win) in &keys {
        let next = app_rank.len();
        app_rank.entry(app).or_insert(next);
        let next = win_rank.len();
        win_rank.entry((app, win)).or_insert(next);
    }
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|&i| {
        let (app, win) = &keys[i];
        (
            app_rank[app.as_str()],
            win_rank[&(app.as_str(), win.as_str())],
            i,
        )
    });

    let mut rows = Vec::with_capacity(entries.len());
    let mut prev_app: Option<String> = None;
    let mut prev_win: Option<String> = None;
    for i in order {
        let (app, win) = keys[i].clone();
        if prev_app.as_deref() != Some(app.as_str()) {
            let collapsed = tree.collapsed.contains(&app);
            rows.push(Row::AppHeader {
                key: app.clone(),
                label: app.clone(),
                collapsed,
                count: counts.get(&app).copied().unwrap_or(0),
            });
            prev_app = Some(app.clone());
            prev_win = None;
        }
        if tree.collapsed.contains(&app) {
            continue;
        }
        let wkey = window_key(&app, &win);
        if prev_win.as_deref() != Some(win.as_str()) {
            let collapsed = tree.collapsed.contains(&wkey);
            rows.push(Row::WindowHeader {
                key: wkey.clone(),
                label: win.clone(),
                collapsed,
                count: counts.get(&wkey).copied().unwrap_or(0),
            });
            prev_win = Some(win.clone());
        }
        if !tree.collapsed.contains(&wkey) {
            rows.push(Row::Item(i));
        }
    }
    rows
}

fn window_key(app_class: &str, window_title: &str) -> String {
    format!("{app_class}\u{0}{window_title}")
}

/// Key of the header an entry's item row sits directly under (`h` jumps to it).
fn parent_key(e: &Entry, grouping: Grouping) -> String {
    match grouping {
        Grouping::Host => host_key(&host_label(e)),
        _ => window_key(&display_app_class(e), &display_window_title(e)),
    }
}

/// Key of the top-level node an entry sits under (`zM` folds it).
fn top_level_key(e: &Entry, grouping: Grouping) -> String {
    match grouping {
        Grouping::Host => host_key(&host_label(e)),
        _ => display_app_class(e),
    }
}

/// Fold keys for host groups live in the same `TreeState::collapsed` set as app/window keys,
/// so they're namespaced — otherwise a site called `zed` would fold the editor's group.
fn host_key(host: &str) -> String {
    format!("host\u{0}{host}")
}

/// The stored preview always holds the head of the url (120 chars, and the host comes
/// first), so the host is recoverable without the full content — which matters, because
/// `db::list` payloads over IPC don't carry content at all.
fn host_label(e: &Entry) -> String {
    crate::categorize::host_of(&e.preview).unwrap_or_else(|| NO_HOST.to_string())
}

const NO_HOST: &str = "(no site)";

/// nvim yanks never populate `app_class`/`window_title` (there's no window to report — the
/// hook runs headless via `clipborg insert`). Fill in something more useful than
/// "(unknown app)" for grouping/display: "nvim" as the app, the yanked file's basename as
/// the title.
fn display_app_class(e: &Entry) -> String {
    if e.app_class.is_empty() {
        if e.source == "nvim" {
            "nvim".to_string()
        } else {
            UNKNOWN_APP.to_string()
        }
    } else {
        e.app_class.clone()
    }
}

/// Stand-in shown when an entry has no `app_class` at all. It is a *display* label, not an
/// app id — don't feed it to `appicon::app_glyph`, which would hand back the generic
/// window glyph and imply we know an app we don't.
const UNKNOWN_APP: &str = "(unknown app)";

fn display_window_title(e: &Entry) -> String {
    if e.window_title.is_empty() {
        if e.source == "nvim" {
            e.file_path
                .as_deref()
                .and_then(|p| p.rsplit('/').next())
                .filter(|s| !s.is_empty())
                .unwrap_or("(no file)")
                .to_string()
        } else {
            "(no title)".to_string()
        }
    } else {
        e.window_title.clone()
    }
}

impl App {
    /// An error for the status line: `urgent`, and gone at the next key.
    fn set_error(&mut self, msg: String) {
        self.status = msg;
        self.status_error = true;
    }

    /// `Config::tabs()` guarantees a non-empty bar and `switch_tab` clamps the index, so the
    /// current tab always exists.
    fn tab(&self) -> &crate::config::ResolvedTab {
        &self.tabs[self.tab]
    }

    fn grouping(&self) -> Grouping {
        match self.view {
            View::Flat => Grouping::Flat,
            View::Tree if self.tab().by_host => Grouping::Host,
            View::Tree => Grouping::AppWindow,
        }
    }

    /// The `group_by` the current view+tab needs. `db::list` returns rows already grouped
    /// contiguously, so this has to be in sync with `grouping()` or `build_rows` emits a
    /// header every time the key changes — which, on unsorted rows, is most of them.
    fn group_by(&self) -> Option<String> {
        match self.grouping() {
            Grouping::Flat => None,
            Grouping::AppWindow => Some("app".into()),
            Grouping::Host => Some("host".into()),
        }
    }

    /// Move to `tab`, resetting the category filter to that tab's. An explicit `cat:` token
    /// typed into `f` still wins — until the tab changes, which is the point at which the
    /// user has said what they want to see.
    fn switch_tab(&mut self, tab: usize, conn: &Connection) -> Result<()> {
        self.tab = tab.min(self.tabs.len() - 1);
        let cats = self.tab().categories.clone();
        self.filter.category = (!cats.is_empty()).then_some(cats);
        self.filter.group_by = self.group_by();
        self.cursor = 0;
        self.reload(conn)?;
        self.status = format!(
            "{} ({})",
            self.tab().label,
            entries_count(self.entries.len())
        );
        Ok(())
    }

    fn selected_entry(&self) -> Option<&Entry> {
        match self.rows.get(self.cursor) {
            Some(Row::Item(i)) => self.entries.get(*i),
            _ => None,
        }
    }

    /// Rebuilds the detail-pane preview cache if the selection changed since last frame.
    fn ensure_preview(&mut self) {
        let Some(e) = self.selected_entry() else {
            self.preview = None;
            return;
        };
        let id = e.id;
        if matches!(&self.preview, Some((cached_id, _)) if *cached_id == id) {
            return;
        }
        let is_image = e.kind == "image";
        let is_md = is_markdown(e);
        let is_code = e.category == "code";
        let filetype = e.filetype.clone();
        let image_path = e.image_path.clone();
        let file_ref = resolve_single_file_path(e);
        let full_content = e.content.clone().unwrap_or_else(|| e.preview.clone());
        let (content, truncated) = truncate_for_preview(&full_content, PREVIEW_MAX_BYTES);

        let cache = if is_image {
            match image_path {
                Some(path) => PreviewCache::Image(path),
                None => PreviewCache::ImageFailed,
            }
        } else if let Some(path) = file_ref {
            self.build_file_preview(&path)
        } else if is_md {
            let mut text = owned_text(tui_markdown::from_str(content));
            if truncated {
                text.lines
                    .push(truncated_notice(content.len(), full_content.len()));
            }
            PreviewCache::Markdown(text)
        } else if is_code {
            let mut lines = self.highlighter.highlight(content, filetype.as_deref());
            if truncated {
                lines.push(truncated_notice(content.len(), full_content.len()));
            }
            PreviewCache::Highlighted(lines)
        } else {
            let mut lines: Vec<Line<'static>> =
                content.lines().map(|l| Line::from(l.to_string())).collect();
            if truncated {
                lines.push(truncated_notice(content.len(), full_content.len()));
            }
            PreviewCache::Plain(lines)
        };
        self.preview = Some((id, cache));
        self.detail_scroll = 0;
    }

    /// Reads a resolved on-disk path (from a `files`/`file-path` clipboard entry) and
    /// renders it the same way a native text/image entry would — an image path gets
    /// `ratatui-image`, everything else gets read as text and highlighted by extension.
    fn build_file_preview(&self, path: &std::path::Path) -> PreviewCache {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase());
        if ext.as_deref().is_some_and(crate::categorize::is_image_ext) {
            return match path.to_str() {
                Some(p) => PreviewCache::Image(p.to_string()),
                None => PreviewCache::ImageFailed,
            };
        }
        match read_file_head(path, PREVIEW_MAX_BYTES) {
            Ok((head, truncated, total)) => {
                let total = usize::try_from(total).unwrap_or(usize::MAX);
                let content = if truncated { whole_lines(&head) } else { &head };
                if matches!(ext.as_deref(), Some("md" | "markdown")) {
                    let mut text = owned_text(tui_markdown::from_str(content));
                    if truncated {
                        text.lines.push(truncated_notice(content.len(), total));
                    }
                    PreviewCache::Markdown(text)
                } else {
                    let mut lines = self.highlighter.highlight(content, ext.as_deref());
                    if truncated {
                        lines.push(truncated_notice(content.len(), total));
                    }
                    PreviewCache::Highlighted(lines)
                }
            }
            Err(err) => PreviewCache::FileUnreadable(err.to_string()),
        }
    }

    fn reload(&mut self, conn: &Connection) -> Result<()> {
        let keep = self.selected_entry().map(|e| e.id);
        self.entries = db::list(conn, &self.filter)?;
        self.rebuild_rows();
        // an edit can reorder the list; follow the entry rather than the row index
        if let Some(id) = keep {
            let pos = self.rows.iter().position(
                |r| matches!(r, Row::Item(i) if self.entries.get(*i).is_some_and(|e| e.id == id)),
            );
            if let Some(pos) = pos {
                self.cursor = pos;
            }
        }
        Ok(())
    }

    fn rebuild_rows(&mut self) {
        self.rows = build_rows(&self.entries, self.grouping(), &self.tree);
        if self.cursor >= self.rows.len() {
            self.cursor = self.rows.len().saturating_sub(1);
        }
    }

    fn move_cursor(&mut self, delta: i32) {
        if self.rows.is_empty() {
            return;
        }
        let cur = self.cursor as i32;
        let next = (cur + delta).clamp(0, self.rows.len() as i32 - 1);
        self.cursor = next as usize;
    }

    /// vim `l` / Right: expand a collapsed node at the cursor, or step into its
    /// first child if already expanded.
    fn expand_or_into(&mut self) {
        if self.grouping() == Grouping::Flat {
            return;
        }
        match self.rows.get(self.cursor) {
            Some(Row::AppHeader {
                key,
                collapsed: true,
                ..
            })
            | Some(Row::WindowHeader {
                key,
                collapsed: true,
                ..
            })
            | Some(Row::GroupHeader {
                key,
                collapsed: true,
                ..
            }) => {
                let key = key.clone();
                self.tree.collapsed.remove(&key);
                self.rebuild_rows();
            }
            Some(Row::AppHeader { .. })
            | Some(Row::WindowHeader { .. })
            | Some(Row::GroupHeader { .. }) => self.move_cursor(1),
            _ => {}
        }
    }

    /// vim `h` / Left: collapse an expanded node at the cursor, or jump up to
    /// its parent header (an item goes to its window; a collapsed/window header
    /// goes to its app).
    fn collapse_or_up(&mut self) {
        if self.grouping() == Grouping::Flat {
            return;
        }
        match self.rows.get(self.cursor) {
            Some(Row::AppHeader {
                key,
                collapsed: false,
                ..
            })
            | Some(Row::WindowHeader {
                key,
                collapsed: false,
                ..
            })
            | Some(Row::GroupHeader {
                key,
                collapsed: false,
                ..
            }) => {
                let key = key.clone();
                self.tree.collapsed.insert(key);
                self.rebuild_rows();
            }
            Some(Row::WindowHeader { key, .. }) => {
                // already collapsed: jump to parent app header
                if let Some(app) = key.split('\u{0}').next() {
                    if let Some(pos) = self
                        .rows
                        .iter()
                        .position(|r| matches!(r, Row::AppHeader { key, .. } if key == app))
                    {
                        self.cursor = pos;
                    }
                }
            }
            Some(Row::Item(i)) => {
                let e = &self.entries[*i];
                // Jump to the header this item sits under, whichever kind that is.
                let parent = parent_key(e, self.grouping());
                if let Some(pos) = self.rows.iter().position(|r| {
                    matches!(r, Row::WindowHeader { key, .. } | Row::GroupHeader { key, .. } if *key == parent)
                }) {
                    self.cursor = pos;
                }
            }
            _ => {}
        }
    }

    /// vim `za`: toggle the fold at the cursor (no-op on item rows).
    fn toggle_fold(&mut self) {
        if self.grouping() == Grouping::Flat {
            return;
        }
        let key = match self.rows.get(self.cursor) {
            Some(Row::AppHeader { key, .. })
            | Some(Row::WindowHeader { key, .. })
            | Some(Row::GroupHeader { key, .. }) => Some(key.clone()),
            _ => None,
        };
        if let Some(key) = key {
            if !self.tree.collapsed.remove(&key) {
                self.tree.collapsed.insert(key);
            }
            self.rebuild_rows();
        }
    }

    /// vim `zR`: open all folds.
    fn expand_all(&mut self) {
        self.tree.collapsed.clear();
        self.rebuild_rows();
    }

    /// vim `zM`: close all folds (collapses at the top level; anything under a collapsed
    /// node is already hidden by `rebuild_rows`).
    fn collapse_all(&mut self) {
        self.tree.collapsed.clear();
        let grouping = self.grouping();
        let keys: Vec<String> = self
            .entries
            .iter()
            .map(|e| top_level_key(e, grouping))
            .collect();
        self.tree.collapsed.extend(keys);
        self.rebuild_rows();
    }

    fn toggle_view(&mut self) {
        self.view = match self.view {
            View::Flat => View::Tree,
            View::Tree => View::Flat,
        };
        self.filter.group_by = self.group_by();
    }
}

thread_local! {
    /// Whether *this* thread has the terminal in raw mode + the alternate screen. Per
    /// thread, because the panic hook is process-wide: a worker thread's panic (an image
    /// decode, an llm stream) must not drop the terminal out from under a TUI that is
    /// still running on the main thread.
    static TUI_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Owns the TUI's hold on the terminal: raw mode, the alternate screen, a hidden cursor.
/// Dropping it gives all three back, so every way out of the TUI restores the terminal —
/// an early `?`, a normal quit, and (through the panic hook) a panic. `ratatui::init` is
/// not used: its hook restores on a panic in *any* thread and knows nothing of
/// `with_terminal_suspended`.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<(Self, Terminal<CrosstermBackend<Stdout>>)> {
        install_panic_hook();
        // Armed before the first change, so a failure part-way still undoes the rest.
        TUI_ACTIVE.set(true);
        let guard = TerminalGuard;
        enable_raw_mode()?;
        let mut stdout = std::io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let terminal = Terminal::new(CrosstermBackend::new(stdout))?;
        Ok((guard, terminal))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

/// Best effort: leave raw mode and the alternate screen and show the cursor, if this
/// thread holds the terminal. Errors are ignored — this runs from `Drop` and a panic hook,
/// where there is nobody left to report them to.
fn restore_terminal() {
    if TUI_ACTIVE.replace(false) {
        let _ = disable_raw_mode();
        let _ = execute!(
            std::io::stdout(),
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
    }
}

/// Restore the terminal before the panic message prints, then chain to the previous hook
/// (so the message and any backtrace still appear, on the normal screen). Once per process.
fn install_panic_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal();
            prev(info);
        }));
    });
}

pub fn run(conn: &Connection, config: &Config) -> Result<()> {
    // Ask any `discover = true` provider for its models while the user is still
    // reading the list — the backend picker draws from the cache, so it must
    // never be the thing that waits on a GET.
    {
        let llm = config.llm.clone();
        std::thread::spawn(move || llm.refresh_discovered());
    }

    let result = {
        let (_guard, mut terminal) = TerminalGuard::enter()?;
        run_app(&mut terminal, conn, config)
        // `_guard` drops here: the terminal is restored before an exec or an error report.
    };

    // Foreground llm mode: hand the (already-restored) terminal over to the
    // harness via exec-replace instead of spawning a child — inside a
    // `display-popup` this makes the popup pty *become* the harness, closing
    // when it exits; in a plain terminal the harness simply takes over.
    match result {
        Ok(Some(argv)) => {
            use std::os::unix::process::CommandExt;
            let Some((program, rest)) = argv.split_first() else {
                anyhow::bail!("foreground llm harness has an empty argv");
            };
            let err = std::process::Command::new(program).args(rest).exec();
            Err(err).with_context(|| format!("exec failed for foreground harness {program}"))
        }
        Ok(None) => Ok(()),
        Err(e) => Err(e),
    }
}

impl App {
    /// A fresh picker state from config. `image_preview` is a parameter because
    /// `ImagePreview::new` queries the terminal, which only `run_app` may do.
    fn new(config: &Config, image_preview: ImagePreview) -> App {
        App {
            entries: Vec::new(),
            rows: Vec::new(),
            cursor: 0,
            mode: Mode::Normal,
            view: View::Flat,
            tabs: config.tabs(),
            tab: 0,
            tree: TreeState::default(),
            bulk: BulkDeleteState::default(),
            filter: ListFilter {
                limit: Some(500),
                ..Default::default()
            },
            status: "? for help".into(),
            status_error: false,
            all_actions: config.all_actions(),
            llm: config.llm.clone(),
            features: config.features.clone(),
            icons: IconMap::new(&config.tui.icons),
            terminal: config.terminal.clone(),
            focus: Pane::List,
            detail_scroll: 0,
            detail_view_height: 0,
            detail_max_scroll: 0,
            theme: Theme::load(&config.theme),
            highlighter: Highlighter::load(),
            image_preview,
            brand_icon: None,
            preview: None,
        }
    }
}

fn run_app(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    conn: &Connection,
    config: &Config,
) -> Result<Option<Vec<String>>> {
    let mut app = App::new(config, ImagePreview::new());
    if config.tui.brand_icon {
        app.brand_icon = app.image_preview.brand_icon();
    }
    app.reload(conn)?;

    loop {
        // Output arrives on a channel, not as key events — drain it every tick so the
        // dialog fills in as the answer streams rather than all at once at the end.
        poll_llm_stream(&mut app, conn, config)?;

        app.ensure_preview();
        terminal.draw(|f| draw(f, &mut app))?;

        // While an image decode is outstanding, tick fast so the finished image replaces the
        // "loading…" placeholder promptly instead of waiting out the idle poll. A live llm
        // stream is the same argument: at the idle rate, text would arrive in 250ms lumps.
        let streaming = matches!(
            app.mode,
            Mode::LlmRun {
                stream: Some(_),
                ..
            }
        );
        let timeout = if app.image_preview.is_loading() || streaming {
            Duration::from_millis(20)
        } else {
            Duration::from_millis(250)
        };
        if !event::poll(timeout)? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        // An error status has been seen once the list is back in view and a key comes in.
        // Not from inside a dialog: the key that dismisses the failed llm run is the one
        // that first shows the status underneath it.
        if app.status_error && matches!(app.mode, Mode::Normal) {
            app.status_error = false;
            app.status.clear();
        }

        match &mut app.mode {
            Mode::Normal => match key.code {
                KeyCode::Char('q') => return Ok(None),
                // Esc clears what the user typed (search + filter tokens). The tab is not a
                // typed filter — it's where you are — so it survives, along with its
                // category. Leaving the tab but keeping its rows would be a lie.
                KeyCode::Esc => {
                    let cats = app.tab().categories.clone();
                    app.filter = ListFilter {
                        category: (!cats.is_empty()).then(|| cats.to_string()),
                        group_by: app.filter.group_by.clone(),
                        limit: Some(500),
                        ..Default::default()
                    };
                    app.reload(conn)?;
                    app.status = "search and filters cleared".into();
                }
                KeyCode::Char(']') => {
                    let next = (app.tab + 1) % app.tabs.len();
                    app.switch_tab(next, conn)?;
                }
                KeyCode::Char('[') => {
                    let prev = (app.tab + app.tabs.len() - 1) % app.tabs.len();
                    app.switch_tab(prev, conn)?;
                }
                // 1-8 jump straight to a tab.
                KeyCode::Char(c @ '1'..='9') => {
                    let n = c as usize - '1' as usize;
                    if n < app.tabs.len() {
                        app.switch_tab(n, conn)?;
                    }
                }
                KeyCode::Tab => {
                    app.focus = match app.focus {
                        Pane::List => Pane::Detail,
                        Pane::Detail => Pane::List,
                    };
                }
                // Ctrl paging (detail focus). These arms sit above the plain-char arms so a
                // held Ctrl never falls through to d=delete / u=pin-until / f=filter below;
                // with list focus they deliberately swallow the key instead.
                KeyCode::Char(c @ ('d' | 'u' | 'f' | 'b'))
                    if key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    if app.focus == Pane::Detail {
                        let delta = match c {
                            'd' => app.detail_half_page(),
                            'u' => -app.detail_half_page(),
                            'f' => app.detail_full_page(),
                            _ => -app.detail_full_page(),
                        };
                        app.detail_scroll_by(delta);
                    }
                }
                KeyCode::PageDown if app.focus == Pane::Detail => {
                    app.detail_scroll_by(app.detail_full_page());
                }
                KeyCode::PageUp if app.focus == Pane::Detail => {
                    app.detail_scroll_by(-app.detail_full_page());
                }
                KeyCode::Char('j') | KeyCode::Down => match app.focus {
                    Pane::List => app.move_cursor(1),
                    Pane::Detail => app.detail_scroll_by(1),
                },
                KeyCode::Char('k') | KeyCode::Up => match app.focus {
                    Pane::List => app.move_cursor(-1),
                    Pane::Detail => app.detail_scroll_by(-1),
                },
                KeyCode::Char('h') | KeyCode::Left if app.focus == Pane::List => {
                    app.collapse_or_up();
                }
                KeyCode::Char('l') | KeyCode::Right if app.focus == Pane::List => {
                    app.expand_or_into();
                }
                KeyCode::Char('t') if app.focus == Pane::List => {
                    app.toggle_view();
                    app.reload(conn)?;
                }
                KeyCode::Char('z') if app.focus == Pane::List => app.mode = Mode::PendingZ,
                KeyCode::Char('g') => match app.focus {
                    Pane::List => app.cursor = 0,
                    Pane::Detail => app.detail_scroll = 0,
                },
                KeyCode::Char('G') => match app.focus {
                    Pane::List => {
                        if !app.rows.is_empty() {
                            app.cursor = app.rows.len() - 1;
                        }
                    }
                    Pane::Detail => app.detail_scroll = app.detail_max_scroll,
                },
                KeyCode::Enter => {
                    if let Some(e) = app.selected_entry() {
                        let id = e.id;
                        copyback::copy(e)?;
                        db::touch(conn, id)?;
                        return Ok(None);
                    }
                }
                // p: toggle favorite (forever). s: toggle session pin. u: prompt
                // for an `until` duration. Three simple keys instead of a modal
                // picker, matching the four pin modes without extra ceremony.
                KeyCode::Char('p') | KeyCode::Char('P')
                    if app.focus == Pane::List && !app.features.pinning =>
                {
                    app.status = "pinning is disabled".into();
                }
                KeyCode::Char('p') if app.focus == Pane::List => {
                    if let Some(e) = app.selected_entry() {
                        let id = e.id;
                        let mode = if e.pin_mode == "forever" {
                            PinMode::None
                        } else {
                            PinMode::Forever
                        };
                        db::set_pin_mode(conn, id, mode, None)?;
                        app.status = format!("#{id} pin mode -> {}", mode.as_str());
                        app.reload(conn)?;
                    }
                }
                KeyCode::Char('s') if app.focus == Pane::List => {
                    if let Some(e) = app.selected_entry() {
                        let id = e.id;
                        let mode = if e.pin_mode == "session" {
                            PinMode::None
                        } else {
                            PinMode::Session
                        };
                        db::set_pin_mode(conn, id, mode, None)?;
                        app.status = format!("#{id} pin mode -> {}", mode.as_str());
                        app.reload(conn)?;
                    }
                }
                KeyCode::Char('u') if app.focus == Pane::List => {
                    if let Some(e) = app.selected_entry() {
                        app.mode = Mode::PinDuration {
                            id: e.id,
                            buf: String::new(),
                        };
                    }
                }
                KeyCode::Char('a') if app.focus == Pane::List => {
                    if let Some(e) = app.selected_entry() {
                        let acts: Vec<Action> = crate::actions::applicable(&app.all_actions, e)
                            .into_iter()
                            .cloned()
                            .collect();
                        if acts.is_empty() {
                            app.status = format!("no actions for category {:?}", e.category);
                        } else {
                            app.mode = Mode::ActionPicker {
                                actions: acts,
                                selected: 0,
                            };
                        }
                    }
                }
                KeyCode::Char('i') if app.focus == Pane::List => {
                    if let Some(e) = app.selected_entry() {
                        let prompts: Vec<(crate::llm::Prompt, Option<crate::llm::Unavailable>)> =
                            app.llm
                                .prompts_for(e)
                                .into_iter()
                                .map(|o| (o.prompt.clone(), o.unavailable))
                                .collect();
                        if prompts.is_empty() {
                            app.status = format!(
                                "no llm prompts for category {:?} (add [[llm.prompts]] to config)",
                                e.category
                            );
                        } else {
                            app.mode = Mode::LlmPicker {
                                prompts,
                                selected: 0,
                                notice: None,
                            };
                        }
                    }
                }
                // e: edit the entry's *source* — the file it points at (file-path
                // and files entries, nvim-yank file metadata). Entries with no
                // on-disk source fall back to editing the stored content, which is
                // what E always does.
                KeyCode::Char('e') if app.focus == Pane::List => {
                    let src = app.selected_entry().and_then(|e| {
                        if e.kind == "image" {
                            return None; // don't open image bytes in $EDITOR
                        }
                        crate::actions::entry_path(e).filter(|p| std::path::Path::new(p).exists())
                    });
                    match src {
                        Some(path) => {
                            let res = with_terminal_suspended(terminal, || {
                                editing::open_in_editor(&path)
                            })?;
                            match res {
                                Ok(()) => app.status = format!("edited {path}"),
                                Err(err) => app.status = format!("edit failed: {err:#}"),
                            }
                        }
                        None => edit_entry_content(terminal, &mut app, conn, config)?,
                    }
                }
                KeyCode::Char('E') if app.focus == Pane::List => {
                    edit_entry_content(terminal, &mut app, conn, config)?;
                }
                KeyCode::Char('m') => {
                    edit_entry_meta(terminal, &mut app, conn)?;
                }
                KeyCode::Char('d') if app.focus == Pane::List => {
                    if let Some(e) = app.selected_entry() {
                        app.mode = Mode::ConfirmDelete {
                            ids: vec![e.id],
                            label: format!("delete #{}?", e.id),
                        };
                    }
                }
                KeyCode::Char('D') if app.focus == Pane::List => {
                    app.bulk = BulkDeleteState::default();
                    app.mode = Mode::BulkDelete;
                }
                KeyCode::Char('/') => {
                    app.mode = Mode::Search(app.filter.query.clone().unwrap_or_default());
                }
                KeyCode::Char('f') => {
                    app.mode = Mode::Filter(String::new());
                }
                KeyCode::Char('r') => {
                    app.reload(conn)?;
                    app.status = "reloaded".into();
                }
                KeyCode::Char('R') if !app.features.registers => {
                    app.status = "registers are disabled".into();
                }
                KeyCode::Char('R') => {
                    let entries = crate::registers::query_live_registers_with_timeout();
                    if entries.is_empty() {
                        app.status = "no live nvim registers found (is nvim running?)".into();
                    } else {
                        app.mode = Mode::Registers {
                            entries,
                            selected: 0,
                        };
                    }
                }
                KeyCode::Char('?') => app.mode = Mode::Help { scroll: 0 },
                _ => {}
            },
            Mode::Help { scroll } => match key.code {
                KeyCode::Char('j') | KeyCode::Down => *scroll = scroll.saturating_add(1),
                KeyCode::Char('k') | KeyCode::Up => *scroll = scroll.saturating_sub(1),
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    *scroll = scroll.saturating_add(10)
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    *scroll = scroll.saturating_sub(10)
                }
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') => app.mode = Mode::Normal,
                _ => {}
            },
            Mode::Registers { entries, selected } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => app.mode = Mode::Normal,
                KeyCode::Char('j') | KeyCode::Down => {
                    if *selected + 1 < entries.len() {
                        *selected += 1;
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    *selected = selected.saturating_sub(1);
                }
                KeyCode::Enter => {
                    if let Some((name, content)) = entries.get(*selected) {
                        copyback::copy_text(content)?;
                        app.status = format!("copied register {name:?} to clipboard");
                    }
                    app.mode = Mode::Normal;
                }
                _ => {}
            },
            Mode::PendingZ => {
                match key.code {
                    KeyCode::Char('a') => app.toggle_fold(),
                    KeyCode::Char('R') => app.expand_all(),
                    KeyCode::Char('M') => app.collapse_all(),
                    _ => {}
                }
                app.mode = Mode::Normal;
            }
            Mode::Search(buf) => match key.code {
                KeyCode::Enter => {
                    app.filter.query = if buf.trim().is_empty() {
                        None
                    } else {
                        Some(buf.clone())
                    };
                    app.mode = Mode::Normal;
                    app.reload(conn)?;
                }
                KeyCode::Esc => app.mode = Mode::Normal,
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) => buf.push(c),
                _ => {}
            },
            Mode::Filter(buf) => match key.code {
                KeyCode::Enter => {
                    apply_filter_tokens(
                        &mut app.filter,
                        buf,
                        &app.tabs[app.tab].categories.clone(),
                    );
                    app.mode = Mode::Normal;
                    app.reload(conn)?;
                }
                KeyCode::Esc => app.mode = Mode::Normal,
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if c == 'u' {
                        buf.clear();
                    }
                }
                KeyCode::Char(c) => buf.push(c),
                _ => {}
            },
            Mode::PinDuration { id, buf } => match key.code {
                KeyCode::Enter => {
                    let id = *id;
                    match crate::cli::parse_duration(buf) {
                        Ok(secs) => {
                            db::set_pin_mode(conn, id, PinMode::Until, Some(db::now() + secs))?;
                            app.status = format!("#{id} pinned until +{buf}");
                            app.mode = Mode::Normal;
                            app.reload(conn)?;
                        }
                        Err(e) => app.status = format!("invalid duration: {e:#}"),
                    }
                }
                KeyCode::Esc => app.mode = Mode::Normal,
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) => buf.push(c),
                _ => {}
            },
            Mode::ConfirmDelete { ids, .. } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    let victims: Vec<Entry> = ids
                        .iter()
                        .filter_map(|id| db::get(conn, *id).ok())
                        .collect();
                    let n = victims.len();
                    let images = crate::remote::delete_ids(conn, config, &victims)?;
                    for p in images {
                        let _ = std::fs::remove_file(p);
                    }
                    app.status = format!("deleted {}", entries_count(n));
                    app.mode = Mode::Normal;
                    app.reload(conn)?;
                }
                _ => app.mode = Mode::Normal,
            },
            // Only `y` sends: Enter would be too easy to hit by reflex on a secret.
            Mode::ConfirmLlmSend { .. } => {
                let Mode::ConfirmLlmSend { run, .. } =
                    std::mem::replace(&mut app.mode, Mode::Normal)
                else {
                    unreachable!()
                };
                if key.code == KeyCode::Char('y') {
                    if let Some(argv) = start_llm_run(terminal, &mut app, run, SendConfirm::Given)?
                    {
                        return Ok(Some(argv));
                    }
                } else {
                    app.status = "llm: not sent".into();
                }
            }
            Mode::ConfirmDeleteAll {
                filter,
                count,
                typed,
            } => match key.code {
                KeyCode::Enter => {
                    if typed == &count.to_string() || typed.eq_ignore_ascii_case("yes") {
                        let victims = db::delete_candidates(conn, filter)?;
                        let n = victims.len();
                        let images = crate::remote::delete_ids(conn, config, &victims)?;
                        for p in images {
                            let _ = std::fs::remove_file(p);
                        }
                        app.status = format!("deleted {}", entries_count(n));
                        app.bulk = BulkDeleteState::default();
                        app.mode = Mode::Normal;
                        app.reload(conn)?;
                    } else {
                        app.status = "type the exact count or \"yes\" to confirm".into();
                    }
                }
                KeyCode::Esc => app.mode = Mode::BulkDelete,
                KeyCode::Backspace => {
                    typed.pop();
                }
                KeyCode::Char(c) => typed.push(c),
                _ => {}
            },
            Mode::ActionPicker { actions, selected } => match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    *selected = (*selected + 1).min(actions.len().saturating_sub(1));
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    *selected = selected.saturating_sub(1);
                }
                KeyCode::Enter => {
                    let action = actions[*selected].clone();
                    app.mode = Mode::Normal;
                    let terminal = app.terminal.clone();
                    if let Some(e) = app.selected_entry() {
                        let id = e.id;
                        match crate::actions::run(&action, e, terminal.as_deref()) {
                            Ok(()) => {
                                db::touch(conn, id)?;
                                app.status = format!("ran {}", action.label);
                            }
                            Err(err) => app.status = format!("action failed: {err:#}"),
                        }
                    }
                }
                KeyCode::Esc => app.mode = Mode::Normal,
                _ => {}
            },
            Mode::LlmPicker {
                prompts,
                selected,
                notice,
            } => match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    *selected = (*selected + 1).min(prompts.len().saturating_sub(1));
                    *notice = None;
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    *selected = selected.saturating_sub(1);
                    *notice = None;
                }
                // Enter runs in the prompt's resolved mode; `e` adds an
                // edit-before-send hop; `t` requests an interactive tmux
                // session, `T` a foreground (terminal takeover) run — both
                // refused (not silently downgraded) when the prompt pins a
                // different `mode` in config.
                KeyCode::Enter | KeyCode::Char('e') | KeyCode::Char('t') | KeyCode::Char('T') => {
                    // A greyed prompt can't run — say why and stay in the picker rather than
                    // dispatching a run that would only error.
                    if let Some(reason) = prompts[*selected].1.as_ref().map(|u| u.reason()) {
                        *notice = Some(format!("llm: {reason}"));
                        continue;
                    }
                    let force_edit = matches!(key.code, KeyCode::Char('e'));
                    let requested = match key.code {
                        KeyCode::Char('t') => Some(crate::llm::LlmMode::Tmux),
                        KeyCode::Char('T') => Some(crate::llm::LlmMode::Foreground),
                        _ => None,
                    };
                    let prompt = prompts[*selected].0.clone();
                    app.mode = Mode::Normal;
                    if let Some(req) = requested
                        && app.llm.mode_pinned_against(&prompt, req)
                    {
                        app.status = format!(
                            "llm: prompt '{}' pins a different mode; Enter to run it",
                            prompt.id
                        );
                    } else if let Some(argv) = start_llm_run(
                        terminal,
                        &mut app,
                        LlmRunRequest {
                            prompt,
                            force_edit,
                            requested_mode: requested,
                            harness: None,
                            api: None,
                        },
                        SendConfirm::Ask,
                    )? {
                        return Ok(Some(argv));
                    }
                }
                KeyCode::Char('h') if !app.llm.features.backend_picker => {
                    // the picker stays open and its status line shows `notice`, not `app.status`
                    *notice = Some("llm: the backend picker is disabled".into());
                }
                KeyCode::Char('h') => {
                    let prompt = prompts[*selected].0.clone();
                    let choices = app.llm.backends();
                    let default_key = app.llm.default_backend_key(&prompt);
                    let sel = choices
                        .iter()
                        .position(|c| c.key() == default_key)
                        .unwrap_or(0);
                    app.mode = Mode::LlmBackendPicker {
                        prompt,
                        choices,
                        selected: sel,
                        force_edit: false,
                        requested: None,
                        default_key,
                    };
                }
                KeyCode::Esc => app.mode = Mode::Normal,
                _ => {}
            },
            Mode::LlmBackendPicker {
                choices, selected, ..
            } => match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    *selected = (*selected + 1).min(choices.len().saturating_sub(1));
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    *selected = selected.saturating_sub(1);
                }
                KeyCode::Enter => {
                    let Mode::LlmBackendPicker {
                        prompt,
                        choices,
                        selected,
                        force_edit,
                        requested,
                        ..
                    } = std::mem::replace(&mut app.mode, Mode::Normal)
                    else {
                        unreachable!()
                    };
                    // The override picks the backend for this run only; the prompt's
                    // config is untouched.
                    let key = choices[selected].key();
                    let (harness, api) = match &choices[selected] {
                        crate::llm::BackendRef::Harness { .. } => (Some(key), None),
                        crate::llm::BackendRef::Api { .. } => (None, Some(key)),
                    };
                    if let Some(argv) = start_llm_run(
                        terminal,
                        &mut app,
                        LlmRunRequest {
                            prompt,
                            force_edit,
                            requested_mode: requested,
                            harness,
                            api,
                        },
                        SendConfirm::Ask,
                    )? {
                        return Ok(Some(argv));
                    }
                }
                KeyCode::Esc => app.mode = Mode::Normal,
                _ => {}
            },
            Mode::LlmDispatch {
                options, selected, ..
            } => match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    *selected = (*selected + 1).min(options.len().saturating_sub(1));
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    *selected = selected.saturating_sub(1);
                }
                KeyCode::Enter => {
                    let Mode::LlmDispatch {
                        prompt,
                        harness,
                        composed,
                        options,
                        selected,
                    } = std::mem::replace(&mut app.mode, Mode::Normal)
                    else {
                        unreachable!()
                    };
                    let Some(entry_id) = app.selected_entry().map(|e| e.id) else {
                        continue;
                    };
                    let mode = options[selected];
                    if let Some(argv) = dispatch_llm_run(
                        &mut app,
                        prompt,
                        crate::llm::Backend::Harness(harness),
                        composed,
                        mode,
                        entry_id,
                    )? {
                        return Ok(Some(argv));
                    }
                }
                KeyCode::Esc => app.mode = Mode::Normal,
                _ => {}
            },
            Mode::LlmRun {
                buf,
                stream,
                scroll,
                inserted,
                copied,
                ..
            } => match key.code {
                // While the run is live, Esc cancels it; once it's finished, the
                // same key dismisses the result. `q` quits either way, but a live
                // run gets its cancel flag set first so a harness child isn't
                // orphaned.
                KeyCode::Esc => match stream.take() {
                    Some(s) => {
                        s.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                        app.mode = Mode::Normal;
                        app.status = "llm run cancelled".into();
                    }
                    None => app.mode = Mode::Normal,
                },
                KeyCode::Char('q') => {
                    if let Some(s) = stream {
                        // Give the worker's 50ms poll a beat to kill the child.
                        s.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(120));
                    }
                    return Ok(None);
                }
                KeyCode::Char('j') | KeyCode::Down => *scroll = scroll.saturating_add(1),
                KeyCode::Char('k') | KeyCode::Up => *scroll = scroll.saturating_sub(1),
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    *scroll = scroll.saturating_add(10)
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    *scroll = scroll.saturating_sub(10)
                }
                // Copy and insert are meaningless mid-stream: there's no finished
                // answer yet to copy or to store. Nor after a run that failed with
                // nothing: the dialog is only there to say why.
                KeyCode::Char('c') | KeyCode::Char('y') if stream.is_none() && !buf.is_empty() => {
                    copyback::copy_text(buf)?;
                    *copied = true;
                    app.status = "llm: copied".into();
                    // It replaced a failed run's error: not red any more.
                    app.status_error = false;
                }
                KeyCode::Char('i') if stream.is_none() && !buf.is_empty() => {
                    if inserted.is_none() {
                        match crate::llm::route_result(conn, config, buf, true, false) {
                            Ok(outcome) => {
                                *inserted = outcome.entry_id;
                                app.reload(conn)?;
                            }
                            Err(e) => app.status = format!("llm insert failed: {e:#}"),
                        }
                    }
                }
                _ => {}
            },
            Mode::BulkDelete => match app.bulk.editing {
                BulkInput::Filter => match key.code {
                    KeyCode::Enter => {
                        apply_filter_tokens(
                            &mut app.filter,
                            &app.bulk.filter_buf.clone(),
                            &app.tabs[app.tab].categories.clone(),
                        );
                        app.bulk.editing = BulkInput::None;
                        app.reload(conn)?;
                    }
                    KeyCode::Esc => app.bulk.editing = BulkInput::None,
                    KeyCode::Backspace => {
                        app.bulk.filter_buf.pop();
                    }
                    KeyCode::Char(c) => app.bulk.filter_buf.push(c),
                    _ => {}
                },
                // Narrows the same `app.filter.query` the main list uses, so `d` (selected ids)
                // and `D` (everything matching the filter, via `build_where`) both respect it.
                BulkInput::Search => match key.code {
                    KeyCode::Enter => {
                        app.filter.query = if app.bulk.search_buf.trim().is_empty() {
                            None
                        } else {
                            Some(app.bulk.search_buf.clone())
                        };
                        app.bulk.editing = BulkInput::None;
                        app.reload(conn)?;
                    }
                    KeyCode::Esc => app.bulk.editing = BulkInput::None,
                    KeyCode::Backspace => {
                        app.bulk.search_buf.pop();
                    }
                    KeyCode::Char(c) => app.bulk.search_buf.push(c),
                    _ => {}
                },
                BulkInput::None => match key.code {
                    KeyCode::Esc => {
                        app.bulk = BulkDeleteState::default();
                        app.mode = Mode::Normal;
                    }
                    KeyCode::Char('j') | KeyCode::Down => app.move_cursor(1),
                    KeyCode::Char('k') | KeyCode::Up => app.move_cursor(-1),
                    KeyCode::Char('f') => app.bulk.editing = BulkInput::Filter,
                    KeyCode::Char('/') => {
                        app.bulk.search_buf = app.filter.query.clone().unwrap_or_default();
                        app.bulk.editing = BulkInput::Search;
                    }
                    KeyCode::Char(' ') => {
                        if let Some(e) = app.selected_entry() {
                            let id = e.id;
                            if !app.bulk.selected.remove(&id) {
                                app.bulk.selected.insert(id);
                            }
                        }
                    }
                    KeyCode::Char('a') => {
                        for row in &app.rows {
                            if let Row::Item(i) = row {
                                app.bulk.selected.insert(app.entries[*i].id);
                            }
                        }
                    }
                    KeyCode::Char('A') => app.bulk.selected.clear(),
                    KeyCode::Char('d') | KeyCode::Enter => {
                        if !app.bulk.selected.is_empty() {
                            let ids: Vec<i64> = app.bulk.selected.iter().copied().collect();
                            let label = bulk_delete_label(ids.len());
                            app.mode = Mode::ConfirmDelete { ids, label };
                        }
                    }
                    KeyCode::Char('D') => {
                        let filter = DeleteFilter {
                            list: app.filter.clone(),
                            all: true,
                            ..Default::default()
                        };
                        let count = db::delete_candidates(conn, &filter)?.len();
                        if count == 0 {
                            app.status = "nothing matches current filter".into();
                        } else {
                            app.mode = Mode::ConfirmDeleteAll {
                                filter,
                                count,
                                typed: String::new(),
                            };
                        }
                    }
                    _ => {}
                },
            },
        }
    }
}

/// One-line rendering of everything currently narrowing the list, in the same syntax the user
/// typed it in. `None` when nothing is active — which is exactly when `Esc` has nothing to
/// clear, so callers use it to decide whether to advertise `Esc`. `now` is passed in (rather
/// than read from the clock) to keep this testable.
/// What the user has narrowed the list with, for the title bar — and, by being `Some`, what
/// makes the footer offer `Esc clear`. `tab_categories` is excluded: the tab's own category
/// filter isn't something Esc clears, and reporting it as an active filter would both
/// duplicate the tab bar and promise a clear that doesn't happen.
fn active_filter_summary(f: &ListFilter, now: i64, tab_categories: &str) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(q) = &f.query {
        parts.push(format!("/{q}"));
    }
    if let Some(app) = &f.app {
        parts.push(format!("app:{app}"));
    }
    if let Some(cat) = f.category.as_deref().filter(|c| *c != tab_categories) {
        parts.push(format!("cat:{cat}"));
    }
    if let Some(kind) = &f.kind {
        parts.push(format!("kind:{kind}"));
    }
    if let Some(pin) = &f.pin_mode {
        parts.push(format!("pin:{pin}"));
    }
    if let Some(tag) = &f.tag {
        parts.push(format!("tag:{tag}"));
    }
    if let Some(sub) = &f.subcategory {
        parts.push(format!("sub:{sub}"));
    }
    if let Some(before) = f.expiring_before {
        parts.push(format!("expiring:{}", humanize_secs(before - now)));
    }
    if let Some(secs) = f.older_than_secs {
        parts.push(format!("older:{}", humanize_secs(secs)));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Coarse duration rendering for the filter summary. The point is that the user recognizes
/// their own input, so hours run up to two days before rolling over to days — `expiring:24h`
/// reading back as `1d` is technically right and still looks like something they didn't type.
fn humanize_secs(secs: i64) -> String {
    if secs <= 0 {
        return "now".into();
    }
    match secs {
        s if s < 3600 => format!("{}m", (s + 59) / 60),
        s if s < 172_800 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// Parse space-separated tokens: `app:X`, `cat:X`, `kind:X`,
/// `pin:none|session|until|forever`, `expiring:<duration>` (e.g. `expiring:24h`).
///
/// `tab_categories` is the active tab's category filter, applied when the user didn't type
/// a `cat:` token of their own. Without it, opening the filter prompt on the urls tab and
/// typing `app:firefox` would silently widen the list back out to every category — the
/// filter would have cleared a tab the user never left.
fn apply_filter_tokens(filter: &mut ListFilter, buf: &str, tab_categories: &str) {
    filter.app = None;
    filter.category = None;
    filter.kind = None;
    filter.pin_mode = None;
    filter.expiring_before = None;
    filter.tag = None;
    filter.subcategory = None;
    let mut tags: Vec<String> = Vec::new();
    let mut bad_tag: Option<String> = None;
    for tok in buf.split_whitespace() {
        if let Some(v) = tok.strip_prefix("app:") {
            filter.app = Some(v.to_string());
        } else if let Some(v) = tok.strip_prefix("cat:") {
            filter.category = Some(v.to_string());
        } else if let Some(v) = tok.strip_prefix("kind:") {
            filter.kind = Some(v.to_string());
        } else if let Some(v) = tok.strip_prefix("pin:") {
            filter.pin_mode = Some(v.to_string());
        } else if let Some(v) = tok.strip_prefix("tag:") {
            // same rules as `list --tag a,b`: `#` and case are normalised and several tags
            // are OR'd. An invalid tag is dropped; if none survive the filter matches nothing.
            for part in v.split(',') {
                match clipborg_ipc::meta::normalize_tag(part) {
                    Some(t) if !tags.contains(&t) => tags.push(t),
                    Some(_) => {}
                    None => bad_tag = Some(part.to_string()),
                }
            }
        } else if let Some(v) = tok.strip_prefix("sub:") {
            filter.subcategory = Some(v.to_string());
        } else if let Some(v) = tok.strip_prefix("expiring:") {
            if let Ok(secs) = crate::cli::parse_duration(v) {
                filter.expiring_before = Some(db::now() + secs);
            }
        }
    }
    if !tags.is_empty() {
        filter.tag = Some(tags.join(","));
    } else {
        // db::list turns a tag filter with no valid tag into "matches nothing"
        filter.tag = bad_tag;
    }
    if filter.category.is_none() && !tab_categories.is_empty() {
        filter.category = Some(tab_categories.to_string());
    }
}

/// Hand the terminal to a foreground program (an editor): leave raw mode and the alternate
/// screen, run `f`, then take both back and clear. The terminal is restored on every path
/// out of `f`, its `Err` included, because `f`'s result is returned only after re-entering.
fn with_terminal_suspended<T>(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    f: impl FnOnce() -> T,
) -> Result<T> {
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    // The editor owns the terminal now: a panic in `f` must not "restore" it out from
    // under the editor. Re-armed before re-entering, so a failure part-way is undone.
    TUI_ACTIVE.set(false);
    let out = f();
    TUI_ACTIVE.set(true);
    enable_raw_mode()?;
    execute!(terminal.backend_mut(), EnterAlternateScreen)?;
    terminal.clear()?;
    Ok(out)
}

/// Edit an entry's stored content in `$EDITOR` (temp file + write-back to the
/// db). The `E` binding, and the fallback for `e` when an entry has no on-disk
/// source file.
fn edit_entry_content(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    conn: &Connection,
    config: &Config,
) -> Result<()> {
    let Some(e) = app.selected_entry() else {
        return Ok(());
    };
    if e.kind != "text" && e.kind != "files" {
        app.status = format!("cannot edit {} entries", e.kind);
        return Ok(());
    }
    let id = e.id;
    let current = e.content.clone().unwrap_or_default();
    let edit_result = with_terminal_suspended(terminal, || editing::edit_in_editor(&current))?;
    match edit_result {
        Ok(new_content) => {
            // (also classifies the new content, and with `metadata = "on"` has the daemon read
            // its page). A refusal — the new content is a credential or filtered — is a
            // status line, not the end of the TUI.
            match crate::remote::edit_content(conn, config, id, &new_content) {
                Ok(()) => {
                    app.status = format!("edited #{id}");
                    app.reload(conn)?;
                }
                Err(e) => app.status = format!("{e:#}"),
            }
        }
        Err(e) => app.status = format!("edit failed: {e:#}"),
    }
    Ok(())
}

/// Edit an entry's title, note, category override and tags in `$EDITOR` (the `m` binding):
/// the same TOML form as `clipborg meta edit`.
fn edit_entry_meta(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    conn: &Connection,
) -> Result<()> {
    let Some(id) = app.selected_entry().map(|e| e.id) else {
        return Ok(());
    };
    let before = db::meta_rows(conn, id)?;
    let detected = db::detected_category(conn, id)?;
    let form = crate::metaedit::buffer(id, &before, &detected);
    let edited = with_terminal_suspended(terminal, || editing::edit_in_editor(&form))?;
    let result = edited.and_then(|text| {
        let edit = crate::metaedit::diff(&before, &text)?;
        if edit.is_empty() {
            return Ok(false);
        }
        db::edit_meta(conn, id, &edit)?;
        Ok(true)
    });
    match result {
        Ok(true) => {
            app.status = format!("metadata saved for #{id}");
            app.reload(conn)?;
        }
        Ok(false) => app.status = format!("#{id}: metadata unchanged"),
        Err(e) => app.status = format!("metadata not saved: {e:#}"),
    }
    Ok(())
}

/// ` #a #b` after a list row's text, or nothing.
fn tag_suffix(tags: &[String]) -> String {
    tags.iter().map(|t| format!(" #{t}")).collect()
}

/// Width budget for a list row's title plus its tag suffix.
const ROW_TEXT_MAX: usize = 60;
/// Most of that budget the tag suffix may take, so a long title still shows.
const ROW_TAGS_MAX: usize = 24;

/// A list row's title and tag suffix, together at most `ROW_TEXT_MAX` characters.
fn row_text(title: &str, tags: &[String]) -> (String, String) {
    let suffix = truncate(&tag_suffix(tags), ROW_TAGS_MAX);
    let room = ROW_TEXT_MAX - suffix.chars().count();
    (truncate(title, room), suffix)
}

/// The detail pane's metadata block: the title, then note, tags and the page's own data.
fn meta_lines(e: &Entry) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    if let Some(t) = e.title() {
        out.push(Line::from(Span::styled(
            t.to_string(),
            Style::default().add_modifier(Modifier::BOLD),
        )));
    }
    let site = e.meta("site");
    if let Some(s) = site {
        out.push(Line::from(format!("site: {s}")));
    }
    if let Some(d) = e.meta("description") {
        out.push(Line::from(format!(
            "about: {}",
            truncate(&d.replace('\n', " "), 240)
        )));
    }
    if let Some(n) = e.meta("note") {
        // skip leading blank lines so a note starting with one doesn't print an empty `note:`
        let body = n.trim_start();
        for (i, l) in body.lines().enumerate() {
            let label = if i == 0 { "note: " } else { "      " };
            out.push(Line::from(format!("{label}{l}")));
        }
    }
    if !e.tags.is_empty() {
        out.push(Line::from(format!("tags:{}", tag_suffix(&e.tags))));
    }
    out
}

/// What the user asked an llm run for, before the clip is checked or the prompt composed.
/// It waits in `Mode::ConfirmLlmSend` while the credential confirm is up.
#[derive(Debug, Clone)]
struct LlmRunRequest {
    prompt: crate::llm::Prompt,
    /// `e`: open `$EDITOR` on the composed prompt whatever the prompt says.
    force_edit: bool,
    /// `t` / `T`: the mode asked for on the key, over the configured one.
    requested_mode: Option<crate::llm::LlmMode>,
    /// The backend picker's choice for this run only: a harness id, or an api
    /// `provider/model`. At most one is set; neither means the prompt's own backend.
    harness: Option<String>,
    api: Option<String>,
}

/// Whether [`start_llm_run`] still has to ask before a credential-shaped clip leaves the
/// machine, or the user already said `y`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendConfirm {
    Ask,
    Given,
}

/// Compose the prompt (with an optional `$EDITOR` hop) and resolve the
/// harness. When editing happens (explicit `e` or a pinned
/// `edit_before_send` prompt) control goes to the `LlmDispatch` popup instead
/// of dispatching immediately, since editing is often the moment you decide
/// *how* to run it. Direct keys with no edit hop dispatch straight away —
/// one-keystroke ergonomics preserved.
fn start_llm_run(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    run: LlmRunRequest,
    confirm: SendConfirm,
) -> Result<Option<Vec<String>>> {
    let Some(entry) = app.selected_entry().cloned() else {
        return Ok(None);
    };
    let backend =
        match app
            .llm
            .effective_backend(&run.prompt, run.harness.as_deref(), run.api.as_deref())
        {
            Ok(b) => b,
            Err(e) => {
                app.status = format!("llm: {e:#}");
                return Ok(None);
            }
        };
    // A credential-shaped clip doesn't leave the machine without a `y`. Checked against
    // the built-in patterns whatever `skip_secrets` says, like the GUIs' shell confirm,
    // and before any edit hop so the question comes before the work.
    if confirm == SendConfirm::Ask {
        let cue = backend.cue();
        let rule = entry
            .content
            .as_deref()
            .and_then(crate::insert::secret_rule);
        if let Some(question) = llm_send_question(&run.prompt.label, &cue, rule) {
            app.mode = Mode::ConfirmLlmSend { run, question };
            return Ok(None);
        }
    }
    let LlmRunRequest {
        prompt,
        force_edit,
        requested_mode,
        harness,
        api,
    } = run;
    let (harness_override, api_override) = (harness.as_deref(), api.as_deref());
    let mut composed = match crate::llm::compose_for(&prompt, &entry) {
        Ok(c) => c,
        Err(e) => {
            app.status = format!("llm: {e:#}");
            return Ok(None);
        }
    };
    if force_edit || app.llm.effective_edit_before_send(&prompt) {
        let edited = with_terminal_suspended(terminal, || editing::edit_in_editor(&composed))?;
        match edited {
            Ok(c) => composed = c,
            Err(e) => {
                app.status = format!("llm: edit aborted: {e:#}");
                return Ok(None);
            }
        }
        // The mode popup is a question about a subprocess ("capture, tmux, or take
        // over the terminal?"), and an api run has no subprocess to ask it about —
        // so an edited api prompt goes straight to the stream.
        if let crate::llm::Backend::Harness(harness) = backend {
            let options = match prompt.mode {
                Some(pinned) => vec![pinned],
                None => vec![
                    crate::llm::LlmMode::Capture,
                    crate::llm::LlmMode::Tmux,
                    crate::llm::LlmMode::Foreground,
                ],
            };
            let selected = options.iter().position(|m| *m == app.llm.mode).unwrap_or(0);
            app.mode = Mode::LlmDispatch {
                prompt,
                harness,
                composed,
                options,
                selected,
            };
            return Ok(None);
        }
        // `backend` was moved into the `if let` above, so re-resolve it — the same
        // inputs give the same answer.
        let backend = app
            .llm
            .effective_backend(&prompt, harness_override, api_override)?;
        return dispatch_llm_run(
            app,
            prompt,
            backend,
            composed,
            crate::llm::LlmMode::Capture,
            entry.id,
        );
    }
    let mode = app.llm.effective_mode(&prompt, requested_mode);
    dispatch_llm_run(app, prompt, backend, composed, mode, entry.id)
}

/// The status-line question for sending a credential-shaped clip, or `None` when the send
/// needs no confirm (a clean clip, or a local backend).
/// Same words as the GUIs' confirm (`clipborg_ipc::send_confirm_*`), on one line.
fn llm_send_question(
    prompt: &str,
    cue: &crate::llm::BackendCue,
    rule: Option<&str>,
) -> Option<String> {
    if !crate::llm::send_needs_confirm(cue.locality, rule) {
        return None;
    }
    let reason = format!("looks like a credential ({})", rule.unwrap_or_default());
    Some(format!(
        "{} {}",
        clipborg_ipc::send_confirm_reason(&reason),
        clipborg_ipc::send_confirm_ask(&cue.text(), prompt)
    ))
}

/// Actually run a composed prompt. An api run always streams into `LlmRun`; a
/// harness run does the same in `Capture` mode, while `Tmux` starts a detached
/// session and `Foreground` hands the argv back for `run_app` to exec-replace
/// into. `mode` is ignored for an api backend — load-time validation already
/// guarantees an api prompt never carries one.
fn dispatch_llm_run(
    app: &mut App,
    prompt: crate::llm::Prompt,
    backend: crate::llm::Backend,
    composed: String,
    mode: crate::llm::LlmMode,
    entry_id: i64,
) -> Result<Option<Vec<String>>> {
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let timeout = Duration::from_secs(app.llm.timeout_secs);
    let title = format!("{} — {}", prompt.label, backend.cue().text());
    let rx = match backend {
        crate::llm::Backend::Api(target) => crate::llm::api::run_prompt_streaming(
            target,
            composed,
            app.llm.api_timeouts(),
            cancel.clone(),
        ),
        crate::llm::Backend::Harness(harness) => match mode {
            crate::llm::LlmMode::Tmux => {
                match crate::llm::run_in_tmux(&harness, &composed, entry_id) {
                    Ok(session) => {
                        app.status =
                            format!("llm: tmux session {session} (tmux attach -t {session})");
                    }
                    Err(e) => app.status = format!("llm: {e:#}"),
                }
                return Ok(None);
            }
            crate::llm::LlmMode::Foreground => {
                return Ok(Some(crate::llm::foreground_argv(&harness, &composed)));
            }
            crate::llm::LlmMode::Capture => crate::llm::run_harness_streaming(
                harness,
                composed,
                timeout,
                app.llm.max_output_bytes,
                cancel.clone(),
            ),
        },
    };
    app.mode = Mode::LlmRun {
        title,
        buf: String::new(),
        stream: Some(LlmStream { rx, cancel }),
        scroll: 0,
        started: std::time::Instant::now(),
        insert_result: app.llm.effective_insert(&prompt),
        copy_result: app.llm.effective_copy(&prompt),
        inserted: None,
        copied: false,
        failed: None,
    };
    Ok(None)
}

/// Drain whatever the in-flight run has produced since the last tick. When the
/// stream ends the mode stays up — it just stops being live — and the collected
/// output goes through `route_result` exactly as a capture-mode harness result
/// always has, so `copy_result` / `insert_result` and the "nothing reaches the
/// db unless you press `i`" rule hold for both backends with no new code.
fn poll_llm_stream(
    app: &mut App,
    conn: &rusqlite::Connection,
    config: &crate::config::Config,
) -> Result<()> {
    match drain_llm_run(&mut app.mode) {
        RunEnd::NothingEnded => {}
        // The dialog stays up and says so itself (`drain_llm_run` recorded the error in
        // it); the status repeats it, in `urgent`, for after it is dismissed, until the
        // next key.
        RunEnd::Failed(msg) => app.set_error(format!("llm failed: {msg}")),
        RunEnd::Empty => {
            app.mode = Mode::Normal;
            app.status = "llm: empty output".into();
        }
        RunEnd::Output { text, insert, copy } => {
            match crate::llm::route_result(conn, config, &text, insert, copy) {
                Ok(outcome) => {
                    app.reload(conn)?;
                    if let Mode::LlmRun {
                        inserted, copied, ..
                    } = &mut app.mode
                    {
                        *inserted = outcome.entry_id;
                        *copied = outcome.copied;
                    }
                    if let Some(why) = outcome.blocked {
                        app.status = format!("llm: not stored or copied — blocked ({why})");
                    }
                }
                Err(e) => app.status = format!("llm result failed: {e:#}"),
            }
        }
    }
    Ok(())
}

/// What one drain of an `LlmRun` found.
#[derive(Debug, PartialEq)]
enum RunEnd {
    /// Nothing ended on this drain: the run is still going, or there is no live run to drain
    /// (another mode, or a run that already ended).
    NothingEnded,
    /// The run reported an error. The dialog stays open with it in `failed`, partial output
    /// or not: closing it left only an easily missed status line to say what went wrong.
    Failed(String),
    /// Ended cleanly with nothing to show.
    Empty,
    /// Ended with output for `route_result`, with the run's routing flags.
    Output {
        text: String,
        insert: bool,
        copy: bool,
    },
}

/// Drain whatever the in-flight run has produced since the last tick, into the dialog. When
/// the stream ends, the run stops being live and the outcome says what to do next; the db
/// side of that is the caller's, so this needs neither a connection nor an `App`.
fn drain_llm_run(mode: &mut Mode) -> RunEnd {
    use crate::llm::api::Delta;
    use std::sync::mpsc::TryRecvError;

    let Mode::LlmRun {
        buf,
        stream,
        insert_result,
        copy_result,
        failed,
        ..
    } = mode
    else {
        return RunEnd::NothingEnded;
    };
    let Some(live) = stream else {
        return RunEnd::NothingEnded;
    };

    let mut failure = None;
    let mut ended = false;
    loop {
        match live.rx.try_recv() {
            Ok(Delta::Text(text)) => buf.push_str(&text),
            Ok(Delta::Done) => {
                ended = true;
                break;
            }
            Ok(Delta::Error(msg)) => {
                failure = Some(msg);
                ended = true;
                break;
            }
            Err(TryRecvError::Empty) => break,
            // A worker that hung up without saying anything is over, whatever it
            // meant to say.
            Err(TryRecvError::Disconnected) => {
                ended = true;
                break;
            }
        }
    }
    if !ended {
        return RunEnd::NothingEnded;
    }

    *stream = None;
    let text = buf.trim().to_string();
    *buf = text.clone();

    if let Some(msg) = failure {
        *failed = Some(msg.clone());
        return RunEnd::Failed(msg);
    }
    if text.is_empty() {
        return RunEnd::Empty;
    }
    RunEnd::Output {
        text,
        insert: *insert_result,
        copy: *copy_result,
    }
}

fn draw(f: &mut ratatui::Frame, app: &mut App) {
    let area = f.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(area);

    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(chunks[1]);

    // clipborg's icon at the head of the tab row, when the terminal can draw one.
    let tabs_area = match app.brand_icon.as_mut() {
        Some(proto) if chunks[0].width > 4 => {
            let [icon, rest] = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(3), Constraint::Min(0)])
                .areas(chunks[0]);
            f.render_stateful_widget(StatefulImage::default(), icon, proto);
            rest
        }
        _ => chunks[0],
    };
    draw_tabs(f, tabs_area, app);
    draw_list(f, body[0], app);
    draw_detail(f, body[1], app);
    draw_input_or_status(f, chunks[2], app);
    draw_help(f, chunks[3], app);

    if let Mode::ActionPicker { actions, selected } = &app.mode {
        draw_action_picker(f, area, actions, *selected, &app.theme);
    }
    if let Mode::Registers { entries, selected } = &app.mode {
        draw_registers(f, area, entries, *selected, &app.theme);
    }
    if let Mode::LlmPicker {
        prompts, selected, ..
    } = &app.mode
    {
        draw_llm_picker(f, area, prompts, *selected, &app.llm, &app.theme);
    }
    if let Mode::LlmBackendPicker {
        choices,
        selected,
        default_key,
        ..
    } = &app.mode
    {
        draw_llm_backend_picker(
            f,
            area,
            choices,
            *selected,
            default_key,
            &app.llm,
            &app.theme,
        );
    }
    if let Mode::LlmDispatch {
        prompt,
        options,
        selected,
        ..
    } = &app.mode
    {
        draw_llm_dispatch(f, area, prompt, options, *selected, &app.theme);
    }
    if let Mode::LlmRun {
        title,
        buf,
        stream,
        scroll,
        started,
        inserted,
        copied,
        failed,
        ..
    } = &mut app.mode
    {
        let live = stream.is_some().then_some(*started);
        draw_llm_run(
            f,
            area,
            title,
            buf,
            scroll,
            live,
            *inserted,
            *copied,
            failed.as_deref(),
            &app.theme,
        );
    }
    if let Mode::Help { scroll } = &mut app.mode {
        draw_help_dialog(f, area, scroll, &app.theme);
    }
}

/// The content-type tab bar. Rendered as a single line above the panes; on a terminal too
/// narrow to hold every tab, ratatui clips the tail rather than wrapping — the active tab
/// stays visible because the bar is redrawn from the left and the labels are short.
fn draw_tabs(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let theme = &app.theme;
    let mut spans = vec![Span::raw(" ")];
    for (i, tab) in app.tabs.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" │ ", Style::default().fg(theme.border)));
        }
        let style = if i == app.tab {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::default().fg(theme.subtext)
        };
        spans.push(Span::styled(tab.label.clone(), style));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_registers(
    f: &mut ratatui::Frame,
    area: Rect,
    entries: &[(String, String)],
    selected: usize,
    theme: &Theme,
) {
    let width = 90.min(area.width.saturating_sub(4));
    let height = (entries.len() as u16 + 2).min(area.height.saturating_sub(4));
    let popup = Rect {
        x: (area.width.saturating_sub(width)) / 2,
        y: (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(ratatui::widgets::Clear, popup);
    let items: Vec<ListItem> = entries
        .iter()
        .enumerate()
        .map(|(i, (name, content))| {
            let style = if i == selected {
                Style::default().bg(theme.accent).fg(theme.bg)
            } else {
                Style::default().fg(theme.fg)
            };
            let display = name.replace('"', "\\\"");
            let preview = truncate(content, width.saturating_sub(8) as usize);
            ListItem::new(Line::from(Span::styled(
                format!("\"{display}  {preview}"),
                style,
            )))
        })
        .collect();
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.border))
            .title(" nvim registers "),
    );
    render_popup_list(f, list, popup, selected);
}

/// Render a popup list with its selection tracked, so the viewport scrolls to keep the
/// selected row visible when the popup is shorter than the list (small terminals,
/// ~40 registers). A bare `render_widget` always draws from row 0.
fn render_popup_list(f: &mut ratatui::Frame, list: List, popup: Rect, selected: usize) {
    let mut state = ListState::default().with_selected(Some(selected));
    f.render_stateful_widget(list, popup, &mut state);
}

fn draw_action_picker(
    f: &mut ratatui::Frame,
    area: Rect,
    actions: &[Action],
    selected: usize,
    theme: &Theme,
) {
    let width = 50.min(area.width.saturating_sub(4));
    let height = (actions.len() as u16 + 2).min(area.height.saturating_sub(4));
    let popup = Rect {
        x: (area.width.saturating_sub(width)) / 2,
        y: (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(ratatui::widgets::Clear, popup);
    let items: Vec<ListItem> = actions
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let style = if i == selected {
                Style::default().bg(theme.accent).fg(theme.bg)
            } else {
                Style::default().fg(theme.fg)
            };
            ListItem::new(Line::from(Span::styled(a.label.clone(), style)))
        })
        .collect();
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.border))
            .title(" actions "),
    );
    render_popup_list(f, list, popup, selected);
}

fn draw_llm_picker(
    f: &mut ratatui::Frame,
    area: Rect,
    prompts: &[(crate::llm::Prompt, Option<crate::llm::Unavailable>)],
    selected: usize,
    llm: &crate::llm::LlmConfig,
    theme: &Theme,
) {
    // Wide enough for "label — <reason>" on a greyed row and "label — provider/model ·
    // remote" on a runnable one.
    let width = 76.min(area.width.saturating_sub(4));
    let height = (prompts.len() as u16 + 2).min(area.height.saturating_sub(4));
    let popup = Rect {
        x: (area.width.saturating_sub(width)) / 2,
        y: (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(ratatui::widgets::Clear, popup);
    let items: Vec<ListItem> = prompts
        .iter()
        .enumerate()
        .map(|(i, (p, unavailable))| {
            let selected_row = i == selected;
            match unavailable {
                // Runnable: normal styling, highlight when selected, and where it would run
                // — the clip goes there on Enter, so it is never a surprise.
                None => {
                    let style = if selected_row {
                        Style::default().bg(theme.accent).fg(theme.bg)
                    } else {
                        Style::default().fg(theme.fg)
                    };
                    let mut spans = vec![Span::styled(p.label.clone(), style)];
                    if let Some(cue) = llm.prompt_cue(p) {
                        let room = (width as usize)
                            .saturating_sub(2)
                            .saturating_sub(Span::raw(p.label.as_str()).width());
                        spans.extend(llm_cue_spans(&cue, selected_row, room, theme));
                    }
                    ListItem::new(Line::from(spans))
                }
                // Greyed: dim label in `subtext`, plus the reason in `urgent` so the fix is
                // right there. Still selectable (so `h` can override to a working backend), but
                // Enter is refused with the reason.
                Some(u) => {
                    let base = theme.subtext;
                    let label_style = if selected_row {
                        Style::default().bg(theme.surface).fg(base)
                    } else {
                        Style::default().fg(base)
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled(p.label.clone(), label_style),
                        Span::styled("  — ", Style::default().fg(base)),
                        Span::styled(u.reason(), Style::default().fg(theme.urgent)),
                    ]))
                }
            }
        })
        .collect();
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.border))
            .title(" llm prompts "),
    );
    render_popup_list(f, list, popup, selected);
}

/// The backend picker. The `Harness` / `API` prefix is what carries the two
/// levels the flat list gives up: which kind of thing a row is, and — for an api
/// row — which provider the model belongs to.
fn draw_llm_backend_picker(
    f: &mut ratatui::Frame,
    area: Rect,
    choices: &[crate::llm::BackendRef],
    selected: usize,
    default_key: &str,
    llm: &crate::llm::LlmConfig,
    theme: &Theme,
) {
    let width = 72.min(area.width.saturating_sub(4));
    let height = (choices.len() as u16 + 2).min(area.height.saturating_sub(4));
    let popup = Rect {
        x: (area.width.saturating_sub(width)) / 2,
        y: (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(ratatui::widgets::Clear, popup);
    let items: Vec<ListItem> = choices
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let style = if i == selected {
                Style::default().bg(theme.accent).fg(theme.bg)
            } else {
                Style::default().fg(theme.fg)
            };
            let marker = if c.key() == default_key {
                " (default)"
            } else {
                ""
            };
            // A harness row already says "Harness"; an api row says where it lives.
            let cue = llm.backend_ref_cue(c);
            let tail = if cue.locality.shows_in_cue() {
                Span::raw(LLM_CUE_SEP).width() + Span::raw(cue.locality.as_str()).width()
            } else {
                0
            };
            // The name is what a narrow popup cuts (with `…`): never the default marker or
            // the locality after it.
            let (prefix, name) = match c {
                crate::llm::BackendRef::Harness { label, .. } => ("Harness  ".to_string(), label),
                crate::llm::BackendRef::Api { provider, model } => {
                    (format!("API      {provider} ▸ "), model)
                }
            };
            let room = (width as usize).saturating_sub(2).saturating_sub(
                Span::raw(prefix.as_str()).width() + Span::raw(marker).width() + tail,
            );
            let row = format!("{prefix}{}{marker}", truncate(name, room.max(1)));
            let mut spans = vec![Span::styled(row, style)];
            if tail > 0 {
                spans.push(Span::styled(
                    LLM_CUE_SEP,
                    llm_cue_style(i == selected, theme),
                ));
                spans.push(locality_span(cue.locality, i == selected, theme));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.border))
            .title(" llm backend — this run only "),
    );
    render_popup_list(f, list, popup, selected);
}

/// Style for the dim part of a backend cue: `subtext`, or the selection colours.
fn llm_cue_style(selected: bool, theme: &Theme) -> Style {
    if selected {
        Style::default().bg(theme.accent).fg(theme.bg)
    } else {
        Style::default().fg(theme.subtext)
    }
}

/// Between a backend and its locality word, in every picker row and the run title.
const LLM_CUE_SEP: &str = " · ";

/// The locality word. `remote` is in `urgent` so it stands out from the dim target; on the
/// highlighted row, where every span takes the selection colours, it is bold instead, so it
/// still stands out there.
fn locality_span(locality: crate::llm::Locality, selected: bool, theme: &Theme) -> Span<'static> {
    let style = match (selected, locality) {
        (false, crate::llm::Locality::Remote) => Style::default().fg(theme.urgent),
        (true, crate::llm::Locality::Remote) => {
            llm_cue_style(selected, theme).add_modifier(Modifier::BOLD)
        }
        _ => llm_cue_style(selected, theme),
    };
    Span::styled(locality.as_str(), style)
}

/// ` — provider/model · remote` (or `  — harness <name>`) after a prompt label, in `room`
/// columns: a target too long for them is cut with `…`, so the locality always shows.
fn llm_cue_spans(
    cue: &crate::llm::BackendCue,
    selected: bool,
    room: usize,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let dim = llm_cue_style(selected, theme);
    let remote_or_local = cue.locality.shows_in_cue();
    let fixed = Span::raw(" — ").width()
        + if remote_or_local {
            Span::raw(LLM_CUE_SEP).width() + Span::raw(cue.locality.as_str()).width()
        } else {
            0
        };
    let target = truncate(&cue.target, room.saturating_sub(fixed).max(1));
    let mut spans = vec![Span::styled(format!(" — {target}"), dim)];
    if remote_or_local {
        spans.push(Span::styled(LLM_CUE_SEP, dim));
        spans.push(locality_span(cue.locality, selected, theme));
    }
    spans
}

/// The run dialog's title in `room` columns: `label — provider/model · remote`, with the
/// part before the locality cut (`…`) when it doesn't fit, so the locality always shows.
/// A harness title has no locality word and is simply cut at the end.
fn fit_run_title(title: &str, room: usize) -> String {
    if Span::raw(title).width() <= room {
        return title.to_string();
    }
    match clipborg_ipc::split_locality(title) {
        (head, "") => truncate(head, room),
        (head, tail) => {
            let room = room.saturating_sub(Span::raw(tail).width()).max(1);
            format!("{}{tail}", truncate(head, room))
        }
    }
}

fn llm_mode_label(mode: crate::llm::LlmMode) -> &'static str {
    match mode {
        crate::llm::LlmMode::Capture => "capture — run it, show the answer here",
        crate::llm::LlmMode::Tmux => "tmux — detached session, attach when you like",
        crate::llm::LlmMode::Foreground => "foreground — harness takes over this terminal",
    }
}

fn draw_llm_dispatch(
    f: &mut ratatui::Frame,
    area: Rect,
    prompt: &crate::llm::Prompt,
    options: &[crate::llm::LlmMode],
    selected: usize,
    theme: &Theme,
) {
    let width = 50.min(area.width.saturating_sub(4));
    let height = (options.len() as u16 + 2).min(area.height.saturating_sub(4));
    let popup = Rect {
        x: (area.width.saturating_sub(width)) / 2,
        y: (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(ratatui::widgets::Clear, popup);
    let items: Vec<ListItem> = options
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let style = if i == selected {
                Style::default().bg(theme.accent).fg(theme.bg)
            } else {
                Style::default().fg(theme.fg)
            };
            ListItem::new(Line::from(Span::styled(llm_mode_label(*m), style)))
        })
        .collect();
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.border))
            .title(format!(" {} — how to run? ", prompt.label)),
    );
    render_popup_list(f, list, popup, selected);
}

#[allow(clippy::too_many_arguments)]
/// The run dialog, live or finished. `live` carries the run's start time while
/// tokens are still arriving — the only difference in the rendering is the title
/// (a spinner and a clock, versus what happened to the output) and whether the
/// view follows the tail.
fn draw_llm_run(
    f: &mut ratatui::Frame,
    area: Rect,
    title: &str,
    text: &str,
    scroll: &mut u16,
    live: Option<std::time::Instant>,
    inserted: Option<i64>,
    copied: bool,
    failed: Option<&str>,
    theme: &Theme,
) {
    let width = (area.width as f32 * 0.8) as u16;
    let height = (area.height as f32 * 0.8) as u16;
    let popup = Rect {
        x: (area.width.saturating_sub(width)) / 2,
        y: (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(ratatui::widgets::Clear, popup);
    let state = match live {
        Some(started) => {
            const FRAMES: [&str; 6] = ["⠋", "⠙", "⠸", "⠴", "⠦", "⠇"];
            let elapsed = started.elapsed();
            let frame = FRAMES[(elapsed.as_millis() / 150) as usize % FRAMES.len()];
            format!("{frame} {}s", elapsed.as_secs())
        }
        None if failed.is_some() => "run failed".into(),
        None => match (inserted, copied) {
            (Some(id), true) => format!("#{id} inserted, copied"),
            (Some(id), false) => format!("#{id} inserted"),
            (None, true) => "copied".into(),
            (None, false) => "not inserted".into(),
        },
    };
    let inner = Rect {
        x: popup.x + 1,
        y: popup.y + 1,
        width: popup.width.saturating_sub(2),
        height: popup.height.saturating_sub(2),
    };
    // A failure leads, in `urgent`, above whatever partial output arrived before it.
    let mut body = ratatui::text::Text::default();
    if let Some(err) = failed {
        body.push_line(Line::styled(
            format!("llm failed: {err}"),
            Style::default().fg(theme.urgent),
        ));
        if !text.is_empty() {
            body.push_line(Line::raw(""));
        }
    }
    body.extend(ratatui::text::Text::raw(text));
    let p = Paragraph::new(body)
        .style(Style::default().fg(theme.fg))
        .wrap(Wrap { trim: false });
    let total = p.line_count(inner.width).min(u16::MAX as usize) as u16;
    let max_scroll = total.saturating_sub(inner.height);
    // A live stream follows its own tail: text appearing below the fold that the
    // user has to scroll to is not "watching it arrive".
    if live.is_some() {
        *scroll = max_scroll;
    } else {
        *scroll = (*scroll).min(max_scroll);
    }
    // The state after the title is never what gets cut, and neither is the locality.
    let room = (popup.width as usize)
        .saturating_sub(2)
        .saturating_sub(Span::raw(format!("  — {state} ")).width());
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border))
        .title(format!(" {} — {state} ", fit_run_title(title, room)));
    f.render_widget(block, popup);
    f.render_widget(p.scroll((*scroll, 0)), inner);
}

/// The `?` dialog. The footer can only fit the keys; everything here is the part
/// that isn't guessable from a keymap — what the llm modes actually do, what the
/// categories mean, where the data lives.
fn draw_help_dialog(f: &mut ratatui::Frame, area: Rect, scroll: &mut u16, theme: &Theme) {
    const HELP: &str = "\
TABS
  ] / [             next / previous content type
  1-8               jump straight to a tab
  A tab is a saved category filter, nothing more: the search,
  filters and view toggle all still apply inside it. Esc
  clears the search and filters but keeps the tab.
  On the urls tab, t groups by site instead of by app.

NAVIGATION
  j/k  ↑/↓          move
  g / G             top / bottom
  t                 flat ⇄ tree (⇄ by site, on the urls tab)
  h / l             fold / unfold (tree)
  za  zR  zM        toggle fold / open all / close all
  Tab               focus list ⇄ detail pane
  ^d/^u  ^f/^b      scroll the detail pane

SEARCH + FILTER
  /                 full-text search (FTS5)
  f                 filter: app:X cat:X kind:X pin:X tag:X sub:X expiring:24h
  r                 reload from the db
  Whatever is active shows in the list title. Esc (in the
  list) clears search and filters together — there is no way
  to clear only one of them.

ENTRIES
  Enter             copy to clipboard and quit
  p / s / u         pin forever / session / until a duration
  e / E             edit the source file / the stored content
  m                 edit title, note, category, tags ($EDITOR)
  a                 actions (open, browser, editor, curl, …)
  R                 live nvim registers
  d / D             delete / bulk-delete mode
  q                 quit

BULK DELETE  (D)
  Space             toggle the entry under the cursor
  a / A             select all visible / clear the selection
  / and f           search and filter, same syntax as above —
                    they narrow what you select from
  d                 delete the selection
  D                 delete everything matching the current
                    search+filter, not just the selection
                    (asks you to type the count)
  Esc               leave bulk mode — the search/filter you
                    set here stays on
  Pinned entries are never deleted by either path.

LLM  (i)
  i opens the prompts whose categories match the entry.
  In that picker:
    Enter           run in the prompt's configured mode
    e               edit the composed prompt in $EDITOR
                    first, then pick a mode
    t               run in a detached tmux session
    T               run in the foreground
    h               run this once on a different backend:
                    any harness, or any provider/model
  Each row says where Enter sends the clip:
    label — provider/model · remote   an api endpoint off
                    this machine
    label — provider/model · local    an api endpoint on
                    localhost / 127.0.0.0/8 / ::1 // ip-gate-allow
    label — harness <name>            a subprocess here; it
                    may call a remote API itself
  The run's title says the same. A clip that looks like a
  credential asks first before going anywhere not local:
  only y sends, any other key cancels.

  Modes:
    capture         clipborg runs the harness, captures
                    stdout, and shows the answer in a result
                    dialog: c copies, i stores it as a new
                    entry (source = \"llm\"), Esc dismisses.
                    Nothing reaches the db unless you press i
                    — or insert_result = true in config,
                    which auto-inserts.
    tmux            clipborg starts `tmux new-session -d`
                    and sends the harness command to it. The
                    conversation is interactive and survives
                    clipborg exiting: `tmux attach -t
                    <session>`. No output capture.
    foreground      clipborg exec-replaces itself with the
                    harness. In a tmux popup the popup
                    becomes the harness and closes when it
                    exits. No output capture.

  A prompt with `mode = \"...\"` pinned in config refuses the
  other modes rather than silently downgrading. Harness
  precedence: h override > the prompt's `harness` >
  `[llm] default_harness`.

  Backends:
    harness         a subprocess (claude, opencode, ...).
                    The right shape for *work*: agentic,
                    multi-turn, tool-using. The three modes
                    above are all about that subprocess.
    api             an HTTPS request to a configured
                    [[llm.providers]] endpoint, set with
                    `api = \"provider/model\"` on the prompt.
                    The right shape for a *question*: the
                    answer streams into the dialog token by
                    token instead of arriving all at once
                    when the whole run finishes. Modes don't
                    apply — there is no subprocess — and a
                    prompt that sets both `api` and `harness`
                    is rejected at startup.

CATEGORIES
  🔗 url   🎨 color   ✉ email   📁 file-path   💻 code   📝 text
  🗂 files (a file-manager copy)   🖼 image (a pasted bitmap)
  🖼 image-path (a path that points at an image)
  Assigned on capture: nvim yanks use their filetype;
  everything else is sniffed (single-line path/url/color/
  email, then a code heuristic).

PINS
  📌 forever (favorite)   🕐 session   ⏳ until a deadline
  Pinned entries survive prune, bulk-delete, and `delete --all`.

STORAGE
  db      ~/.local/share/clipborg/db.sqlite3
  images  ~/.local/share/clipborg/images/  (files, not blobs)
  config  ~/.config/clipborg/config.toml
";
    let width = (area.width as f32 * 0.85) as u16;
    let height = (area.height as f32 * 0.9) as u16;
    let popup = Rect {
        x: (area.width.saturating_sub(width)) / 2,
        y: (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(ratatui::widgets::Clear, popup);
    let inner = Rect {
        x: popup.x + 1,
        y: popup.y + 1,
        width: popup.width.saturating_sub(2),
        height: popup.height.saturating_sub(2),
    };
    // The text is hand-wrapped to fit an 80-column terminal; `wrap` is the backstop for
    // narrower ones, where clipping would silently eat the right-hand half of a line.
    let p = Paragraph::new(HELP)
        .style(Style::default().fg(theme.fg))
        .wrap(Wrap { trim: false });
    let total = p.line_count(inner.width).min(u16::MAX as usize) as u16;
    *scroll = (*scroll).min(total.saturating_sub(inner.height));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                BRAND,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" │ ", Style::default().fg(theme.border)),
            Span::raw(format!(
                "{} — help (j/k ^d/^u scroll, Esc) ",
                env!("CARGO_PKG_VERSION")
            )),
        ]));
    f.render_widget(block, popup);
    f.render_widget(p.scroll((*scroll, 0)), inner);
}

fn pin_glyph(pin_mode: &str) -> &'static str {
    match pin_mode {
        "forever" => "📌",
        "until" => "⏳",
        "session" => "🕐",
        _ => "  ",
    }
}

fn draw_list(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let theme = &app.theme;
    let mut items = Vec::with_capacity(app.rows.len());
    for row in &app.rows {
        match row {
            Row::AppHeader {
                label,
                collapsed,
                count,
                ..
            } => {
                let arrow = if *collapsed { "▸" } else { "▾" };
                // In tree view the app header carries the app glyph; the item rows
                // nested under it don't repeat it (same split as the quickshell dialog).
                // `label` is a display string, so the no-app placeholder gets no glyph.
                let app_glyph = if label == UNKNOWN_APP {
                    " "
                } else {
                    app.icons.glyph(label)
                };
                items.push(ListItem::new(Line::from(Span::styled(
                    format!("{arrow} {app_glyph} {label} ({count})"),
                    Style::default()
                        .fg(theme.subtext)
                        .add_modifier(Modifier::BOLD),
                ))));
            }
            Row::WindowHeader {
                label,
                collapsed,
                count,
                ..
            } => {
                let arrow = if *collapsed { "▸" } else { "▾" };
                items.push(ListItem::new(Line::from(Span::styled(
                    format!("  {arrow} {label} ({count})"),
                    Style::default().fg(theme.subtext),
                ))));
            }
            Row::GroupHeader {
                label,
                collapsed,
                count,
                ..
            } => {
                let arrow = if *collapsed { "▸" } else { "▾" };
                items.push(ListItem::new(Line::from(Span::styled(
                    format!("{arrow} 🔗 {label} ({count})"),
                    Style::default()
                        .fg(theme.subtext)
                        .add_modifier(Modifier::BOLD),
                ))));
            }
            Row::Item(i) => {
                let e = &app.entries[*i];
                let glyph = category_glyph(&e.category);
                let pin = pin_glyph(&e.pin_mode);
                let grouped = app.grouping() != Grouping::Flat;
                let indent = if grouped { "    " } else { "" };
                // A flat list has no header above the row, so the row carries the app glyph
                // itself — otherwise nothing on it says which app the clip came from. Under
                // an app header, the header already does. Under a *site* header it doesn't,
                // so the glyph stays.
                let src = if app.grouping() == Grouping::AppWindow {
                    String::new()
                } else {
                    match app.icons.glyph(&e.app_class) {
                        "" => String::new(),
                        g => format!("{g} "),
                    }
                };
                let (row_title, row_tags) = row_text(e.title().unwrap_or(&e.preview), &e.tags);
                let line = Line::from(vec![
                    Span::styled(
                        if app.bulk_active_for(*i) {
                            "[x] "
                        } else if matches!(app.mode, Mode::BulkDelete) {
                            "[ ] "
                        } else {
                            ""
                        },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(
                        format!("{indent}{pin}{src}{glyph} "),
                        Style::default().fg(theme.fg),
                    ),
                    // A title of the entry's own (or a fetched page title) reads better than
                    // the head of a URL.
                    Span::styled(row_title, Style::default().fg(theme.fg)),
                    // `video/youtube`, as the GUIs' rows show it
                    Span::styled(
                        e.meta("subcategory")
                            .map(|s| format!("  {s}"))
                            .unwrap_or_default(),
                        Style::default().fg(theme.subtext),
                    ),
                    Span::styled(row_tags, Style::default().fg(theme.accent)),
                    Span::styled(
                        format!("  (x{})", e.use_count),
                        Style::default().fg(theme.subtext),
                    ),
                ]);
                items.push(ListItem::new(line));
            }
        }
    }

    let mut render_state = ListState::default();
    if !app.rows.is_empty() {
        render_state.select(Some(app.cursor));
    }

    // A full row count would need a second COUNT query; instead, a list that came back exactly
    // at the `limit` is reported as "500+" — it was truncated, and by how much doesn't matter.
    let capped = app.filter.limit == Some(app.entries.len() as u64);
    let total = if capped {
        format!("{}+ entries", app.entries.len())
    } else {
        entries_count(app.entries.len())
    };
    let shape = match app.grouping() {
        Grouping::Flat => "flat",
        Grouping::AppWindow => "tree",
        Grouping::Host => "by site",
    };
    let mut status = format!("{total} ({shape})");
    // No "(Esc clears)" here — the title is only ~half the screen wide and a long summary
    // would push it off the end. The footer advertises `Esc clear` whenever this is `Some`.
    if let Some(summary) = active_filter_summary(&app.filter, db::now(), &app.tab().categories) {
        status.push_str(&format!(" — {summary}"));
    }
    let title = Line::from(vec![
        Span::raw(" "),
        Span::styled(
            BRAND,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" │ ", Style::default().fg(theme.border)),
        Span::raw(status),
        Span::raw(" "),
    ]);
    let border_color = if app.focus == Pane::List {
        theme.accent
    } else {
        theme.border
    };
    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border_color))
                .title(title),
        )
        .highlight_style(Style::default().bg(theme.accent).fg(theme.bg));
    f.render_stateful_widget(list, area, &mut render_state);

    if app.rows.is_empty() {
        let state = list_empty_state(&app.filter, db::now(), app.tab());
        let hint = list_empty_hint(&state, &app.filter, db::now(), app.tab(), &app.tabs);
        draw_empty_state(f, area, &state, hint.as_deref(), theme);
    }
}

/// The dimmed line under the empty state. A list that matches nothing says how to widen it
/// in this front-end's keys: `Esc` clears the search and filters, a digit goes to the tab
/// that shows everything (if there is one, within the 1-9 the digits reach).
fn list_empty_hint(
    state: &clipborg_ipc::empty::EmptyState,
    filter: &ListFilter,
    now: i64,
    tab: &crate::config::ResolvedTab,
    tabs: &[crate::config::ResolvedTab],
) -> Option<String> {
    let searched = active_filter_summary(filter, now, &tab.categories).is_some();
    let all_tab = tabs
        .iter()
        .position(|t| t.categories.is_empty())
        .filter(|&i| i < 9)
        .map(|i| (i + 1).to_string());
    state.hint_with(
        searched,
        !tab.categories.is_empty(),
        Some("Esc"),
        all_tab.as_deref(),
    )
}

/// Which empty state the list is in. There is no "daemon not running" here: the TUI reads the
/// db itself, so an empty list only ever means nothing was copied or nothing matches.
fn list_empty_state(
    filter: &ListFilter,
    now: i64,
    tab: &crate::config::ResolvedTab,
) -> clipborg_ipc::empty::EmptyState {
    use clipborg_ipc::empty::{EmptyState, ListSource, describe_filter};
    let typed = active_filter_summary(filter, now, &tab.categories);
    let tab = (!tab.categories.is_empty()).then_some(tab.label.as_str());
    EmptyState::pick(ListSource::History, describe_filter(typed.as_deref(), tab))
}

/// The empty state, centred in the list pane's border: the title, and the hint dimmed below.
fn draw_empty_state(
    f: &mut ratatui::Frame,
    area: Rect,
    state: &clipborg_ipc::empty::EmptyState,
    hint: Option<&str>,
    theme: &Theme,
) {
    let mut lines = vec![Line::styled(state.title(), Style::default().fg(theme.fg))];
    if let Some(hint) = hint {
        lines.push(Line::styled(
            hint.to_string(),
            Style::default().fg(theme.subtext),
        ));
    }
    let inner = Block::default().borders(Borders::ALL).inner(area);
    let h = (lines.len() as u16).min(inner.height);
    let rect = Rect {
        y: inner.y + inner.height.saturating_sub(h) / 2,
        height: h,
        ..inner
    };
    f.render_widget(
        Paragraph::new(lines)
            .alignment(ratatui::layout::Alignment::Center)
            .wrap(Wrap { trim: true }),
        rect,
    );
}

impl App {
    fn bulk_active_for(&self, entry_idx: usize) -> bool {
        matches!(self.mode, Mode::BulkDelete)
            && self.bulk.selected.contains(&self.entries[entry_idx].id)
    }

    /// Scroll the detail pane by `delta` lines, clamped into `0..=detail_max_scroll`.
    /// `detail_max_scroll` is refreshed by `draw_detail` each frame, so the clamp can be one
    /// frame stale — the next draw re-applies it.
    fn detail_scroll_by(&mut self, delta: i32) {
        let max = self.detail_max_scroll as i32;
        self.detail_scroll = (self.detail_scroll as i32)
            .saturating_add(delta)
            .clamp(0, max) as u16;
    }

    /// Half page for Ctrl-d/u, matching vim's default `scroll` of half the window.
    fn detail_half_page(&self) -> i32 {
        (self.detail_view_height / 2).max(1) as i32
    }

    /// Full page for Ctrl-f/b and PageDown/PageUp, with vim's 2-line overlap.
    fn detail_full_page(&self) -> i32 {
        self.detail_view_height.saturating_sub(2).max(1) as i32
    }
}

fn draw_detail(f: &mut ratatui::Frame, area: Rect, app: &mut App) {
    let border_color = if app.focus == Pane::Detail {
        app.theme.accent
    } else {
        app.theme.border
    };
    let title = if app.focus == Pane::Detail {
        " detail (j/k ^d/^u ^f/^b g/G, Tab to list) "
    } else {
        " detail "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color))
        .title(title);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let fg = app.theme.fg;
    app.detail_view_height = inner.height;
    app.detail_max_scroll = 0;

    let Some(e) = app.selected_entry() else {
        f.render_widget(
            Paragraph::new("(no entry selected)").style(Style::default().fg(fg)),
            inner,
        );
        return;
    };

    // Clone everything needed out of `e` before touching `app.preview` mutably below —
    // `e` borrows `app` immutably via `selected_entry()`.
    let id = e.id;
    let kind = e.kind.clone();
    let category = e.category.clone();
    let image_path = e.image_path.clone();
    let preview_text = e.preview.clone();
    let pin_desc = match e.pin_mode.as_str() {
        "until" => format!(
            "until ({})",
            e.expires_at
                .map(|t| fmt_ts(t))
                .unwrap_or_else(|| "?".into())
        ),
        other => other.to_string(),
    };
    let category = match e.meta("subcategory") {
        Some(sub) => format!("{category} ({sub})"),
        None => category,
    };
    let mut lines = field_lines(
        &[
            vec![
                ("id", e.id.to_string()),
                ("kind", kind),
                ("category", category),
            ],
            vec![("app", display_app_class(e))],
            vec![("window", display_window_title(e))],
            vec![("source", e.source.clone()), ("pin", pin_desc)],
            vec![
                ("created", fmt_ts(e.created_at)),
                ("modified", fmt_ts(e.modified_at)),
                (
                    "used",
                    format!("{} (x{})", fmt_ts(e.last_used_at), e.use_count),
                ),
            ],
        ],
        inner.width,
    );
    // Metadata first: it is what the user wrote about the entry (or what its page says).
    let meta = meta_lines(e);
    if !meta.is_empty() {
        lines.splice(0..0, meta.into_iter().chain([Line::from("")]));
    }
    if let Some(ft) = &e.filetype {
        lines.push(Line::from(format!("filetype: {ft}")));
    }
    if let Some(fp) = &e.file_path {
        lines.push(Line::from(format!("file: {fp}")));
    }
    if let Some(lr) = &e.line_range {
        lines.push(Line::from(format!("lines: {lr}")));
    }
    if let Some(reg) = &e.register {
        lines.push(Line::from(format!("register: {reg}")));
    }
    lines.push(Line::from(""));

    let preview_image_path = match &app.preview {
        Some((pid, PreviewCache::Image(path))) if *pid == id => Some(path.clone()),
        _ => None,
    };
    let image_failed = matches!(
        &app.preview,
        Some((pid, PreviewCache::ImageFailed)) if *pid == id
    );

    if preview_image_path.is_some() || image_failed {
        let header_height = lines.len() as u16;
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(header_height), Constraint::Min(0)])
            .split(inner);
        f.render_widget(
            Paragraph::new(lines).style(Style::default().fg(fg)),
            chunks[0],
        );

        // The decode runs on a worker thread, so the first frame after selecting an image
        // shows "loading…" and the image itself lands a frame or two later.
        let preview = preview_image_path
            .as_deref()
            .map(|path| app.image_preview.get(id, path));
        match preview {
            Some(Preview::Ready(proto)) => {
                let widget = StatefulImage::default().resize(imagepreview::RESIZE);
                f.render_stateful_widget(widget, chunks[1], proto);
            }
            Some(Preview::Loading) => {
                f.render_widget(
                    Paragraph::new("loading image…").style(Style::default().fg(fg)),
                    chunks[1],
                );
            }
            Some(Preview::Failed) | None => {
                let path = image_path.unwrap_or(preview_text);
                f.render_widget(
                    Paragraph::new(format!("[{path}]")).style(Style::default().fg(fg)),
                    chunks[1],
                );
            }
        }
        return;
    }

    match &app.preview {
        Some((pid, PreviewCache::Markdown(text))) if *pid == id => {
            lines.extend(text.lines.iter().cloned());
        }
        Some((pid, PreviewCache::Highlighted(highlighted))) if *pid == id => {
            lines.extend(highlighted.iter().cloned());
        }
        Some((pid, PreviewCache::Plain(plain))) if *pid == id => {
            lines.extend(plain.iter().cloned());
        }
        Some((pid, PreviewCache::FileUnreadable(err))) if *pid == id => {
            lines.push(Line::styled(
                format!("(cannot preview: {err})"),
                Style::default().add_modifier(Modifier::ITALIC),
            ));
            lines.push(Line::from(preview_text));
        }
        _ => lines.push(Line::from(preview_text)),
    }

    let p = Paragraph::new(lines)
        .style(Style::default().fg(fg))
        .wrap(Wrap { trim: false });
    // Wrapped line count, not raw lines — `Wrap` inflates the total, and a raw count would
    // land `G` short of the real bottom. Clamp the scroll here too so a shrunk viewport or
    // shorter entry can't leave the offset pointing past the end.
    let total = p.line_count(inner.width).min(u16::MAX as usize) as u16;
    app.detail_max_scroll = total.saturating_sub(inner.height);
    app.detail_scroll = app.detail_scroll.min(app.detail_max_scroll);
    f.render_widget(p.scroll((app.detail_scroll, 0)), inner);
}

/// The detail pane's fixed `label: value` fields, one group per line. A group's pairs pack
/// into `width` columns two spaces apart, and a pair that would not fit starts the next
/// line — so a narrow pane wraps between pairs, never between a label and its value. A
/// single pair wider than the pane is left to the paragraph's own wrap. A field with no
/// value is left out, label and all.
fn field_lines(groups: &[Vec<(&str, String)>], width: u16) -> Vec<Line<'static>> {
    const SEP: &str = "  ";
    let width = usize::from(width);
    let mut out = Vec::new();
    for group in groups {
        let mut line = String::new();
        for (label, value) in group.iter().filter(|(_, v)| !v.trim().is_empty()) {
            let pair = format!("{label}: {value}");
            if !line.is_empty() {
                if Span::raw(line.as_str()).width() + SEP.len() + Span::raw(pair.as_str()).width()
                    <= width
                {
                    line.push_str(SEP);
                    line.push_str(&pair);
                    continue;
                }
                out.push(Line::from(std::mem::take(&mut line)));
            }
            line = pair;
        }
        if !line.is_empty() {
            out.push(Line::from(line));
        }
    }
    out
}

/// The status-bar prompt for typing a filter (list and bulk-delete); the buffer follows `: `.
const FILTER_PROMPT: &str = "filter (app:X cat:X kind:X pin:X tag:X sub:X expiring:24h)";

/// Status line while the prompt picker is open: the reason a greyed prompt was refused, else
/// the pick hint.
fn llm_picker_status(notice: Option<&str>) -> String {
    notice.unwrap_or("llm: pick a prompt").to_string()
}

fn draw_input_or_status(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let urgent = match &app.mode {
        Mode::ConfirmDelete { .. }
        | Mode::ConfirmDeleteAll { .. }
        | Mode::ConfirmLlmSend { .. } => true,
        Mode::LlmRun { failed, .. } => failed.is_some(),
        Mode::Normal => app.status_error,
        _ => false,
    };
    let line = match &app.mode {
        Mode::PendingZ => "z…  a=toggle fold  R=open all  M=close all".into(),
        Mode::Search(buf) => format!("search: {buf}"),
        Mode::Filter(buf) => {
            format!("{FILTER_PROMPT}: {buf}")
        }
        Mode::PinDuration { buf, .. } => format!("pin until (e.g. 24h, 30m): {buf}"),
        Mode::ConfirmDelete { label, .. } => format!("{label} (y/N)"),
        Mode::ConfirmLlmSend { question, .. } => question.clone(),
        Mode::ConfirmDeleteAll { count, typed, .. } => {
            format!(
                "type {count} or \"yes\" to delete {}: {typed}",
                entries_count(*count)
            )
        }
        Mode::ActionPicker { .. } => "select an action".into(),
        Mode::Registers { .. } => "select a register".into(),
        Mode::LlmPicker { notice, .. } => llm_picker_status(notice.as_deref()),
        Mode::LlmBackendPicker { .. } => {
            "llm: backend for this run only (config keeps its default)".into()
        }
        Mode::LlmDispatch { .. } => "llm: how should the edited prompt run?".into(),
        Mode::Help { .. } => "help".into(),
        Mode::LlmRun {
            title,
            stream,
            started,
            failed,
            buf,
            ..
        } => match stream {
            Some(_) => {
                const FRAMES: [&str; 6] = ["⠋", "⠙", "⠸", "⠴", "⠦", "⠇"];
                let i = (started.elapsed().as_millis() / 150) as usize % FRAMES.len();
                format!("{} llm: {title} running…", FRAMES[i])
            }
            None if failed.is_some() && buf.is_empty() => {
                "llm run failed — nothing was saved".into()
            }
            None if failed.is_some() => {
                "llm run failed — partial output, nothing is saved unless you press i".into()
            }
            None => "llm result — nothing is saved unless you press i".into(),
        },
        Mode::BulkDelete => match app.bulk.editing {
            BulkInput::Filter => format!("{FILTER_PROMPT}: {}", app.bulk.filter_buf),
            BulkInput::Search => format!("search: {}", app.bulk.search_buf),
            BulkInput::None => format!(
                "bulk delete: {} of {} selected",
                app.bulk.selected.len(),
                app.entries.len()
            ),
        },
        Mode::Normal => app.status.clone(),
    };
    let fg = if urgent {
        app.theme.urgent
    } else {
        app.theme.fg
    };
    f.render_widget(Paragraph::new(line).style(Style::default().fg(fg)), area);
}

/// Single-line, mode- and focus-aware key hints. It is deliberately *not* the full keymap —
/// that outgrew one line and now lives behind `?`. Hints are ordered most- to least-important
/// (the last one, the way out, aside); on a narrow terminal [`fit_hint`] drops what the user
/// can most afford to lose, in [`hint_drop_order`] where a mode has one.
fn footer_hint(app: &App) -> String {
    match &app.mode {
        Mode::Normal | Mode::PendingZ if app.focus == Pane::Detail => {
            "? help · ^d/^u ^f/^b page · g/G top/bottom · j/k scroll · Tab list · q quit".to_string()
        }
        Mode::Normal | Mode::PendingZ => {
            let mut s = String::from("? help · [ ] tabs");
            if active_filter_summary(&app.filter, db::now(), &app.tab().categories).is_some() {
                s.push_str(" · Esc clear");
            }
            // Wider than 80 columns: `hint_drop_order` says what goes first.
            s.push_str(" · Enter copy · / search · f filter · d/D delete · Tab detail · q quit");
            s
        }
        Mode::Search(_) => "Enter search · Esc cancel".into(),
        Mode::Filter(_) => "Enter apply · ^u clear · Esc cancel".into(),
        Mode::PinDuration { .. } => "Enter pin · Esc cancel".into(),
        Mode::ConfirmDelete { .. } => "y delete · any other key cancels".into(),
        Mode::ConfirmLlmSend { .. } => clipborg_ipc::SEND_CONFIRM_KEYS.into(),
        Mode::ConfirmDeleteAll { .. } => "Enter confirm · Esc cancel".into(),
        Mode::BulkDelete => match app.bulk.editing {
            BulkInput::Filter => "Enter apply · Esc cancel".into(),
            BulkInput::Search => "Enter search · Esc cancel".into(),
            BulkInput::None => {
                "Space select · a all · A none · / search · f filter · d delete selected · D delete all matching · Esc exit"
                    .into()
            }
        },
        Mode::ActionPicker { .. } | Mode::Registers { .. } => {
            "j/k move · Enter select · Esc cancel".into()
        }
        Mode::LlmPicker { .. } => {
            "Enter run · e edit first · t tmux · T foreground · h backend · Esc cancel".into()
        }
        Mode::LlmBackendPicker { .. } | Mode::LlmDispatch { .. } => {
            "j/k move · Enter select · Esc cancel".into()
        }
        Mode::LlmRun { stream, buf, .. } => match stream {
            Some(_) => "j/k ^d/^u scroll · Esc cancel the run".into(),
            None if buf.is_empty() => "Esc dismiss".into(),
            None => "c copy · i save as entry · j/k ^d/^u scroll · Esc dismiss".into(),
        },
        Mode::Help { .. } => "j/k ^d/^u scroll · Esc close".into(),
    }
}

/// Which list-pane hints a narrow terminal loses first. `/ search` and `f filter` are
/// conventional keys a user tries anyway; `Tab detail` is the only way to learn the detail
/// pane exists, so it goes last. Modes not listed drop from the end of the middle.
fn hint_drop_order(app: &App) -> &'static [&'static str] {
    match &app.mode {
        Mode::Normal | Mode::PendingZ if app.focus == Pane::List => &[
            "/ search",
            "f filter",
            "[ ] tabs",
            "Esc clear",
            "d/D delete",
            "Enter copy",
            "Tab detail",
        ],
        _ => &[],
    }
}

/// Fits a ` · `-separated hint line into `width` columns. The first hint (`? help`, or the
/// mode's main key) and the last (`q quit`, `Esc cancel`: the way out) always stay. Hints
/// in between go one at a time until the rest fits: those named in `drop_order` first, in
/// that order, then from the end of the middle, least important first. Only a width too
/// narrow for the first and last clips.
fn fit_hint(hint: &str, width: u16, drop_order: &[&str]) -> String {
    const SEP: &str = " · ";
    let width = usize::from(width);
    let fits = |s: &str| Span::raw(s).width() <= width;
    if fits(hint) {
        return hint.to_string();
    }
    let mut parts: Vec<&str> = hint.split(SEP).collect();
    let mut order = drop_order.iter();
    while parts.len() > 2 {
        let middle = 1..parts.len() - 1;
        let victim = order
            .by_ref()
            .find_map(|d| middle.clone().find(|&i| parts[i] == *d))
            .unwrap_or(parts.len() - 2);
        parts.remove(victim);
        let s = parts.join(SEP);
        if fits(&s) {
            return s;
        }
    }
    parts.join(SEP)
}

fn draw_help(f: &mut ratatui::Frame, area: Rect, app: &App) {
    f.render_widget(
        Paragraph::new(fit_hint(
            &footer_hint(app),
            area.width,
            hint_drop_order(app),
        ))
        .style(Style::default().fg(app.theme.subtext)),
        area,
    );
}

fn category_glyph(cat: &str) -> &'static str {
    match cat {
        "url" => "🔗",
        "color" => "🎨",
        "email" => "✉ ",
        "file-path" => "📁",
        "image-path" => "🖼 ",
        "code" => "💻",
        "files" => "🗂 ",
        "image" => "🖼 ",
        _ => "📝",
    }
}

/// If `e` is a `files` entry referencing exactly one item, or a `text`/`file-path` entry
/// that is itself a path, resolves it to an existing file on disk. Multi-file selections
/// (Dolphin/Nautilus cut of several files) are left unpreviewed — there's no single file to
/// show.
fn resolve_single_file_path(e: &Entry) -> Option<PathBuf> {
    let raw = match e.kind.as_str() {
        "files" => {
            let content = e.content.as_deref().unwrap_or(&e.preview);
            let mut lines = content.lines().filter(|l| !l.trim().is_empty());
            let first = lines.next()?;
            if lines.next().is_some() {
                return None;
            }
            first
        }
        "text" if e.category == "file-path" || e.category == "image-path" => {
            e.content.as_deref().unwrap_or(&e.preview)
        }
        _ => return None,
    };
    file_uri_to_path(raw.trim())
}

fn file_uri_to_path(s: &str) -> Option<PathBuf> {
    let s = s.strip_prefix("file://").unwrap_or(s);
    let decoded = crate::uri::percent_decode(s);
    let path = if let Some(rest) = decoded.strip_prefix("~/") {
        dirs::home_dir()?.join(rest)
    } else {
        PathBuf::from(decoded)
    };
    path.is_file().then_some(path)
}

fn is_markdown(e: &Entry) -> bool {
    matches!(e.filetype.as_deref(), Some("markdown") | Some("md"))
}

/// Cap on how much content gets markdown-parsed / syntax-highlighted for the detail-pane
/// preview. Generous (most entries are far smaller), but large pastes/files would otherwise
/// mean re-parsing hundreds of KB of text on every selection change.
const PREVIEW_MAX_BYTES: usize = 200_000;

/// Truncates `s` to at most `max_bytes`, ending on the last whole line that fits (see
/// [`whole_lines`]). Returns the possibly-truncated slice and whether truncation happened.
fn truncate_for_preview(s: &str, max_bytes: usize) -> (&str, bool) {
    if s.len() <= max_bytes {
        return (s, false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (whole_lines(&s[..end]), true)
}

/// A cut-off preview ends on its last full line, not mid-word: everything after the last
/// newline goes. Text with no newline at all (one huge line) is kept as it is.
fn whole_lines(s: &str) -> &str {
    match s.rfind('\n') {
        Some(i) => &s[..=i],
        None => s,
    }
}

/// Reads the head of a file for the preview: at most `cap` bytes of text, whether it was
/// cut, and the file's real size. Reading only `cap + 1` bytes keeps a multi-GB log or a
/// slow network mount from freezing the draw thread; the size comes from `metadata`.
///
/// A char split by the cap is dropped, not an error. Anything else that is not UTF-8 is
/// the same error `read_to_string` gave, so a binary file still says it cannot preview.
fn read_file_head(path: &std::path::Path, cap: usize) -> std::io::Result<(String, bool, u64)> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut buf = Vec::new();
    file.take(cap as u64 + 1).read_to_end(&mut buf)?;
    let truncated = buf.len() > cap;
    // Some files (procfs) report a size of 0; never claim fewer bytes than were read.
    let total = len.max(buf.len() as u64);
    buf.truncate(cap);
    let valid = match std::str::from_utf8(&buf) {
        Ok(_) => buf.len(),
        Err(e) if truncated && e.error_len().is_none() => e.valid_up_to(),
        Err(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "stream did not contain valid UTF-8",
            ));
        }
    };
    buf.truncate(valid);
    let text = String::from_utf8(buf).expect("validated above");
    Ok((text, truncated, total))
}

/// The line under a cut-off preview: how much of how much is on screen.
fn truncated_notice(shown_bytes: usize, total_bytes: usize) -> Line<'static> {
    Line::styled(
        format!(
            "… first {} of {}",
            humanize_bytes(shown_bytes),
            humanize_bytes(total_bytes)
        ),
        Style::default().add_modifier(Modifier::ITALIC),
    )
}

fn humanize_bytes(bytes: usize) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes}B")
    } else if b < KB * KB {
        format!("{:.1}KB", b / KB)
    } else {
        format!("{:.1}MB", b / (KB * KB))
    }
}

/// Clones every span's borrowed content into an owned `String` so the resulting `Text`
/// outlives the source string it was parsed from — needed to stash it in `App.preview`.
fn owned_text(text: ratatui::text::Text<'_>) -> ratatui::text::Text<'static> {
    ratatui::text::Text {
        lines: text
            .lines
            .into_iter()
            .map(|line| ratatui::text::Line {
                style: line.style,
                alignment: line.alignment,
                spans: line
                    .spans
                    .into_iter()
                    .map(|span| Span::styled(span.content.into_owned(), span.style))
                    .collect(),
            })
            .collect(),
        style: text.style,
        alignment: text.alignment,
    }
}

fn truncate(s: &str, max: usize) -> String {
    let s = s.replace('\n', "⏎");
    if s.chars().count() <= max {
        s
    } else {
        format!(
            "{}…",
            s.chars().take(max.saturating_sub(1)).collect::<String>()
        )
    }
}

/// `1 entry`, `0 entries`, `2 entries`: a count of entries as the status line and list
/// title say it.
fn entries_count(n: usize) -> String {
    if n == 1 {
        "1 entry".to_string()
    } else {
        format!("{n} entries")
    }
}

/// The bulk-delete confirm: `delete 1 selected entry?`, `delete 3 selected entries?` — the
/// wording the Quickshell confirm uses.
fn bulk_delete_label(n: usize) -> String {
    let noun = if n == 1 { "entry" } else { "entries" };
    format!("delete {n} selected {noun}?")
}

fn fmt_ts(ts: i64) -> String {
    crate::cli::age(ts) + " ago"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: i64, app: &str, win: &str) -> Entry {
        Entry {
            id,
            app_class: app.into(),
            window_title: win.into(),
            ..Default::default()
        }
    }

    /// SQL hands entries back grouped, so headers only appear on a group boundary.
    fn sample() -> Vec<Entry> {
        vec![
            entry(1, "firefox", "docs"),
            entry(2, "firefox", "docs"),
            entry(3, "firefox", "mail"),
            entry(4, "ghostty", "nvim"),
        ]
    }

    /// Url entries as `db::list` hands them back on the urls tab: already sorted into
    /// contiguous host groups, with the host recoverable from the preview alone.
    fn url_sample() -> Vec<Entry> {
        let url = |id: i64, u: &str| Entry {
            id,
            category: "url".into(),
            preview: u.into(),
            ..Default::default()
        };
        vec![
            url(1, "https://example.com/a"),
            url(2, "https://www.example.com/b"),
            url(3, "https://rust-lang.org/x"),
            Entry {
                id: 4,
                category: "url".into(),
                preview: "mailto:nope".into(),
                ..Default::default()
            },
        ]
    }

    #[test]
    fn flat_view_is_all_items() {
        let rows = build_rows(&sample(), Grouping::Flat, &TreeState::default());
        assert_eq!(
            rows,
            vec![Row::Item(0), Row::Item(1), Row::Item(2), Row::Item(3)]
        );
    }

    /// `www.` and the scheme are noise: two urls at the same site belong under one header.
    /// Anything with no parseable host still gets a group rather than vanishing.
    #[test]
    fn host_grouping_folds_www_and_keeps_unparseable_urls() {
        let rows = build_rows(&url_sample(), Grouping::Host, &TreeState::default());
        let headers: Vec<(&str, usize)> = rows
            .iter()
            .filter_map(|r| match r {
                Row::GroupHeader { label, count, .. } => Some((label.as_str(), *count)),
                _ => None,
            })
            .collect();
        assert_eq!(
            headers,
            vec![("example.com", 2), ("rust-lang.org", 1), (NO_HOST, 1)]
        );
    }

    /// A site header folds like any other node, and its key can't collide with an app's.
    #[test]
    fn host_groups_fold() {
        let mut tree = TreeState::default();
        tree.collapsed.insert(host_key("example.com"));
        let rows = build_rows(&url_sample(), Grouping::Host, &tree);
        let items = rows.iter().filter(|r| matches!(r, Row::Item(_))).count();
        assert_eq!(items, 2, "the two example.com items should be hidden");
    }

    /// The tab's category filter is the floor: a filter token that doesn't mention `cat:`
    /// narrows within the tab rather than escaping it.
    #[test]
    fn filter_tokens_inherit_the_tabs_categories() {
        let mut f = ListFilter::default();
        apply_filter_tokens(&mut f, "app:firefox", "image,image-path");
        assert_eq!(f.category.as_deref(), Some("image,image-path"));
        assert_eq!(f.app.as_deref(), Some("firefox"));

        // An explicit cat: token is the user overriding the tab on purpose.
        apply_filter_tokens(&mut f, "cat:url", "image,image-path");
        assert_eq!(f.category.as_deref(), Some("url"));
    }

    #[test]
    fn tree_headers_carry_group_counts() {
        let rows = build_rows(&sample(), Grouping::AppWindow, &TreeState::default());
        let counts: Vec<(&str, usize)> =
            rows.iter()
                .filter_map(|r| match r {
                    Row::AppHeader { label, count, .. }
                    | Row::WindowHeader { label, count, .. } => Some((label.as_str(), *count)),
                    _ => None,
                })
                .collect();
        assert_eq!(
            counts,
            vec![
                ("firefox", 3),
                ("docs", 2),
                ("mail", 1),
                ("ghostty", 1),
                ("nvim", 1),
            ]
        );
    }

    /// An nvim yank (empty app, source nvim) between two unattributed clips (empty app) is
    /// one SQL group but two display groups: "(unknown app)" gets one header, counted once.
    #[test]
    fn unknown_app_is_one_group_around_nvim() {
        let nvim = |id| Entry {
            source: "nvim".into(),
            file_path: Some("/src/a.rs".into()),
            ..entry(id, "", "")
        };
        let entries = vec![entry(1, "", ""), nvim(2), entry(3, "", "")];
        let rows = build_rows(&entries, Grouping::AppWindow, &TreeState::default());
        let shape: Vec<String> = rows
            .iter()
            .map(|r| match r {
                Row::AppHeader { label, count, .. } => format!("{label} ({count})"),
                Row::WindowHeader { label, count, .. } => format!("  {label} ({count})"),
                Row::Item(i) => format!("    #{}", entries[*i].id),
                _ => "?".into(),
            })
            .collect();
        assert_eq!(
            shape,
            [
                "(unknown app) (2)",
                "  (no title) (2)",
                "    #1",
                "    #3",
                "nvim (1)",
                "  a.rs (1)",
                "    #2",
            ]
        );
    }

    /// The count is of entries, not of emitted rows — collapsing a node must not zero it out.
    #[test]
    fn counts_survive_collapsed_nodes() {
        let mut tree = TreeState::default();
        tree.collapsed.insert("firefox".into());
        let rows = build_rows(&sample(), Grouping::AppWindow, &tree);
        let firefox = rows
            .iter()
            .find_map(|r| match r {
                Row::AppHeader { label, count, .. } if label == "firefox" => Some(*count),
                _ => None,
            })
            .unwrap();
        assert_eq!(firefox, 3);
        // ...and its 3 entries contribute no item rows while collapsed.
        assert_eq!(rows.iter().filter(|r| matches!(r, Row::Item(_))).count(), 1);
    }

    #[test]
    fn no_filter_summary_when_nothing_active() {
        let f = ListFilter {
            limit: Some(500),
            group_by: Some("app".into()),
            sort: Some("recent".into()),
            ..Default::default()
        };
        assert_eq!(active_filter_summary(&f, 1000, ""), None);
    }

    #[test]
    fn filter_summary_reads_back_as_typed() {
        let now = 1_000_000;
        let f = ListFilter {
            query: Some("rust".into()),
            app: Some("firefox".into()),
            pin_mode: Some("forever".into()),
            expiring_before: Some(now + 24 * 3600),
            ..Default::default()
        };
        assert_eq!(
            active_filter_summary(&f, now, "").as_deref(),
            Some("/rust app:firefox pin:forever expiring:24h")
        );
    }

    #[test]
    fn tag_filter_token() {
        let mut f = ListFilter::default();
        apply_filter_tokens(&mut f, "tag:work app:x sub:video", "");
        assert_eq!(f.tag.as_deref(), Some("work"));
        assert_eq!(f.subcategory.as_deref(), Some("video"));
        assert_eq!(
            active_filter_summary(&f, 0, "").as_deref(),
            Some("app:x tag:work sub:video")
        );
        apply_filter_tokens(&mut f, "app:x", "");
        assert_eq!(f.tag, None);
    }

    #[test]
    fn tag_filter_token_normalises_and_accumulates() {
        let mut f = ListFilter::default();
        apply_filter_tokens(&mut f, "tag:#Cats tag:Work,dogs tag:cats", "");
        assert_eq!(f.tag.as_deref(), Some("cats,work,dogs"));
        apply_filter_tokens(&mut f, "tag:#", "");
        assert_eq!(f.tag.as_deref(), Some("#"));
        apply_filter_tokens(&mut f, "tag:ok tag:#", "");
        assert_eq!(f.tag.as_deref(), Some("ok"));
    }

    #[test]
    fn row_text_is_bounded() {
        let tags: Vec<String> = (0..20).map(|i| format!("tag{i}")).collect();
        let (title, suffix) = row_text(&"t".repeat(200), &tags);
        assert!(title.chars().count() + suffix.chars().count() <= ROW_TEXT_MAX);
        assert!(suffix.chars().count() <= ROW_TAGS_MAX);
        let (title, suffix) = row_text("short", &["a".into()]);
        assert_eq!((title.as_str(), suffix.as_str()), ("short", " #a"));
    }

    #[test]
    fn blank_first_note_line_is_skipped() {
        let mut e = entry(1, "brave", "w");
        e.meta.insert("note".into(), "\n\nreal".into());
        let text: Vec<String> = meta_lines(&e).iter().map(|l| l.to_string()).collect();
        assert_eq!(text, vec!["note: real"]);
        e.meta.insert("note".into(), "  \n".into());
        assert!(meta_lines(&e).is_empty());
    }

    #[test]
    fn metadata_lines_and_tags() {
        let mut e = entry(1, "brave", "w");
        assert!(meta_lines(&e).is_empty());
        assert_eq!(tag_suffix(&e.tags), "");
        e.meta.insert("title".into(), "Kittens".into());
        e.meta.insert("note".into(), "one\ntwo".into());
        e.meta.insert("site".into(), "".into());
        e.tags = vec!["a".into(), "b".into()];
        let text: Vec<String> = meta_lines(&e).iter().map(|l| l.to_string()).collect();
        assert_eq!(
            text,
            vec!["Kittens", "note: one", "      two", "tags: #a #b"]
        );
    }

    #[test]
    fn llm_picker_status_shows_notice_over_hint() {
        assert_eq!(llm_picker_status(None), "llm: pick a prompt");
        assert_eq!(
            llm_picker_status(Some("llm: no provider")),
            "llm: no provider"
        );
    }

    /// TUI-08: a popup shorter than its list must scroll to keep the selection visible.
    #[test]
    fn popup_list_scrolls_to_selection_on_short_terminal() {
        use ratatui::{Terminal, backend::TestBackend};
        let c = ratatui::style::Color::Reset;
        let theme = Theme {
            bg: c,
            surface: c,
            fg: c,
            subtext: c,
            accent: c,
            urgent: c,
            border: c,
        };
        let regs: Vec<(String, String)> = (0..40)
            .map(|i| (format!("r{i:02}"), format!("body{i:02}")))
            .collect();
        let render = |selected: usize| {
            let mut t = Terminal::new(TestBackend::new(60, 12)).unwrap();
            t.draw(|f| draw_registers(f, f.area(), &regs, selected, &theme))
                .unwrap();
            let buf = t.backend().buffer().clone();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let top = render(0);
        assert!(top.contains("body00"), "{top}");
        let deep = render(35);
        assert!(deep.contains("body35"), "selection off-screen:\n{deep}");
        assert!(!deep.contains("body00"), "{deep}");
    }

    fn plain_theme() -> Theme {
        let c = ratatui::style::Color::Reset;
        Theme {
            bg: c,
            surface: c,
            fg: c,
            subtext: c,
            accent: c,
            urgent: c,
            border: c,
        }
    }

    fn screen(w: u16, h: u16, draw: impl FnOnce(&mut ratatui::Frame)) -> String {
        use ratatui::{Terminal, backend::TestBackend};
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(draw).unwrap();
        let buf = t.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// One remote provider, one loopback provider, one harness, a prompt on each.
    fn cue_config() -> crate::llm::LlmConfig {
        toml::from_str(
            r#"
            default_harness = "claude"
            [[harnesses]]
            id = "claude"
            argv = ["claude", "-p"]
            [[providers]]
            id = "anthropic"
            kind = "anthropic"
            api_key = "k"
            models = ["claude-haiku-4-5"]
            [[providers]]
            id = "ollama"
            kind = "openai"
            base_url = "http://127.0.0.1:11434/v1"
            api_key = "k"
            models = ["qwen3"]
            [[prompts]]
            id = "summarize"
            label = "Summarize"
            file = "s.md"
            api = "anthropic"
            [[prompts]]
            id = "explain"
            label = "Explain"
            file = "e.md"
            api = "ollama"
            [[prompts]]
            id = "rewrite"
            label = "Rewrite"
            file = "r.md"
            "#,
        )
        .unwrap()
    }

    /// TUI-11: every picker row and the run title say where the clip goes.
    #[test]
    fn llm_picker_and_run_title_show_backend_and_locality() {
        let cfg = cue_config();
        let theme = plain_theme();
        let prompts: Vec<_> = cfg.prompts.iter().map(|p| (p.clone(), None)).collect();
        let picker = screen(80, 10, |f| {
            draw_llm_picker(f, f.area(), &prompts, 0, &cfg, &theme)
        });
        println!("{picker}");
        assert!(
            picker.contains("Summarize — anthropic/claude-haiku-4-5 · remote"),
            "{picker}"
        );
        assert!(
            picker.contains("Explain — ollama/qwen3 · local"),
            "{picker}"
        );
        assert!(picker.contains("Rewrite — harness claude"), "{picker}");

        let choices = cfg.backends();
        let backends = screen(80, 10, |f| {
            draw_llm_backend_picker(
                f,
                f.area(),
                &choices,
                1,
                "anthropic/claude-haiku-4-5",
                &cfg,
                &theme,
            )
        });
        println!("{backends}");
        assert!(
            backends.contains("anthropic ▸ claude-haiku-4-5 (default) · remote"),
            "{backends}"
        );
        assert!(backends.contains("ollama ▸ qwen3 · local"), "{backends}");

        let backend = cfg.effective_backend(&cfg.prompts[0], None, None).unwrap();
        let title = format!("{} — {}", cfg.prompts[0].label, backend.cue().text());
        let mut scroll = 0;
        let run = screen(100, 10, |f| {
            draw_llm_run(
                f,
                f.area(),
                &title,
                "…",
                &mut scroll,
                None,
                None,
                false,
                None,
                &theme,
            )
        });
        println!("{run}");
        assert!(
            run.contains("Summarize — anthropic/claude-haiku-4-5 · remote"),
            "{run}"
        );
    }

    #[test]
    fn llm_send_asks_only_for_a_secret_leaving_the_machine() {
        let cfg = cue_config();
        let cue = |i: usize| cfg.prompt_cue(&cfg.prompts[i]).unwrap();
        let q = llm_send_question("Summarize", &cue(0), Some("gitlab-pat")).unwrap();
        println!("{q}");
        assert_eq!(
            q,
            "This clip looks like a credential (gitlab-pat). Send it to \
             anthropic/claude-haiku-4-5 · remote (Summarize)? (y/N)"
        );
        assert!(
            llm_send_question("Summarize", &cue(2), Some("gitlab-pat")).is_some(),
            "harness asks"
        );
        assert!(
            llm_send_question("Summarize", &cue(1), Some("gitlab-pat")).is_none(),
            "local doesn't"
        );
        assert!(
            llm_send_question("Summarize", &cue(0), None).is_none(),
            "clean clip doesn't"
        );
    }

    /// A provider/model too long for the popup: the model is cut with `…`, the locality
    /// (the part that says the clip leaves the machine) always shows.
    fn long_model_config() -> crate::llm::LlmConfig {
        toml::from_str(
            r#"
            [[providers]]
            id = "openrouter"
            kind = "openai"
            base_url = "https://openrouter.example/api/v1"
            api_key = "k"
            models = ["meta-llama/llama-3.3-70b-instruct-turbo-with-a-very-long-suffix"]
            [[prompts]]
            id = "summarize"
            label = "Summarize"
            file = "s.md"
            api = "openrouter"
            "#,
        )
        .unwrap()
    }

    #[test]
    fn a_long_model_is_cut_and_the_locality_still_shows() {
        let cfg = long_model_config();
        let theme = plain_theme();
        let prompts: Vec<_> = cfg.prompts.iter().map(|p| (p.clone(), None)).collect();
        let picker = screen(64, 9, |f| {
            draw_llm_picker(f, f.area(), &prompts, 0, &cfg, &theme)
        });
        println!("{picker}");
        let row = picker.lines().find(|l| l.contains("Summarize")).unwrap();
        assert!(row.contains("…"), "{picker}");
        assert!(row.contains(" · remote"), "{picker}");

        let choices = cfg.backends();
        let default = choices[0].key();
        let backends = screen(64, 9, |f| {
            draw_llm_backend_picker(f, f.area(), &choices, 0, &default, &cfg, &theme)
        });
        println!("{backends}");
        let row = backends.lines().find(|l| l.contains("API")).unwrap();
        assert!(row.contains("… (default) · remote"), "{backends}");

        let backend = cfg.effective_backend(&cfg.prompts[0], None, None).unwrap();
        let title = format!("{} — {}", cfg.prompts[0].label, backend.cue().text());
        let mut scroll = 0;
        let run = screen(70, 8, |f| {
            draw_llm_run(
                f,
                f.area(),
                &title,
                "",
                &mut scroll,
                None,
                None,
                false,
                Some("401 unauthorized"),
                &theme,
            )
        });
        println!("{run}");
        let top = run.lines().find(|l| l.contains("Summarize")).unwrap();
        assert!(top.contains("… · remote — run failed"), "{run}");
        assert!(run.contains("llm failed: 401 unauthorized"), "{run}");
    }

    #[test]
    fn the_run_title_keeps_its_locality() {
        let t = "Summarize — openrouter/some-very-long-model-name · remote";
        assert_eq!(fit_run_title(t, 200), t);
        let fitted = fit_run_title(t, 30);
        assert!(fitted.ends_with("… · remote"), "{fitted}");
        assert!(fitted.chars().count() <= 30, "{fitted}");
        // a harness says no locality: cut at the end
        let h = fit_run_title("Rewrite — harness a-very-long-harness-name", 20);
        assert!(h.ends_with('…'), "{h}");
    }

    /// The highlighted row takes the selection colours, so `remote` there is bold instead
    /// of `urgent`: it still stands out.
    #[test]
    fn remote_stays_marked_on_the_selected_row() {
        let theme = plain_theme();
        let sel = locality_span(crate::llm::Locality::Remote, true, &theme);
        assert!(sel.style.add_modifier.contains(Modifier::BOLD));
        let plain = locality_span(crate::llm::Locality::Remote, false, &theme);
        assert_eq!(plain.style.fg, Some(theme.urgent));
        let local = locality_span(crate::llm::Locality::Local, true, &theme);
        assert!(!local.style.add_modifier.contains(Modifier::BOLD));
    }

    fn tab(label: &str, categories: &str) -> crate::config::ResolvedTab {
        crate::config::ResolvedTab {
            id: label.to_lowercase(),
            label: label.into(),
            categories: categories.into(),
            by_host: false,
        }
    }

    /// POP-13/TUI: a blank list said nothing about why it was blank.
    #[test]
    fn empty_list_says_nothing_copied_or_what_did_not_match() {
        use clipborg_ipc::empty::EmptyState;
        let all = tab("All", "");
        let none = ListFilter::default();
        assert_eq!(list_empty_state(&none, 0, &all), EmptyState::NothingCopied);
        let typed = ListFilter {
            query: Some("kittens".into()),
            ..Default::default()
        };
        assert_eq!(
            list_empty_state(&typed, 0, &all).title(),
            "No clips match \"/kittens\""
        );
        // The tab's own category is the tab, not a typed filter: named once, as the tab.
        let images = tab("Images", "image,image_path");
        let on_tab = ListFilter {
            category: Some("image,image_path".into()),
            ..Default::default()
        };
        assert_eq!(
            list_empty_state(&on_tab, 0, &images).title(),
            "No clips match the images tab"
        );
        let both = ListFilter {
            query: Some("cat".into()),
            ..on_tab
        };
        assert_eq!(
            list_empty_state(&both, 0, &images).title(),
            "No clips match \"/cat\" in images"
        );
    }

    #[test]
    fn empty_state_is_centred_in_the_list_pane() {
        let theme = plain_theme();
        let state = list_empty_state(&ListFilter::default(), 0, &tab("All", ""));
        let s = screen(50, 9, |f| {
            draw_empty_state(f, f.area(), &state, state.hint(), &theme)
        });
        println!("{s}");
        let lines: Vec<&str> = s.lines().collect();
        assert!(lines[3].contains("Nothing copied yet"), "{s}");
        assert!(lines[4].contains("copy something"), "{s}");
        let title_col = lines[3].find('N').unwrap();
        assert!(title_col > 10, "not centred:\n{s}");
    }

    /// No match says how to widen the list, in the TUI's keys: Esc for the search, the digit
    /// of the tab that shows everything for the tab.
    #[test]
    fn no_match_says_how_to_widen_the_list() {
        let tabs = vec![tab("all", ""), tab("🖼 images", "image,image_path")];
        let both = ListFilter {
            query: Some("kittens".into()),
            category: Some("image,image_path".into()),
            ..Default::default()
        };
        let state = list_empty_state(&both, 0, &tabs[1]);
        let hint = list_empty_hint(&state, &both, 0, &tabs[1], &tabs);
        assert_eq!(hint.as_deref(), Some("Esc clears the search · 1 shows all"));
        let theme = plain_theme();
        let s = screen(60, 9, |f| {
            draw_empty_state(f, f.area(), &state, hint.as_deref(), &theme)
        });
        println!("{s}");
        assert!(s.contains("No clips match \"/kittens\" in images"), "{s}");
        assert!(s.contains("Esc clears the search · 1 shows all"), "{s}");
        // only a search, on the all tab: nothing to say about tabs
        let typed = ListFilter {
            query: Some("kittens".into()),
            ..Default::default()
        };
        let state = list_empty_state(&typed, 0, &tabs[0]);
        assert_eq!(
            list_empty_hint(&state, &typed, 0, &tabs[0], &tabs).as_deref(),
            Some("Esc clears the search")
        );
        // a tab with nothing in it, no all tab configured: no step to offer
        let only = vec![tabs[1].clone()];
        let on_tab = ListFilter {
            category: Some("image,image_path".into()),
            ..Default::default()
        };
        let state = list_empty_state(&on_tab, 0, &only[0]);
        assert_eq!(list_empty_hint(&state, &on_tab, 0, &only[0], &only), None);
    }

    fn llm_run(rx: std::sync::mpsc::Receiver<crate::llm::api::Delta>) -> Mode {
        Mode::LlmRun {
            title: "Summarize".into(),
            buf: String::new(),
            stream: Some(LlmStream {
                rx,
                cancel: Default::default(),
            }),
            scroll: 0,
            started: std::time::Instant::now(),
            insert_result: false,
            copy_result: true,
            inserted: None,
            copied: false,
            failed: None,
        }
    }

    fn draw_run(mode: &mut Mode) -> String {
        let theme = plain_theme();
        let Mode::LlmRun {
            title,
            buf,
            scroll,
            inserted,
            copied,
            failed,
            ..
        } = mode
        else {
            panic!("not an llm run");
        };
        screen(60, 10, |f| {
            draw_llm_run(
                f,
                f.area(),
                title,
                buf,
                scroll,
                None,
                *inserted,
                *copied,
                failed.as_deref(),
                &theme,
            )
        })
    }

    /// TUI-10: a failure with no output closed the dialog, leaving only a status line.
    #[test]
    fn llm_failure_without_output_keeps_the_dialog_and_shows_the_error() {
        use crate::llm::api::Delta;
        let (tx, rx) = std::sync::mpsc::channel();
        let mut mode = llm_run(rx);
        assert_eq!(drain_llm_run(&mut mode), RunEnd::NothingEnded);
        tx.send(Delta::Error("401 unauthorized".into())).unwrap();
        assert_eq!(
            drain_llm_run(&mut mode),
            RunEnd::Failed("401 unauthorized".into())
        );
        assert!(matches!(
            &mode,
            Mode::LlmRun { stream: None, failed: Some(m), .. } if m == "401 unauthorized"
        ));
        let s = draw_run(&mut mode);
        println!("{s}");
        assert!(s.contains("Summarize — run failed"), "{s}");
        assert!(s.contains("llm failed: 401 unauthorized"), "{s}");
    }

    /// TUI-10: with partial output, the title said "not inserted" as if the run had finished.
    #[test]
    fn llm_failure_with_partial_output_says_the_run_failed() {
        use crate::llm::api::Delta;
        let (tx, rx) = std::sync::mpsc::channel();
        let mut mode = llm_run(rx);
        tx.send(Delta::Text("The first half of".into())).unwrap();
        tx.send(Delta::Error("connection reset".into())).unwrap();
        assert!(matches!(drain_llm_run(&mut mode), RunEnd::Failed(_)));
        let s = draw_run(&mut mode);
        println!("{s}");
        assert!(s.contains("run failed"), "{s}");
        assert!(!s.contains("not inserted"), "{s}");
        assert!(s.contains("llm failed: connection reset"), "{s}");
        assert!(s.contains("The first half of"), "{s}");
    }

    #[test]
    fn a_clean_run_still_routes_its_output() {
        use crate::llm::api::Delta;
        let (tx, rx) = std::sync::mpsc::channel();
        let mut mode = llm_run(rx);
        tx.send(Delta::Text(" answer ".into())).unwrap();
        tx.send(Delta::Done).unwrap();
        assert_eq!(
            drain_llm_run(&mut mode),
            RunEnd::Output {
                text: "answer".into(),
                insert: false,
                copy: true
            }
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let mut mode = llm_run(rx);
        tx.send(Delta::Done).unwrap();
        assert_eq!(drain_llm_run(&mut mode), RunEnd::Empty);
    }

    /// The whole TUI, drawn with one selected entry. Never queries the terminal: the image
    /// picker is the half-block fallback.
    fn preview_screen(e: Entry, w: u16, h: u16) -> String {
        preview_screen_at(e, w, h, false)
    }

    /// `bottom` scrolls the detail pane to its end, where a truncation notice sits.
    fn preview_screen_at(e: Entry, w: u16, h: u16, bottom: bool) -> String {
        preview_screen_with(e, w, h, |app| {
            if bottom {
                // `draw_detail` clamps this to the real bottom.
                app.detail_scroll = u16::MAX;
            }
        })
    }

    /// [`preview_screen`] with `setup` run on the app just before the draw.
    fn preview_screen_with(mut e: Entry, w: u16, h: u16, setup: impl FnOnce(&mut App)) -> String {
        // Ages render relative to now; pin them so captures are stable.
        let t = db::now() - 3600;
        (e.created_at, e.modified_at, e.last_used_at) = (t, t, t);
        let picker = ratatui_image::picker::Picker::halfblocks();
        let mut app = App::new(&Config::default(), ImagePreview::with_picker(picker));
        app.theme = plain_theme();
        app.entries = vec![e];
        app.rebuild_rows();
        app.ensure_preview();
        setup(&mut app);
        screen(w, h, |f| draw(f, &mut app))
    }

    /// A plain-text clip a little over the preview cap. Fixture text only.
    fn plain_clip_over_the_cap() -> Entry {
        let line = "the quick brown fox jumps over the lazy dog\n";
        let content = line.repeat(PREVIEW_MAX_BYTES / line.len() + 10);
        Entry {
            id: 8,
            kind: "text".into(),
            category: "text".into(),
            preview: "the quick brown fox".into(),
            content: Some(content),
            source: "wayland".into(),
            pin_mode: "none".into(),
            app_class: "org.example.Notes".into(),
            window_title: "notes — draft".into(),
            ..Default::default()
        }
    }

    #[test]
    fn field_pairs_pack_and_wrap_between_pairs() {
        let groups = [
            vec![("id", "7".to_string()), ("kind", "text".to_string())],
            vec![
                ("created", "1h ago".to_string()),
                ("modified", "1h ago".to_string()),
            ],
        ];
        let text = |w| -> Vec<String> {
            field_lines(&groups, w)
                .iter()
                .map(ToString::to_string)
                .collect()
        };
        assert_eq!(
            text(40),
            ["id: 7  kind: text", "created: 1h ago  modified: 1h ago"]
        );
        assert_eq!(
            text(20),
            ["id: 7  kind: text", "created: 1h ago", "modified: 1h ago"]
        );
    }

    #[test]
    fn narrow_hint_bar_drops_the_middle_and_keeps_help_and_quit() {
        let hint = "? help · a one · b two · c three · q quit";
        assert_eq!(fit_hint(hint, 80, &[]), hint);
        assert_eq!(fit_hint(hint, 33, &[]), "? help · a one · b two · q quit");
        assert_eq!(fit_hint(hint, 20, &[]), "? help · q quit");
        // Too narrow for even the two: left for the paragraph to clip.
        assert_eq!(fit_hint(hint, 5, &[]), "? help · q quit");
        // A drop order goes first; a name not in the line is skipped; then the end.
        let order = ["a one", "missing", "? help"];
        assert_eq!(
            fit_hint(hint, 33, &order),
            "? help · b two · c three · q quit"
        );
        assert_eq!(fit_hint(hint, 25, &order), "? help · b two · q quit");
    }

    /// At 80 columns the list bar keeps `Tab detail` (the only hint that the detail pane
    /// exists), `Enter copy` and `d/D delete`, and gives up `/ search` and `f filter` first.
    #[test]
    fn list_hint_bar_at_80_columns_keeps_tab_detail() {
        for filtered in [false, true] {
            let s = preview_screen_with(three_line_clip(), 80, 24, |app| {
                if filtered {
                    app.filter.app = Some("firefox".into());
                }
            });
            let bar = s.lines().last().unwrap();
            assert!(bar.starts_with("? help · [ ] tabs"), "{bar}");
            assert!(bar.ends_with(" · Tab detail · q quit"), "{bar}");
            for kept in ["Enter copy", "d/D delete"] {
                assert!(bar.contains(kept), "{kept}: {bar}");
            }
            // Only as much goes as needs to: `f filter` fits until `Esc clear` joins.
            assert!(!bar.contains("/ search"), "{bar}");
            assert_eq!(bar.contains("f filter"), !filtered, "{bar}");
            assert_eq!(bar.contains("Esc clear"), filtered, "{bar}");
        }
    }

    /// An entry with no source and no pin mode shows neither label; with them, both show.
    #[test]
    fn empty_metadata_fields_are_hidden() {
        let s = preview_screen(three_line_clip(), 160, 48);
        assert!(!s.contains("source:"), "{s}");
        assert!(!s.contains("pin:"), "{s}");
        let mut e = three_line_clip();
        (e.source, e.pin_mode) = ("wayland".into(), "none".into());
        let s = preview_screen(e, 160, 48);
        assert!(s.contains("source: wayland  pin: none"), "{s}");

        let groups = [vec![("a", String::new()), ("b", " ".to_string())]];
        assert!(field_lines(&groups, 80).is_empty());
    }

    /// At 80 columns the detail pane is ~31 wide: every pair still reads on one row.
    #[test]
    fn detail_metadata_pairs_stay_whole_at_80_columns() {
        let s = preview_screen(three_line_clip(), 80, 24);
        for pair in ["category: text", "modified: 1h ago", "used: 1h ago (x0)"] {
            assert!(s.lines().any(|l| l.contains(pair)), "{pair} split:\n{s}");
        }
    }

    #[test]
    fn one_entry_is_singular() {
        assert_eq!(entries_count(0), "0 entries");
        assert_eq!(entries_count(1), "1 entry");
        assert_eq!(entries_count(2), "2 entries");
        assert_eq!(bulk_delete_label(1), "delete 1 selected entry?");
        assert_eq!(bulk_delete_label(2), "delete 2 selected entries?");
        let s = preview_screen(three_line_clip(), 80, 24);
        assert!(s.contains("│ 1 entry (flat) "), "{s}");
    }

    /// Prints every screen the detail-pane review looks at; run with `--nocapture` for the
    /// MR's captures. Assertions live in the per-behaviour tests.
    #[test]
    fn detail_pane_captures() {
        let file_body = "12:00:01 worker-3 processed batch 42 of the nightly import\n"
            .repeat(PREVIEW_MAX_BYTES / 59 + 50);
        let file = scratch("capture", file_body.as_bytes());
        let file_entry = Entry {
            id: 9,
            kind: "text".into(),
            category: "file-path".into(),
            preview: "/srv/example/nightly-import.log".into(),
            content: Some(file.to_string_lossy().into_owned()),
            source: "wayland".into(),
            pin_mode: "none".into(),
            ..Default::default()
        };
        let mut filtered = three_line_clip();
        filtered.source = "wayland".into();
        filtered.pin_mode = "none".into();
        for (w, h) in [(80, 24), (160, 48)] {
            let caps = [
                ("plain 3-line clip", preview_screen(filtered.clone(), w, h)),
                (
                    "plain clip over the cap, top",
                    preview_screen(plain_clip_over_the_cap(), w, h),
                ),
                (
                    "plain clip over the cap, bottom",
                    preview_screen_at(plain_clip_over_the_cap(), w, h, true),
                ),
                (
                    "file over the cap, top",
                    preview_screen(file_entry.clone(), w, h),
                ),
                (
                    "file over the cap, bottom",
                    preview_screen_at(file_entry.clone(), w, h, true),
                ),
                (
                    "empty source and pin",
                    preview_screen(three_line_clip(), w, h),
                ),
                (
                    "hint bar, list focus, filter active",
                    preview_screen_with(filtered.clone(), w, h, |app| {
                        app.filter.app = Some("firefox".into());
                    }),
                ),
                (
                    "hint bar, detail focus",
                    preview_screen_with(filtered.clone(), w, h, |app| {
                        app.focus = Pane::Detail;
                    }),
                ),
            ];
            for (label, s) in caps {
                println!("=== {label} — {w}x{h}\n{s}\n");
            }
        }
    }

    /// A text file a little over the preview cap, as a copied `file-path` entry.
    #[test]
    fn file_preview_over_the_cap_shows_the_head_and_the_real_size() {
        // removed on drop, so a failing assertion doesn't leave it behind
        let path = tempfile::Builder::new()
            .prefix("clipborg-preview-test-")
            .suffix(".log")
            .tempfile()
            .unwrap()
            .into_temp_path();
        let line = "12:00:01 worker-3 processed batch 42 of the nightly import\n";
        let body = line.repeat(PREVIEW_MAX_BYTES / line.len() + 50);
        std::fs::write(&path, &body).unwrap();
        let e = Entry {
            id: 9,
            kind: "text".into(),
            category: "file-path".into(),
            preview: path.to_string_lossy().into_owned(),
            content: Some(path.to_string_lossy().into_owned()),
            ..Default::default()
        };
        // The head ends on the last whole line under the cap.
        let shown = PREVIEW_MAX_BYTES / line.len() * line.len();
        let notice = format!(
            "… first {} of {}",
            humanize_bytes(shown),
            humanize_bytes(body.len())
        );
        for (w, h) in [(80, 24), (160, 48)] {
            let s = preview_screen_at(e.clone(), w, h, true);
            println!("--- file {w}x{h}\n{s}");
            let detail = detail_text(&s);
            assert!(detail.contains(&notice), "{notice} missing:\n{s}");
            assert!(
                detail.ends_with(&format!("nightly import {notice}")),
                "not cut at a line end:\n{s}"
            );
        }
    }

    /// The detail pane's text, rows joined and runs of spaces collapsed, so a check can
    /// span a line the pane wrapped.
    fn detail_text(screen: &str) -> String {
        screen
            .lines()
            .filter_map(|l| l.strip_suffix('│')?.rsplit('│').next())
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// A file holding `body`, removed when the guard drops — on a failed assertion too.
    fn scratch(tag: &str, body: &[u8]) -> tempfile::TempPath {
        let path = tempfile::Builder::new()
            .prefix(&format!("clipborg-head-test-{tag}-"))
            .suffix(".txt")
            .tempfile()
            .unwrap()
            .into_temp_path();
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn file_head_reads_at_most_the_cap_and_reports_the_real_size() {
        let path = scratch("big", &b"0123456789".repeat(10));
        let (text, truncated, total) = read_file_head(&path, 25).unwrap();
        assert_eq!(text, "0123456789012345678901234");
        assert!(truncated);
        assert_eq!(total, 100);

        let path = scratch("small", b"short\nfile\n");
        let (text, truncated, total) = read_file_head(&path, 25).unwrap();
        assert_eq!(
            (text.as_str(), truncated, total),
            ("short\nfile\n", false, 11)
        );
    }

    /// The cap can land inside a multi-byte char: that is a cut, not a binary file.
    #[test]
    fn file_head_cut_mid_char_drops_the_partial_char() {
        let path = scratch("mid", "ab€€€".as_bytes());
        let (text, truncated, total) = read_file_head(&path, 4).unwrap();
        assert_eq!((text.as_str(), truncated, total), ("ab", true, 11));
    }

    /// A binary file stays "cannot preview", as it was with `read_to_string`.
    #[test]
    fn file_head_of_a_binary_file_is_an_error() {
        let path = scratch("bin", &[0x50, 0x4b, 0x03, 0x04, 0xff, 0xfe, 0x00, 0x80]);
        let err = read_file_head(&path, 1000).unwrap_err();
        assert_eq!(err.to_string(), "stream did not contain valid UTF-8");
    }

    /// Fixture text only. Prints the screen so a run with `--nocapture` doubles as the
    /// before/after capture for review.
    fn three_line_clip() -> Entry {
        let content = "Shopping list for the weekend\nfresh basil and two lemons\nremember the picnic blanket";
        Entry {
            id: 7,
            kind: "text".into(),
            category: "text".into(),
            preview: "Shopping list for the weekend".into(),
            content: Some(content.into()),
            ..Default::default()
        }
    }

    #[test]
    fn plain_text_preview_shows_every_line() {
        let screens: Vec<String> = [(80, 24), (160, 48)]
            .into_iter()
            .map(|(w, h)| {
                let s = preview_screen(three_line_clip(), w, h);
                println!("--- plain {w}x{h}\n{s}");
                s
            })
            .collect();
        for s in screens {
            assert!(s.contains("fresh basil and two lemons"), "{s}");
            assert!(s.contains("remember the picnic blanket"), "{s}");
        }
    }

    #[test]
    fn plain_text_preview_is_truncated_with_the_usual_notice() {
        let line = "the quick brown fox jumps over the lazy dog\n";
        let content = line.repeat(PREVIEW_MAX_BYTES / line.len() + 10);
        let e = Entry {
            id: 8,
            kind: "text".into(),
            category: "text".into(),
            preview: "the quick brown fox".into(),
            content: Some(content.clone()),
            ..Default::default()
        };
        let (shown, truncated) = truncate_for_preview(&content, PREVIEW_MAX_BYTES);
        assert!(truncated);
        assert!(shown.ends_with(line), "cut mid-line");
        assert_eq!(shown.len(), PREVIEW_MAX_BYTES / line.len() * line.len());
        let mut app = App::new(
            &Config::default(),
            ImagePreview::with_picker(ratatui_image::picker::Picker::halfblocks()),
        );
        app.entries = vec![e.clone()];
        app.rebuild_rows();
        app.ensure_preview();
        let Some((_, PreviewCache::Plain(lines))) = &app.preview else {
            panic!("not a plain preview");
        };
        let last = lines.last().unwrap().to_string();
        assert_eq!(
            last,
            truncated_notice(shown.len(), content.len()).to_string()
        );
        assert_eq!(last, "… first 195.3KB of 195.7KB");
        assert_eq!(lines[lines.len() - 2].to_string(), line.trim_end());

        let notice = format!("{} {last}", line.trim_end());
        for (w, h) in [(80, 24), (160, 48)] {
            let s = preview_screen_at(e.clone(), w, h, true);
            assert!(detail_text(&s).ends_with(&notice), "{s}");
        }
    }

    /// One huge line has no line end to cut back to: it is cut at the cap.
    #[test]
    fn a_preview_with_no_newline_is_cut_at_the_cap() {
        let content = "x".repeat(50);
        assert_eq!(truncate_for_preview(&content, 20), (&content[..20], true));
        assert_eq!(whole_lines("ab\ncd"), "ab\n");
        assert_eq!(whole_lines("abcd"), "abcd");
    }

    /// The panic hook is process-wide but the terminal belongs to the TUI thread: a worker
    /// panicking (image decode, llm stream) must not restore it under a live TUI. Never
    /// touches the real terminal — the flag is only ever cleared by other threads here.
    #[test]
    fn terminal_restore_is_scoped_to_the_tui_thread() {
        install_panic_hook();
        TUI_ACTIVE.set(true);
        let worker = std::thread::spawn(|| panic!("worker thread panics (expected)"));
        assert!(worker.join().is_err());
        assert!(
            TUI_ACTIVE.get(),
            "a worker's panic restored the TUI thread's terminal"
        );
        std::thread::spawn(|| {
            restore_terminal();
            assert!(!TUI_ACTIVE.get());
        })
        .join()
        .unwrap();
        assert!(
            TUI_ACTIVE.get(),
            "another thread's restore disarmed this one"
        );
        TUI_ACTIVE.set(false);
    }

    /// Rows key on the `display_*` labels, so `h` (parent) and `zM` (top level) must too:
    /// an nvim yank or an untitled window has empty raw fields and a non-empty label.
    #[test]
    fn fold_keys_match_the_headers_rows_are_built_with() {
        let nvim = Entry {
            id: 1,
            source: "nvim".into(),
            file_path: Some("/src/main.rs".into()),
            ..Default::default()
        };
        let untitled = entry(2, "firefox", "");
        let entries = vec![nvim, untitled];
        let rows = build_rows(&entries, Grouping::AppWindow, &TreeState::default());
        let header_keys: Vec<&str> = rows
            .iter()
            .filter_map(|r| match r {
                Row::AppHeader { key, .. } | Row::WindowHeader { key, .. } => Some(key.as_str()),
                _ => None,
            })
            .collect();
        for e in &entries {
            let parent = parent_key(e, Grouping::AppWindow);
            assert!(
                header_keys.contains(&parent.as_str()),
                "{parent:?} not in {header_keys:?}"
            );
            let top = top_level_key(e, Grouping::AppWindow);
            assert!(
                header_keys.contains(&top.as_str()),
                "{top:?} not in {header_keys:?}"
            );
        }

        // zM with those keys actually folds both groups down to their app headers.
        let collapsed = TreeState {
            collapsed: entries
                .iter()
                .map(|e| top_level_key(e, Grouping::AppWindow))
                .collect(),
        };
        let rows = build_rows(&entries, Grouping::AppWindow, &collapsed);
        assert!(
            rows.iter().all(|r| matches!(
                r,
                Row::AppHeader {
                    collapsed: true,
                    ..
                }
            )),
            "not fully folded: {rows:?}"
        );
    }
}
