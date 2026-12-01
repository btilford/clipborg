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
/// How to start it, for the unit `packaging/linux/clipborg.service` installs or a bare run.
pub const DAEMON_DOWN_HINT: &str =
    "start it: systemctl --user start clipborg.service  (or run: clipborg daemon)";
/// The registers tab with nothing to show: there is no history to be empty, only nvim.
pub const NO_REGISTERS: &str = "No live nvim registers";
pub const NO_REGISTERS_HINT: &str = "is nvim running?";
/// The first query is still in flight. Shown only after [`LOADING_DELAY_MS`], so a fast
/// answer never flashes it.
pub const LOADING: &str = "Loading…";
pub const LOADING_DELAY_MS: u64 = 150;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmptyState {
    NothingCopied,
    /// The filter, already described by [`describe_filter`].
    NoMatch(String),
    DaemonDown,
    NoRegisters,
}

impl EmptyState {
    /// Which empty state an empty list is in. A dead daemon wins over everything: no filter
    /// change will bring rows back until it is started.
    pub fn pick(daemon_down: bool, registers_tab: bool, filter: Option<String>) -> Self {
        match (daemon_down, filter) {
            (true, _) => Self::DaemonDown,
            (false, Some(f)) => Self::NoMatch(f),
            (false, None) if registers_tab => Self::NoRegisters,
            (false, None) => Self::NothingCopied,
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

    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Self::NothingCopied => Some(NOTHING_COPIED_HINT),
            Self::NoMatch(_) => None,
            Self::DaemonDown => Some(DAEMON_DOWN_HINT),
            Self::NoRegisters => Some(NO_REGISTERS_HINT),
        }
    }
}

/// The `<filter>` in "No clips match <filter>": the typed search (quoted) and the tab it was
/// typed on. `tab` is `None` on a tab that shows everything. `None` when nothing narrows the
/// list.
pub fn describe_filter(search: Option<&str>, tab: Option<&str>) -> Option<String> {
    let search = search.map(str::trim).filter(|s| !s.is_empty());
    match (search, tab) {
        (Some(s), Some(t)) => Some(format!("\"{s}\" in {t}")),
        (Some(s), None) => Some(format!("\"{s}\"")),
        (None, Some(t)) => Some(format!("the {t} tab")),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_filter_and_a_live_daemon_is_nothing_copied() {
        let s = EmptyState::pick(false, false, None);
        assert_eq!(s, EmptyState::NothingCopied);
        assert_eq!(s.title(), "Nothing copied yet");
    }

    #[test]
    fn a_search_or_a_tab_is_no_match() {
        let f = describe_filter(Some(" foo "), None);
        assert_eq!(
            EmptyState::pick(false, false, f).title(),
            "No clips match \"foo\""
        );
        let f = describe_filter(None, Some("Images"));
        assert_eq!(
            EmptyState::pick(false, false, f).title(),
            "No clips match the Images tab"
        );
        let f = describe_filter(Some("foo"), Some("Images"));
        assert_eq!(f.as_deref(), Some("\"foo\" in Images"));
        assert!(EmptyState::pick(false, false, f).hint().is_none());
    }

    #[test]
    fn whitespace_is_not_a_filter() {
        assert_eq!(describe_filter(Some("   "), None), None);
    }

    #[test]
    fn a_down_daemon_wins_and_says_how_to_start_it() {
        let f = describe_filter(Some("foo"), Some("Images"));
        let s = EmptyState::pick(true, true, f);
        assert_eq!(s, EmptyState::DaemonDown);
        assert_eq!(s.title(), "clipborg daemon not running");
        assert!(s.hint().unwrap().contains("clipborg daemon"));
    }

    #[test]
    fn the_registers_tab_without_a_search_asks_about_nvim() {
        assert_eq!(EmptyState::pick(false, true, None), EmptyState::NoRegisters);
        let f = describe_filter(Some("a"), None);
        assert!(matches!(
            EmptyState::pick(false, true, f),
            EmptyState::NoMatch(_)
        ));
    }
}
