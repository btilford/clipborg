//! What an empty history list says, and which of those things it says.
//!
//! One wording for the three front-ends: the TUI and the GPUI popup link this, and the
//! QuickShell dialog (QML, links nothing) duplicates these strings in `ClipboardDialog.qml`
//! next to a comment pointing back here. Change one, change the other.
//!
//! A blank list used to mean any of "nothing was ever copied", "the search matches nothing"
//! and "the daemon is down". Those need different next steps from the user, so each gets its
//! own centred message.

/// No clips at all, and nothing narrowing the list.
pub const NOTHING_COPIED: &str = "Nothing copied yet";
pub const NOTHING_COPIED_HINT: &str = "copy something and it shows up here";
/// The list query could not reach `clipborg.sock`. The GUIs only: the TUI reads the db itself.
pub const DAEMON_DOWN: &str = "clipborg daemon not running";
/// How to start it: the bare command first (it works everywhere), then the unit
/// `packaging/linux/clipborg.service` installs.
pub const DAEMON_DOWN_HINT: &str = "run clipborg daemon (or: systemctl --user start clipborg)";
/// The registers tab with nothing to show: there is no history to be empty, only nvim.
pub const NO_REGISTERS: &str = "No live nvim registers";
pub const NO_REGISTERS_HINT: &str = "is nvim running?";
/// The first query is still in flight. Shown only after [`LOADING_DELAY_MS`], so a fast
/// answer never flashes it.
pub const LOADING: &str = "Loading…";
pub const LOADING_DELAY_MS: u64 = 150;
/// Once shown, "Loading…" stays up at least this long, so an answer that lands just after
/// [`LOADING_DELAY_MS`] doesn't flash it for one frame.
pub const LOADING_MIN_MS: u64 = 300;

/// Whether "Loading…", shown `shown_ms_ago` (`None`: never shown), must stay up a while longer
/// even though the answer is in: see [`LOADING_MIN_MS`].
pub fn loading_held(shown_ms_ago: Option<u64>) -> bool {
    shown_ms_ago.is_some_and(|ms| ms < LOADING_MIN_MS)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmptyState {
    NothingCopied,
    /// The filter, already described by [`describe_filter`].
    NoMatch(String),
    DaemonDown,
    NoRegisters,
}

/// Where an empty list's rows would have come from, as far as its empty state cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListSource {
    /// Clipboard history, from a reachable daemon (or the TUI's own db read).
    History,
    /// The registers tab: live nvim registers, not history.
    Registers,
    /// The list query could not reach the daemon, whatever tab it was for.
    DaemonDown,
}

impl EmptyState {
    /// Which empty state an empty list is in. A dead daemon wins over everything: no filter
    /// change will bring rows back until it is started.
    pub fn pick(source: ListSource, filter: Option<String>) -> Self {
        match (source, filter) {
            (ListSource::DaemonDown, _) => Self::DaemonDown,
            (_, Some(f)) => Self::NoMatch(f),
            (ListSource::Registers, None) => Self::NoRegisters,
            (ListSource::History, None) => Self::NothingCopied,
        }
    }

    pub fn title(&self) -> String {
        match self {
            Self::NothingCopied => NOTHING_COPIED.into(),
            Self::NoMatch(f) => format!("No clips match {f}"),
            Self::DaemonDown => DAEMON_DOWN.into(),
            Self::NoRegisters => NO_REGISTERS.into(),
        }
    }

    /// The dimmed next step under the title. A no-match list has none here: its next step
    /// names the surface's own keys, see [`Self::hint_with`].
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Self::NothingCopied => Some(NOTHING_COPIED_HINT),
            Self::NoMatch(_) => None,
            Self::DaemonDown => Some(DAEMON_DOWN_HINT),
            Self::NoRegisters => Some(NO_REGISTERS_HINT),
        }
    }

    /// [`Self::hint`], plus a no-match list's [`no_match_hint`]: `searched` when a search
    /// narrows the list, `on_tab` when a category tab does, and the surface's keys.
    pub fn hint_with(
        &self,
        searched: bool,
        on_tab: bool,
        clear_search: Option<&str>,
        all_tab: Option<&str>,
    ) -> Option<String> {
        match self {
            Self::NoMatch(_) => no_match_hint(searched, on_tab, clear_search, all_tab),
            _ => self.hint().map(String::from),
        }
    }
}

/// How to widen a list that matches nothing, in one surface's keys: `Esc clears the search ·
/// 1 shows all`. `clear_search` is the key that clears the search, `None` where there is none
/// (the GUIs' search box is edited like any text); `all_tab` the key for the tab that shows
/// everything, `None` when there is no such tab. `None` when nothing narrows the list.
pub fn no_match_hint(
    searched: bool,
    on_tab: bool,
    clear_search: Option<&str>,
    all_tab: Option<&str>,
) -> Option<String> {
    let search = searched.then(|| match clear_search {
        Some(k) => format!("{k} clears the search"),
        None => "clear the search box".to_string(),
    });
    let tab = all_tab.filter(|_| on_tab).map(|k| format!("{k} shows all"));
    match (search, tab) {
        (Some(s), Some(t)) => Some(format!("{s} · {t}")),
        (s, t) => s.or(t),
    }
}

/// The `<filter>` in "No clips match <filter>": the typed search (quoted) and the tab it was
/// typed on. `tab` is `None` on a tab that shows everything. `None` when nothing narrows the
/// list.
///
/// The tab is named in one casing on every surface: lower case, without the label's leading
/// icon (`🖼 images` → `images`), as the GUIs' tab bars show it.
pub fn describe_filter(search: Option<&str>, tab: Option<&str>) -> Option<String> {
    let search = search.map(str::trim).filter(|s| !s.is_empty());
    let tab = tab.map(tab_name);
    match (search, tab) {
        (Some(s), Some(t)) => Some(format!("\"{s}\" in {t}")),
        (Some(s), None) => Some(format!("\"{s}\"")),
        (None, Some(t)) => Some(format!("the {t} tab")),
        (None, None) => None,
    }
}

/// A tab label as [`describe_filter`] names it: the leading icon dropped, trimmed, lower case,
/// every word kept.
///
/// The name starts at the first alphanumeric character, in any script: a TUI tab label is
/// user config, so `图片`, `עברית` and `١٢ x` must survive whole.
///
/// The QML dialog's `tabName` (`ClipboardDialog.qml`) can't use this rule: Qt's JS engine has
/// no working Unicode-class regex. It starts at the first ASCII digit or cased letter instead.
/// The two rules agree on QS's own tab labels, which are a fixed, hardcoded list; they do not
/// agree on every possible input (a label in a caseless script, or with non-ASCII digits).
fn tab_name(label: &str) -> String {
    label
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim()
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_filter_and_a_live_daemon_is_nothing_copied() {
        let s = EmptyState::pick(ListSource::History, None);
        assert_eq!(s, EmptyState::NothingCopied);
        assert_eq!(s.title(), "Nothing copied yet");
    }

    #[test]
    fn a_search_or_a_tab_is_no_match() {
        let f = describe_filter(Some(" foo "), None);
        assert_eq!(
            EmptyState::pick(ListSource::History, f).title(),
            "No clips match \"foo\""
        );
        let f = describe_filter(None, Some("Images"));
        assert_eq!(
            EmptyState::pick(ListSource::History, f).title(),
            "No clips match the images tab"
        );
        let f = describe_filter(Some("foo"), Some("Images"));
        assert_eq!(f.as_deref(), Some("\"foo\" in images"));
        assert!(EmptyState::pick(ListSource::History, f).hint().is_none());
    }

    #[test]
    fn whitespace_is_not_a_filter() {
        assert_eq!(describe_filter(Some("   "), None), None);
    }

    #[test]
    fn a_down_daemon_wins_and_says_how_to_start_it() {
        let f = describe_filter(Some("foo"), Some("Images"));
        let s = EmptyState::pick(ListSource::DaemonDown, f);
        assert_eq!(s, EmptyState::DaemonDown);
        assert_eq!(s.title(), "clipborg daemon not running");
        assert!(s.hint().unwrap().contains("clipborg daemon"));
    }

    #[test]
    fn the_registers_tab_without_a_search_asks_about_nvim() {
        assert_eq!(
            EmptyState::pick(ListSource::Registers, None),
            EmptyState::NoRegisters
        );
        let f = describe_filter(Some("a"), None);
        assert!(matches!(
            EmptyState::pick(ListSource::Registers, f),
            EmptyState::NoMatch(_)
        ));
    }

    /// One casing on every surface: the TUI passes its label with the icon (`🖼 images`),
    /// a user tab can be capitalised, the GUIs pass the bare lower-case name.
    #[test]
    fn the_tab_is_named_lower_case_without_its_icon() {
        for label in ["🖼 images", "Images", "images", "  ✉ Images "] {
            assert_eq!(
                describe_filter(None, Some(label)).as_deref(),
                Some("the images tab"),
                "{label}"
            );
        }
    }

    /// The cased-script cases were checked once, by hand, against the QML `tabName`; nothing
    /// in the repo runs that comparison. The caseless-script and non-ASCII-digit cases are
    /// TUI-only (user tab labels): the QML rule would drop them, and QS has no such label.
    #[test]
    fn tab_name_keeps_every_word_and_drops_the_icon() {
        for (label, name) in [
            ("🖼 images", "images"),
            ("Images", "images"),
            ("  ✉ Images ", "images"),
            ("⌨ registers", "registers"),
            ("🔗 My URLs", "my urls"),
            ("📝 2fa codes", "2fa codes"),
            ("ÉTÉ", "été"),
            ("🎨", ""),
            // user-configured TUI labels in caseless scripts and with non-ASCII digits
            ("图片", "图片"),
            ("עברית", "עברית"),
            ("中文 code", "中文 code"),
            ("١٢ x", "١٢ x"),
        ] {
            assert_eq!(tab_name(label), name, "{label}");
        }
    }

    #[test]
    fn no_match_says_how_to_widen_in_the_surfaces_keys() {
        let tui = |searched, on_tab| no_match_hint(searched, on_tab, Some("Esc"), Some("1"));
        assert_eq!(
            tui(true, true).as_deref(),
            Some("Esc clears the search · 1 shows all")
        );
        assert_eq!(tui(true, false).as_deref(), Some("Esc clears the search"));
        assert_eq!(tui(false, true).as_deref(), Some("1 shows all"));
        assert_eq!(tui(false, false), None);
        // the GUIs: no clear key, the search box is plain text
        assert_eq!(
            no_match_hint(true, true, None, Some("Alt+1")).as_deref(),
            Some("clear the search box · Alt+1 shows all")
        );
        // no all tab to go to: only the search part
        assert_eq!(
            no_match_hint(true, true, Some("Esc"), None).as_deref(),
            Some("Esc clears the search")
        );
        // through the state: a no-match list gets it, the others keep their own hint
        let f = describe_filter(Some("foo"), Some("images"));
        let s = EmptyState::pick(ListSource::History, f);
        assert_eq!(
            s.hint_with(true, true, Some("Esc"), Some("1")).as_deref(),
            Some("Esc clears the search · 1 shows all")
        );
        assert_eq!(
            EmptyState::NothingCopied
                .hint_with(false, false, Some("Esc"), Some("1"))
                .as_deref(),
            Some(NOTHING_COPIED_HINT)
        );
    }

    #[test]
    fn the_daemon_hint_leads_with_the_bare_command() {
        assert!(DAEMON_DOWN_HINT.starts_with("run clipborg daemon"));
        assert!(!DAEMON_DOWN_HINT.contains("  "), "no double space");
    }

    #[test]
    fn loading_once_shown_stays_up_a_minimum() {
        assert!(!loading_held(None), "never shown: nothing to hold");
        assert!(loading_held(Some(0)));
        assert!(loading_held(Some(LOADING_MIN_MS - 1)));
        assert!(!loading_held(Some(LOADING_MIN_MS)));
    }
}
