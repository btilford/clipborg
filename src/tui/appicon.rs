//! App identity -> Nerd Font glyph, for terminal front-ends.
//!
//! # Why a glyph and not the real icon
//!
//! The real icon of an app is a *platform* lookup: on Linux, app_id -> `.desktop`
//! entry -> `Icon=` -> icon theme; on macOS it'd be the `.app` bundle. Rendering
//! the result in a terminal means a graphics protocol (kitty/sixel, as
//! `imagepreview` already does) and degrades to unreadable mush on terminals that
//! only have half-blocks. A glyph costs nothing, renders in every terminal and
//! inside a tmux popup, and needs no per-row image cache.
//!
//! # Deliberately platform-free
//!
//! Everything here is a pure function of the app-identity string, so it stays
//! correct when the daemon grows non-wlroots window backends (see the
//! cross-platform work: X11 `_NET_ACTIVE_WINDOW`, macOS `NSWorkspace`). Those
//! backends only have to keep filling `app_class` with the platform's app
//! identity — reverse-DNS ids (`com.mitchellh.ghostty`, `com.apple.Safari`) and
//! bare ids (`firefox`) both normalize to the same key.
//!
//! Keep the freedesktop/`.desktop` lookup OUT of this module. If image icons
//! ever land in the TUI, they belong behind a separate platform-gated resolver;
//! this table remains the fallback for terminals that can't draw them.

use std::collections::HashMap;

use crate::config::Icons;

/// Glyph shown for an app with no builtin and no override.
const GENERIC: &str = "\u{f2d0}";

/// The shipped defaults. No builtin table will ever know every app, so this is a
/// starting point that `[icons.apps]` in config.toml overrides and extends — same
/// builtin-plus-user-merge shape as `actions::merged_actions`.
///
/// Keys must be in normalized form (see [`normalize`]).
fn builtin_glyphs() -> Vec<(&'static str, &'static str)> {
    vec![
        ("firefox", "\u{f269}"),
        ("librewolf", "\u{f269}"),
        ("zen", "\u{f269}"),
        ("chrome", "\u{f268}"),
        ("chromium", "\u{f268}"),
        ("brave-browser", "\u{f268}"),
        ("brave", "\u{f268}"),
        ("ghostty", "\u{f120}"),
        ("alacritty", "\u{f120}"),
        ("kitty", "\u{f120}"),
        ("wezterm", "\u{f120}"),
        ("foot", "\u{f120}"),
        ("konsole", "\u{f120}"),
        ("code", "\u{f1c9}"),
        ("codium", "\u{f1c9}"),
        ("vscodium", "\u{f1c9}"),
        ("nvim", "\u{e62b}"),
        ("neovim", "\u{e62b}"),
        ("vim", "\u{e62b}"),
        ("dolphin", "\u{f07b}"),
        ("nautilus", "\u{f07b}"),
        ("thunar", "\u{f07b}"),
        ("nemo", "\u{f07b}"),
        ("telegram", "\u{f1d8}"),
        ("telegramdesktop", "\u{f1d8}"),
        ("discord", "\u{f392}"),
        ("slack", "\u{f198}"),
        ("spotify", "\u{f1bc}"),
        ("obsidian", "\u{f02d}"),
        ("thunderbird", "\u{f0e0}"),
        ("mail", "\u{f0e0}"),
    ]
}

/// Most specific segment of a reverse-DNS app id, lowercased.
/// `com.mitchellh.ghostty` -> `ghostty`, `Firefox` -> `firefox`.
///
/// Trailing segments that name a *form factor* rather than the app are skipped:
/// `org.telegram.desktop` is Telegram, not "desktop", and matching the last
/// segment blindly would make every `*.desktop` id collide on one glyph.
///
/// Applied to config keys too, so a user can write either form.
fn normalize(app_class: &str) -> String {
    const FORM_FACTOR: [&str; 4] = ["desktop", "app", "client", "gui"];
    app_class
        .split('.')
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .filter(|s| !FORM_FACTOR.contains(&s.as_str()))
        .next_back()
        .unwrap_or_else(|| app_class.to_ascii_lowercase())
}

/// Builtin glyph table with `[icons]` config merged over it. Build once and reuse —
/// it is consulted per row, per frame.
#[derive(Debug, Clone)]
pub struct IconMap {
    glyphs: HashMap<String, String>,
    fallback: String,
}

impl Default for IconMap {
    fn default() -> Self {
        Self::new(&Icons::default())
    }
}

impl IconMap {
    pub fn new(cfg: &Icons) -> Self {
        let mut glyphs: HashMap<String, String> = builtin_glyphs()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        // User keys are normalized the same way app_class is, so `zed`,
        // `dev.zed.Zed` and `Zed` are one key and override the same builtin.
        for (app, glyph) in &cfg.apps {
            glyphs.insert(normalize(app), glyph.clone());
        }
        Self {
            glyphs,
            fallback: cfg.fallback.clone().unwrap_or_else(|| GENERIC.to_string()),
        }
    }

    /// Glyph for an app, or the fallback when nothing matches. `""` for an empty
    /// app id — the caller renders nothing rather than implying an app we don't know.
    pub fn glyph(&self, app_class: &str) -> &str {
        if app_class.is_empty() {
            return "";
        }
        self.glyphs
            .get(&normalize(app_class))
            .map(String::as_str)
            .unwrap_or(&self.fallback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn icons(pairs: &[(&str, &str)], fallback: Option<&str>) -> Icons {
        Icons {
            apps: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            fallback: fallback.map(String::from),
        }
    }

    #[test]
    fn strips_reverse_dns_and_case() {
        let m = IconMap::default();
        // the two forms the wlr toplevel protocol actually hands us
        assert_eq!(m.glyph("com.mitchellh.ghostty"), m.glyph("ghostty"));
        assert_eq!(m.glyph("Firefox"), m.glyph("firefox"));
        // a macOS bundle id normalizes the same way, without a code change
        assert_eq!(m.glyph("com.apple.Safari"), m.glyph("safari"));
    }

    #[test]
    fn form_factor_suffix_does_not_swallow_the_app_name() {
        // org.telegram.desktop must be Telegram, not "desktop" — otherwise every
        // reverse-DNS `*.desktop` id collides on one glyph.
        let m = IconMap::default();
        assert_eq!(m.glyph("org.telegram.desktop"), m.glyph("telegram"));
        assert_ne!(m.glyph("org.telegram.desktop"), m.glyph("org.kde.dolphin"));
    }

    #[test]
    fn config_overrides_builtin_and_adds_unknown_apps() {
        let m = IconMap::new(&icons(&[("ghostty", "G"), ("zed", "Z")], None));
        assert_eq!(m.glyph("com.mitchellh.ghostty"), "G"); // overridden
        assert_eq!(m.glyph("dev.zed.Zed"), "Z"); // added, matched via normalize
        assert_eq!(m.glyph("firefox"), "\u{f269}"); // untouched builtin
    }

    #[test]
    fn config_key_forms_are_interchangeable() {
        // writing the full reverse-DNS id must hit the same key as the bare one
        let m = IconMap::new(&icons(&[("com.example.Thing", "T")], None));
        assert_eq!(m.glyph("thing"), "T");
        assert_eq!(m.glyph("com.example.thing"), "T");
    }

    #[test]
    fn fallback_is_configurable_and_can_be_nothing() {
        assert_eq!(IconMap::default().glyph("app-nobody-has"), GENERIC);
        let m = IconMap::new(&icons(&[], Some("")));
        assert_eq!(m.glyph("app-nobody-has"), "");
    }

    #[test]
    fn empty_app_class_renders_nothing_regardless_of_fallback() {
        let m = IconMap::new(&icons(&[], Some("X")));
        assert_eq!(m.glyph(""), "");
    }
}
