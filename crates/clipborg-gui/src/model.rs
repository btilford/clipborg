//! The list the popup shows, independent of GPUI: tabs, flat/tree row building, fold state,
//! cursor movement and bulk selection. A port of the QuickShell dialog's `rebuild()`,
//! `collapseOrUp()`, `expandOrInto()` & co., kept pure so it can be unit-tested.

use std::collections::{BTreeSet, HashSet};

use clipborg_ipc::empty::{EmptyState, ListSource, describe_filter};
use clipborg_ipc::{ConfigResp, Entry, ListReq, Register, Request};

/// A content-type tab. Same set, order and category lists as the QML dialog's `allTabs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tab {
    pub label: &'static str,
    /// Comma-list for the `list` op's `category`; empty = all.
    pub categories: &'static str,
    /// Tree mode on this tab groups by site (`group_by: "host"`), not by app.
    pub by_host: bool,
    /// Queries live nvim registers (`registers` op) instead of the db.
    pub registers: bool,
}

const fn tab(label: &'static str, categories: &'static str, by_host: bool, registers: bool) -> Tab {
    Tab {
        label,
        categories,
        by_host,
        registers,
    }
}

pub const ALL_TABS: [Tab; 9] = [
    tab("all", "", false, false),
    tab("text", "text", false, false),
    tab("code", "code", false, false),
    tab("urls", "url", true, false),
    tab("images", "image,image-path", false, false),
    tab("files", "files,file-path", false, false),
    tab("colors", "color", false, false),
    tab("emails", "email", false, false),
    tab("registers", "", false, true),
];

// `Clip` is much larger than the header variants; boxing it would save memory on a list
// capped at 100 rows and cost an indirection on every render. Not worth it.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum RowKind {
    Clip(Entry),
    Register(Register),
    HeaderApp,
    HeaderWindow,
    HeaderHost,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub kind: RowKind,
    /// Stable identity across requeries; selection is restored by it.
    pub key: String,
    pub label: String,
    pub sub: String,
    pub collapsed: bool,
}

impl Row {
    pub fn is_header(&self) -> bool {
        matches!(
            self.kind,
            RowKind::HeaderApp | RowKind::HeaderWindow | RowKind::HeaderHost
        )
    }

    pub fn clip(&self) -> Option<&Entry> {
        match &self.kind {
            RowKind::Clip(e) => Some(e),
            _ => None,
        }
    }
}

pub fn pin_badge(pin_mode: &str) -> &'static str {
    match pin_mode {
        "forever" => "📌",
        "until" => "⏳",
        "session" => "🕐",
        _ => "",
    }
}

fn clip_row(e: &Entry) -> Row {
    let badge = pin_badge(&e.pin_mode);
    let mut sub = String::new();
    if !badge.is_empty() {
        sub.push_str(badge);
        sub.push_str("  ");
    }
    // `video/youtube` says more than `url`
    sub.push_str(e.meta("subcategory").unwrap_or(&e.category));
    if e.use_count > 1 {
        sub.push_str(&format!("  ·  x{}", e.use_count));
    }
    if !e.tags.is_empty() {
        sub.push_str("  ·  ");
        sub.push_str(&crate::preview::tag_line(&e.tags));
    }
    Row {
        kind: RowKind::Clip(e.clone()),
        key: format!("id:{}", e.id),
        // its own title (or a fetched page title) reads better than the head of a URL
        label: e.title().unwrap_or(&e.preview).to_string(),
        sub,
        collapsed: false,
    }
}

/// The search box's filter words, and the text search that is left.
#[derive(Debug, Default, PartialEq)]
pub struct Search {
    pub query: String,
    pub tag: Option<String>,
    pub subcategory: Option<String>,
}

/// `tag:work sub:video rust docs` → query `"rust docs"`, tag `work`, subcategory `video`: a
/// `tag:` / `sub:` word filters, the rest is the text search. `tag:` follows the TUI's filter
/// and `list --tag`: each tag is normalised (`#` dropped, lowercased), several `tag:` words
/// accumulate, `tag:a,b` matches either, and when no tag is valid (a bare `tag:`) the filter
/// is still sent so it matches nothing, never everything. `sub:` is last-wins. The
/// QuickShell dialog's `splitSearch` (command.js) mirrors this.
pub fn split_search(text: &str) -> Search {
    let mut s = Search::default();
    let mut tags: Vec<String> = Vec::new();
    let mut bad: Option<String> = None;
    let mut words = Vec::new();
    for w in text.split_whitespace() {
        if let Some(v) = w.strip_prefix("tag:") {
            for part in v.split(',') {
                match clipborg_ipc::meta::normalize_tag(part) {
                    Some(t) if !tags.contains(&t) => tags.push(t),
                    Some(_) => {}
                    None => bad = Some(part.to_string()),
                }
            }
        } else if let Some(t) = w.strip_prefix("sub:") {
            if !t.is_empty() {
                s.subcategory = Some(t.to_string());
            }
        } else {
            words.push(w);
        }
    }
    s.tag = if tags.is_empty() {
        bad
    } else {
        Some(tags.join(","))
    };
    s.query = words.join(" ");
    s
}

fn register_row(r: &Register) -> Row {
    Row {
        kind: RowKind::Register(r.clone()),
        key: format!("reg:{}", r.register),
        label: r.preview.clone(),
        sub: format!("register  \"{}", r.register),
        collapsed: false,
    }
}

const NO_HOST: &str = "(no site)";

/// Hostname of a url, for the urls tab's site headers. Mirrors `categorize::host_of` in the
/// daemon and `hostOf` in the QML dialog (scheme, userinfo, port and a leading `www.`
/// dropped) so every front-end agrees on what counts as "the same site".
pub fn host_of(url: &str) -> Option<String> {
    let at = url.find("://")?;
    let rest = &url[at + 3..];
    let mut authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return None;
    }
    if let Some(cred) = authority.rfind('@') {
        authority = &authority[cred + 1..];
    }
    let host = if authority.starts_with('[') {
        // ipv6 literal: it ends at the bracket, anything after that is the port
        match authority.find(']') {
            Some(close) => &authority[..=close],
            None => authority,
        }
    } else {
        match authority.rfind(':') {
            Some(colon) if authority[colon + 1..].bytes().all(|b| b.is_ascii_digit()) => {
                &authority[..colon]
            }
            _ => authority,
        }
    };
    let host = host.to_lowercase();
    let host = host
        .strip_prefix("www.")
        .map(str::to_string)
        .unwrap_or(host);
    (!host.is_empty()).then_some(host)
}

fn host_key(preview: &str) -> String {
    format!(
        "host:{}",
        host_of(preview).unwrap_or_else(|| NO_HOST.into())
    )
}

fn window_key(app: &str, title: &str) -> String {
    format!("win:{app}|||{title}")
}

fn app_key(app: &str) -> String {
    format!("app:{app}")
}

/// "24h" / "30m" / "90s" / "2d" / "1w" → seconds; anything else is `None`.
pub fn parse_duration_secs(s: &str) -> Option<i64> {
    let s = s.trim();
    let unit = s.chars().last()?;
    let mult = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86400,
        'w' => 604800,
        _ => return None,
    };
    let n = &s[..s.len() - 1];
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    n.parse::<i64>().ok()?.checked_mul(mult)
}

/// What a click on a list row did, or wants done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    /// A header folded or unfolded.
    Folded,
    /// Bulk mode: the row's mark toggled. (Copying would close the popup mid-selection.)
    Toggled,
    /// A clip or register: the caller copies it and closes, as Enter does.
    Copy,
    /// Past the end (a stale click while the rows changed).
    Nothing,
}

#[derive(Debug, Default)]
pub struct Model {
    pub tabs: Vec<Tab>,
    pub tab_index: usize,
    pub tree_mode: bool,
    pub collapsed: HashSet<String>,
    pub entries: Vec<Entry>,
    pub registers: Vec<Register>,
    pub rows: Vec<Row>,
    pub cursor: Option<usize>,
    /// `Some` while bulk-delete mode is on; holds the selected ids.
    pub bulk: Option<BTreeSet<i64>>,
}

impl Model {
    pub fn new() -> Self {
        Self {
            tabs: ALL_TABS.to_vec(),
            ..Default::default()
        }
    }

    /// Drop the registers tab when the daemon says the capability is off — the same gate the
    /// QML dialog applies, so the two front-ends agree on `[features]`.
    pub fn apply_features(&mut self, cfg: &ConfigResp) {
        let current = self.tab().label;
        self.tabs = ALL_TABS
            .iter()
            .copied()
            .filter(|t| !t.registers || cfg.feature("registers"))
            .collect();
        self.tab_index = self
            .tabs
            .iter()
            .position(|t| t.label == current)
            .unwrap_or(0);
    }

    pub fn tab(&self) -> Tab {
        self.tabs[self.tab_index.min(self.tabs.len().saturating_sub(1))]
    }

    /// Returns true when the tab actually changed (the caller requeries).
    pub fn switch_tab(&mut self, i: usize) -> bool {
        if i >= self.tabs.len() || i == self.tab_index {
            return false;
        }
        self.tab_index = i;
        self.collapsed.clear();
        if let Some(sel) = self.bulk.as_mut() {
            sel.clear();
        }
        self.cursor = None;
        true
    }

    pub fn next_tab(&mut self) -> bool {
        let n = self.tabs.len();
        self.switch_tab((self.tab_index + 1) % n)
    }

    pub fn prev_tab(&mut self) -> bool {
        let n = self.tabs.len();
        self.switch_tab((self.tab_index + n - 1) % n)
    }

    /// The request this view needs: `registers` on that tab, else a `list`.
    pub fn query(&self, text: &str) -> Request {
        let tab = self.tab();
        if tab.registers {
            return Request::Registers;
        }
        let s = split_search(text);
        Request::List(ListReq {
            query: (!s.query.is_empty()).then_some(s.query),
            tag: s.tag,
            subcategory: s.subcategory,
            category: (!tab.categories.is_empty()).then(|| tab.categories.to_string()),
            limit: Some(100),
            group_by: self
                .tree_mode
                .then(|| if tab.by_host { "host" } else { "app" }.to_string()),
            ..Default::default()
        })
    }

    /// What the list pane says instead of rows, if anything: a down daemon replaces even a
    /// list of rows (they are stale, and acting on one would fail), otherwise only an empty
    /// list gets a message. `search` is the search box's text.
    pub fn empty_state(&self, search: &str, daemon_down: bool) -> Option<EmptyState> {
        if !daemon_down && !self.rows.is_empty() {
            return None;
        }
        let tab = self.tab();
        let tab_label = (!tab.categories.is_empty()).then_some(tab.label);
        let source = if daemon_down {
            ListSource::DaemonDown
        } else if tab.registers {
            ListSource::Registers
        } else {
            ListSource::History
        };
        Some(EmptyState::pick(
            source,
            describe_filter(Some(search), tab_label),
        ))
    }

    pub fn set_entries(&mut self, entries: Vec<Entry>) {
        self.entries = entries;
        self.rebuild();
    }

    pub fn set_registers(&mut self, registers: Vec<Register>) {
        self.registers = registers;
        self.rebuild();
    }

    pub fn current(&self) -> Option<&Row> {
        self.cursor.and_then(|i| self.rows.get(i))
    }

    pub fn current_clip(&self) -> Option<&Entry> {
        self.current().and_then(Row::clip)
    }

    /// Rebuild rows from the last response, keeping the cursor on the same item when it is
    /// still there.
    pub fn rebuild(&mut self) {
        let prev_key = self.current().map(|r| r.key.clone());
        let tab = self.tab();
        let mut out = Vec::new();

        if tab.registers {
            out.extend(self.registers.iter().map(register_row));
        } else if self.tree_mode && tab.by_host {
            // site -> url. One level, so no window-header equivalent.
            let mut prev: Option<String> = None;
            for e in &self.entries {
                let key = host_key(&e.preview);
                let collapsed = self.collapsed.contains(&key);
                if prev.as_deref() != Some(&key) {
                    out.push(Row {
                        kind: RowKind::HeaderHost,
                        label: key.trim_start_matches("host:").to_string(),
                        key: key.clone(),
                        sub: String::new(),
                        collapsed,
                    });
                    prev = Some(key);
                }
                if !collapsed {
                    out.push(clip_row(e));
                }
            }
        } else if self.tree_mode {
            let mut prev_app: Option<String> = None;
            let mut prev_win: Option<String> = None;
            for e in &self.entries {
                let ak = app_key(&e.app_class);
                let app_collapsed = self.collapsed.contains(&ak);
                if prev_app.as_deref() != Some(&ak) {
                    out.push(Row {
                        kind: RowKind::HeaderApp,
                        key: ak.clone(),
                        label: if e.app_class.is_empty() {
                            "(unknown app)".into()
                        } else {
                            e.app_class.clone()
                        },
                        sub: String::new(),
                        collapsed: app_collapsed,
                    });
                    prev_app = Some(ak);
                    prev_win = None;
                }
                if app_collapsed {
                    continue;
                }
                let wk = window_key(&e.app_class, &e.window_title);
                let win_collapsed = self.collapsed.contains(&wk);
                if prev_win.as_deref() != Some(&wk) {
                    out.push(Row {
                        kind: RowKind::HeaderWindow,
                        key: wk.clone(),
                        label: if e.window_title.is_empty() {
                            "(no title)".into()
                        } else {
                            e.window_title.clone()
                        },
                        sub: String::new(),
                        collapsed: win_collapsed,
                    });
                    prev_win = Some(wk);
                }
                if !win_collapsed {
                    out.push(clip_row(e));
                }
            }
        } else {
            out.extend(self.entries.iter().map(clip_row));
        }

        self.rows = out;
        self.cursor = prev_key
            .and_then(|k| self.rows.iter().position(|r| r.key == k))
            .or(if self.rows.is_empty() { None } else { Some(0) });
    }

    fn select_key(&mut self, key: &str) {
        if let Some(i) = self.rows.iter().position(|r| r.key == key) {
            self.cursor = Some(i);
        }
    }

    pub fn move_by(&mut self, delta: isize) {
        if self.rows.is_empty() {
            self.cursor = None;
            return;
        }
        let last = self.rows.len() as isize - 1;
        let cur = self.cursor.map(|c| c as isize).unwrap_or(-1);
        self.cursor = Some((cur + delta).clamp(0, last) as usize);
    }

    pub fn top(&mut self) {
        self.cursor = (!self.rows.is_empty()).then_some(0);
    }

    pub fn bottom(&mut self) {
        self.cursor = self.rows.len().checked_sub(1);
    }

    // ---- tree folding (Alt+H / Alt+L / Alt+R / Alt+M) ----

    pub fn collapse_or_up(&mut self) {
        let Some(row) = self.current().cloned() else {
            return;
        };
        if row.is_header() {
            if !row.collapsed {
                self.collapsed.insert(row.key.clone());
                self.rebuild();
                self.select_key(&row.key);
            } else if row.kind == RowKind::HeaderWindow {
                // folded window header: step out to its app header
                let app = row
                    .key
                    .trim_start_matches("win:")
                    .split("|||")
                    .next()
                    .unwrap_or("");
                self.select_key(&app_key(app));
            }
        } else if let RowKind::Clip(e) = &row.kind {
            // jump to the header this row sits under, whichever kind that is
            let key = if self.tab().by_host {
                host_key(&e.preview)
            } else {
                window_key(&e.app_class, &e.window_title)
            };
            self.select_key(&key);
        }
    }

    pub fn expand_or_into(&mut self) {
        let Some(row) = self.current().cloned() else {
            return;
        };
        if !row.is_header() {
            return;
        }
        if row.collapsed {
            self.collapsed.remove(&row.key);
            self.rebuild();
            self.select_key(&row.key);
        } else {
            self.move_by(1);
        }
    }

    pub fn expand_all(&mut self) {
        self.collapsed.clear();
        self.rebuild();
    }

    pub fn collapse_all(&mut self) {
        let by_host = self.tab().by_host;
        self.collapsed = self
            .entries
            .iter()
            .map(|e| {
                if by_host {
                    host_key(&e.preview)
                } else {
                    app_key(&e.app_class)
                }
            })
            .collect();
        self.rebuild();
    }

    pub fn toggle_tree(&mut self) {
        self.tree_mode = !self.tree_mode;
        self.collapsed.clear();
    }

    // ---- bulk delete (Ctrl+Shift+X) ----

    pub fn toggle_bulk(&mut self) {
        self.bulk = match self.bulk {
            Some(_) => None,
            None => Some(BTreeSet::new()),
        };
    }

    /// A mouse click on row `i`, the QML delegate's MouseArea: select it, then fold or unfold
    /// a header, toggle the mark in bulk mode, or ask the caller to copy and close.
    pub fn click(&mut self, i: usize) -> Click {
        let Some(row) = self.rows.get(i) else {
            return Click::Nothing;
        };
        let (header, collapsed) = (row.is_header(), row.collapsed);
        self.cursor = Some(i);
        if header {
            if collapsed {
                self.expand_or_into();
            } else {
                self.collapse_or_up();
            }
            Click::Folded
        } else if self.bulk.is_some() {
            self.bulk_toggle_current();
            Click::Toggled
        } else {
            Click::Copy
        }
    }

    pub fn bulk_toggle_current(&mut self) {
        let id = self.current_clip().map(|e| e.id);
        if let (Some(sel), Some(id)) = (self.bulk.as_mut(), id)
            && !sel.remove(&id)
        {
            sel.insert(id);
        }
    }

    pub fn bulk_select_all(&mut self) {
        let ids: BTreeSet<i64> = self
            .rows
            .iter()
            .filter_map(|r| r.clip().map(|e| e.id))
            .collect();
        if let Some(sel) = self.bulk.as_mut() {
            *sel = ids;
        }
    }

    pub fn bulk_clear(&mut self) {
        if let Some(sel) = self.bulk.as_mut() {
            sel.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(id: i64, app: &str, title: &str, preview: &str) -> Entry {
        Entry {
            id,
            app_class: app.into(),
            window_title: title.into(),
            preview: preview.into(),
            category: "text".into(),
            pin_mode: "none".into(),
            use_count: 1,
            ..Default::default()
        }
    }

    fn sample() -> Vec<Entry> {
        vec![
            e(1, "ghostty", "zsh", "a"),
            e(2, "ghostty", "zsh", "b"),
            e(3, "ghostty", "nvim", "c"),
            e(4, "firefox", "docs", "d"),
        ]
    }

    #[test]
    fn clicks_fold_headers_copy_rows_and_toggle_in_bulk() {
        let mut m = Model::new();
        m.tree_mode = true;
        m.set_entries(sample());
        // [app ghostty, win zsh, 1, 2, win nvim, 3, app firefox, win docs, 4]
        assert_eq!(m.rows[0].kind, RowKind::HeaderApp);
        assert_eq!(m.click(0), Click::Folded);
        assert!(m.rows[0].collapsed, "a click folds an open header");
        assert_eq!(m.rows.len(), 4, "ghostty's rows are hidden");
        assert_eq!(m.click(0), Click::Folded);
        assert!(!m.rows[0].collapsed, "and unfolds a folded one");
        assert_eq!(m.cursor, Some(0), "the header stays selected");

        assert_eq!(m.click(2), Click::Copy);
        assert_eq!(
            m.current_clip().unwrap().id,
            1,
            "a clip row is selected first"
        );

        m.toggle_bulk();
        assert_eq!(m.click(3), Click::Toggled);
        assert!(m.bulk.as_ref().unwrap().contains(&2));
        assert_eq!(m.click(3), Click::Toggled);
        assert!(m.bulk.as_ref().unwrap().is_empty());

        assert_eq!(m.click(99), Click::Nothing);
        assert_eq!(
            m.current_clip().unwrap().id,
            2,
            "a stale click changes nothing"
        );
    }

    #[test]
    fn flat_rows_and_cursor_preservation() {
        let mut m = Model::new();
        m.set_entries(sample());
        assert_eq!(m.rows.len(), 4);
        assert_eq!(m.cursor, Some(0));
        m.move_by(2);
        assert_eq!(m.current_clip().unwrap().id, 3);
        // A requery that drops the row above keeps the cursor on the same entry.
        m.set_entries(sample().into_iter().filter(|x| x.id != 1).collect());
        assert_eq!(m.current_clip().unwrap().id, 3);
        m.move_by(99);
        assert_eq!(m.current_clip().unwrap().id, 4);
        m.move_by(-99);
        assert_eq!(m.cursor, Some(0));
    }

    #[test]
    fn tree_rows_fold_and_unfold() {
        let mut m = Model::new();
        m.tree_mode = true;
        m.set_entries(sample());
        let kinds: Vec<_> = m.rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(
            kinds,
            [
                "app:ghostty",
                "win:ghostty|||zsh",
                "id:1",
                "id:2",
                "win:ghostty|||nvim",
                "id:3",
                "app:firefox",
                "win:firefox|||docs",
                "id:4",
            ]
        );
        // cursor on id:2 → Alt+H jumps to its window header, again folds it
        m.cursor = Some(3);
        m.collapse_or_up();
        assert_eq!(m.current().unwrap().key, "win:ghostty|||zsh");
        m.collapse_or_up();
        assert!(m.current().unwrap().collapsed);
        assert_eq!(m.rows.len(), 7);
        // folded window header: Alt+H steps out to the app header
        m.collapse_or_up();
        assert_eq!(m.current().unwrap().key, "app:ghostty");
        m.collapse_all();
        assert_eq!(m.rows.len(), 2);
        m.expand_or_into();
        assert_eq!(m.current().unwrap().key, "app:ghostty");
        assert!(!m.current().unwrap().collapsed);
        m.expand_all();
        assert_eq!(m.rows.len(), 9);
    }

    #[test]
    fn urls_tab_groups_by_host() {
        let mut m = Model::new();
        m.switch_tab(3);
        m.tree_mode = true;
        m.set_entries(vec![
            e(1, "firefox", "", "https://www.Example.com/a"),
            e(2, "firefox", "", "http://user@example.com:8080/b"),
            e(3, "firefox", "", "not a url"),
        ]);
        let keys: Vec<_> = m.rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(
            keys,
            ["host:example.com", "id:1", "id:2", "host:(no site)", "id:3"]
        );
        assert_eq!(
            m.query(""),
            Request::List(ListReq {
                category: Some("url".into()),
                limit: Some(100),
                group_by: Some("host".into()),
                ..Default::default()
            })
        );
    }

    #[test]
    fn host_of_matches_the_daemon() {
        assert_eq!(host_of("https://[::1]:80/x").as_deref(), Some("[::1]"));
        assert_eq!(
            host_of("https://a.b:notaport").as_deref(),
            Some("a.b:notaport")
        );
        assert_eq!(host_of("https:///x"), None);
        assert_eq!(host_of("mailto:x"), None);
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration_secs("24h"), Some(86400));
        assert_eq!(parse_duration_secs(" 30m "), Some(1800));
        assert_eq!(parse_duration_secs("1w"), Some(604800));
        assert_eq!(parse_duration_secs("h"), None);
        assert_eq!(parse_duration_secs("10"), None);
        assert_eq!(parse_duration_secs("-1h"), None);
    }

    #[test]
    fn bulk_selection() {
        let mut m = Model::new();
        m.set_entries(sample());
        m.toggle_bulk();
        m.bulk_toggle_current();
        assert!(m.bulk.as_ref().unwrap().contains(&1));
        m.bulk_toggle_current();
        assert!(!m.bulk.as_ref().unwrap().contains(&1));
        m.bulk_select_all();
        assert_eq!(m.bulk.as_ref().unwrap().len(), 4);
        m.bulk_clear();
        assert!(m.bulk.as_ref().unwrap().is_empty());
        m.toggle_bulk();
        assert!(m.bulk.is_none());
    }

    #[test]
    fn registers_tab_and_features() {
        let mut m = Model::new();
        assert_eq!(m.tabs.len(), 9);
        let cfg: ConfigResp =
            serde_json::from_value(serde_json::json!({"features": {"registers": false}})).unwrap();
        m.apply_features(&cfg);
        assert_eq!(m.tabs.len(), 8);
        assert!(m.tabs.iter().all(|t| !t.registers));
        let mut m = Model::new();
        m.switch_tab(8);
        assert_eq!(m.query("x"), Request::Registers);
    }

    #[test]
    fn tag_word_in_search() {
        assert_eq!(
            split_search("  rust  docs "),
            Search {
                query: "rust docs".into(),
                ..Default::default()
            }
        );
        assert_eq!(
            split_search("tag:work rust tag: sub:video"),
            Search {
                query: "rust".into(),
                tag: Some("work".into()),
                subcategory: Some("video".into()),
            }
        );
        // normalised like `:tag`, accumulated across words, and a bare `tag:` matches nothing
        let s = split_search("tag:#Work x tag:Rust,work");
        assert_eq!(s.query, "x");
        assert_eq!(s.tag.as_deref(), Some("work,rust"));
        assert_eq!(split_search("tag:").tag.as_deref(), Some(""));
        let m = Model::new();
        match m.query("tag:a,b x") {
            Request::List(r) => {
                assert_eq!(r.tag.as_deref(), Some("a,b"));
                assert_eq!(r.query.as_deref(), Some("x"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rows_show_title_and_tags() {
        let mut clip = e(1, "brave", "w", "https://example.com/x");
        assert_eq!(clip_row(&clip).label, "https://example.com/x");
        clip.meta.insert("title".into(), "Example".into());
        clip.tags = vec!["a".into(), "b".into()];
        let row = clip_row(&clip);
        assert_eq!(row.label, "Example");
        assert!(row.sub.ends_with("·  #a  #b"), "{}", row.sub);
    }

    /// POP-13: every reason for an empty list looked the same.
    #[test]
    fn empty_state_tells_the_reasons_apart() {
        let mut m = Model::new();
        m.set_entries(Vec::new());
        assert_eq!(m.empty_state("", false), Some(EmptyState::NothingCopied));
        assert_eq!(
            m.empty_state("tag:work kittens", false).unwrap().title(),
            "No clips match \"tag:work kittens\""
        );
        assert_eq!(m.empty_state("", true), Some(EmptyState::DaemonDown));

        let images = m.tabs.iter().position(|t| t.label == "images").unwrap();
        assert!(m.switch_tab(images));
        assert_eq!(
            m.empty_state("", false).unwrap().title(),
            "No clips match the images tab"
        );

        let regs = m.tabs.iter().position(|t| t.registers).unwrap();
        assert!(m.switch_tab(regs));
        m.set_registers(Vec::new());
        assert_eq!(m.empty_state("", false), Some(EmptyState::NoRegisters));
    }

    #[test]
    fn rows_need_no_empty_state_unless_the_daemon_is_down() {
        let mut m = Model::new();
        m.set_entries(sample());
        assert_eq!(m.empty_state("", false), None);
        assert_eq!(
            m.empty_state("", true),
            Some(EmptyState::DaemonDown),
            "stale rows give way to the daemon state"
        );
    }
}
