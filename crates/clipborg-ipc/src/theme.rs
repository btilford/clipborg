//! Theme tokens shared by every clipborg front-end: the `[theme]` config table the `config`
//! op serves, and the wallust-palette → colour mapping the TUI and the GUI both apply.
//!
//! Mirrors the QuickShell `Theme.qml` field set and fallback semantics (`fbBg`, `warmBase`,
//! `pinAccent`, ...) so the terminal, the GPUI window and the shell bar read as one palette.
//! The mapping lives here, not in either front-end, so the two can't disagree about which
//! wallust slot is the accent.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// The `[theme]` table. Served verbatim by the `config` op.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeConfig {
    /// Keep the warm ghostty bg/surface regardless of wallpaper (mirrors Theme.qml's warmBase).
    pub warm_base: bool,
    /// Pin the brand orange accent regardless of palette (mirrors Theme.qml's pinAccent).
    pub pin_accent: bool,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            warm_base: true,
            pin_accent: true,
        }
    }
}

/// An sRGB colour, 8 bits a channel. Each front-end converts this to its own colour type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// `#rrggbb` or `rrggbb`. Anything else is `None`, never a guess.
    pub fn parse_hex(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.strip_prefix('#').unwrap_or(s);
        if s.len() != 6 || !s.is_ascii() {
            return None;
        }
        let r = u8::from_str_radix(&s[0..2], 16).ok()?;
        let g = u8::from_str_radix(&s[2..4], 16).ok()?;
        let b = u8::from_str_radix(&s[4..6], 16).ok()?;
        Some(Self(r, g, b))
    }

    /// `0xRRGGBB`, the shape most GPU colour constructors take.
    pub fn to_u32(self) -> u32 {
        ((self.0 as u32) << 16) | ((self.1 as u32) << 8) | self.2 as u32
    }

    /// WCAG 2.x relative luminance, 0 (black) to 1 (white).
    pub fn luminance(self) -> f64 {
        let lin = |c: u8| {
            let c = f64::from(c) / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.0) + 0.7152 * lin(self.1) + 0.0722 * lin(self.2)
    }

    /// Linear blend towards `to`; `t` of 0 is `self`, 1 is `to`.
    fn mix(self, to: Rgb, t: f64) -> Rgb {
        let m = |a: u8, b: u8| (f64::from(a) + (f64::from(b) - f64::from(a)) * t).round() as u8;
        Rgb(m(self.0, to.0), m(self.1, to.1), m(self.2, to.2))
    }
}

/// WCAG 2.x contrast ratio between two colours, 1 (identical) to 21 (black on white).
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (a.luminance(), b.luminance());
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// WCAG AA for normal-size text.
pub const AA_TEXT: f64 = 4.5;

/// The smallest hint text, in px. Hints are secondary, not illegible.
pub const MIN_HINT_PX: f32 = 12.0;

/// Hint text size for a base `font_size`: two px under it, never under [`MIN_HINT_PX`].
pub fn hint_size(font_size: f32) -> f32 {
    (font_size - 2.0).max(MIN_HINT_PX)
}

/// List-row height for a base `font_size`. 44 at the default 13; grows with larger fonts so
/// two lines of text never clip, never shrinks below 44 (touch/pointer target).
pub fn row_height(font_size: f32) -> f32 {
    (font_size * 3.4).round().max(44.0)
}

/// Gap from the dialog top to an overlay panel (header + tab bar). 74 at the default 13; the
/// header icon and the tab bar both grow with the font, so the extra counts twice.
pub fn overlay_top(font_size: f32) -> f32 {
    74.0 + 2.0 * (font_size - 13.0).max(0.0)
}

/// Gap from the dialog bottom to an overlay panel (the status line). 22 at the default 13.
pub fn overlay_bottom(font_size: f32) -> f32 {
    22.0 + (font_size - 13.0).max(0.0)
}

/// One preview scroll step (a "line") for a base `font_size`. 40 at the default 13.
pub fn preview_line(font_size: f32) -> f32 {
    (font_size * 3.1).round().max(40.0)
}

// Fallback constants — same values as the dotfiles Theme.qml's fbBg/fbSurface/fbFg/fbAccent/
// fbUrgent (the ghostty + tmux palette), except FB_SUBTEXT, which is deliberately lighter than
// the dotfiles fbSubtext (#585555) to reach WCAG AA (4.5:1) on FB_BG and FB_SURFACE.
pub const FB_BG: Rgb = Rgb(0x1a, 0x08, 0x08);
pub const FB_SURFACE: Rgb = Rgb(0x2a, 0x10, 0x10);
pub const FB_FG: Rgb = Rgb(0xcd, 0xd6, 0xf4);
pub const FB_SUBTEXT: Rgb = Rgb(0x94, 0x8e, 0x8e);
pub const FB_ACCENT: Rgb = Rgb(0xff, 0x66, 0x00);
pub const FB_URGENT: Rgb = Rgb(0xff, 0xaa, 0x00);

/// A wallust `colors.json`: `background`, `foreground`, and `color0`..`color15`. Unknown
/// keys are kept (flattened) and ignored, so a wallust template that adds fields can't make
/// the whole file unreadable.
#[derive(Debug, Deserialize, Default, Clone)]
pub struct Palette {
    pub background: Option<String>,
    pub foreground: Option<String>,
    #[serde(flatten)]
    pub colors: HashMap<String, serde_json::Value>,
}

impl Palette {
    pub fn parse(json: &str) -> Option<Self> {
        serde_json::from_str(json).ok()
    }

    fn slot(&self, key: &str) -> Option<Rgb> {
        self.colors
            .get(key)
            .and_then(|v| v.as_str())
            .and_then(Rgb::parse_hex)
    }
}

/// The resolved colour tokens. Same set the TUI has always had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colors {
    pub bg: Rgb,
    pub surface: Rgb,
    pub fg: Rgb,
    pub subtext: Rgb,
    pub accent: Rgb,
    pub urgent: Rgb,
    pub border: Rgb,
}

impl Colors {
    pub fn fallback() -> Self {
        Self {
            bg: FB_BG,
            surface: FB_SURFACE,
            fg: FB_FG,
            subtext: FB_SUBTEXT,
            accent: FB_ACCENT,
            urgent: FB_URGENT,
            border: FB_ACCENT,
        }
    }

    /// Theme.qml's bindings, slot for slot:
    ///
    /// | token   | wallust slot  | overridden by        |
    /// |---------|---------------|----------------------|
    /// | bg      | `background`  | `warm_base` → fbBg   |
    /// | surface | `color0`      | `warm_base` → fbSurface |
    /// | fg      | `foreground`  | —                    |
    /// | subtext | `color8`      | —                    |
    /// | accent  | `color12`     | `pin_accent` → fbAccent |
    /// | urgent  | `color9`      | —                    |
    /// | border  | = accent      |                      |
    ///
    /// A missing or unparseable slot falls back per token, never for the whole palette.
    pub fn resolve(palette: Option<&Palette>, cfg: &ThemeConfig) -> Self {
        let fb = Self::fallback();
        let Some(p) = palette else { return fb };
        let hex = |s: &Option<String>| s.as_deref().and_then(Rgb::parse_hex);

        let bg = if cfg.warm_base {
            fb.bg
        } else {
            hex(&p.background).unwrap_or(fb.bg)
        };
        let surface = if cfg.warm_base {
            fb.surface
        } else {
            p.slot("color0").unwrap_or(fb.surface)
        };
        let fg = hex(&p.foreground).unwrap_or(fb.fg);
        let subtext = p.slot("color8").unwrap_or(fb.subtext);
        let accent = if cfg.pin_accent {
            fb.accent
        } else {
            p.slot("color12").unwrap_or(fb.accent)
        };
        let urgent = p.slot("color9").unwrap_or(fb.urgent);

        Self {
            bg,
            surface,
            fg,
            subtext,
            accent,
            urgent,
            border: accent,
        }
    }

    /// The palette guard. A `subtext` under [`AA_TEXT`] on `bg` or `surface` is lightened
    /// towards `fg` until it passes both, so hints stay readable whatever wallust produced.
    /// Deliberately separate from [`Colors::resolve`]: the slot mapping stays a pure mapping.
    /// If even `fg` can't reach the ratio (a very low-contrast palette) the subtext becomes
    /// `fg`: the best available, not a loop.
    pub fn ensure_aa(mut self) -> Self {
        let ok = |c: Rgb| {
            contrast_ratio(c, self.bg) >= AA_TEXT && contrast_ratio(c, self.surface) >= AA_TEXT
        };
        if ok(self.subtext) {
            return self;
        }
        for step in 1..=32 {
            let c = self.subtext.mix(self.fg, f64::from(step) / 32.0);
            if ok(c) {
                self.subtext = c;
                return self;
            }
        }
        self.subtext = self.fg;
        self
    }

    /// Read and resolve a palette file. Any missing file, read or parse error gives the
    /// fallback palette — no front-end may hard-fail on missing theming.
    pub fn load(path: Option<&std::path::Path>, cfg: &ThemeConfig) -> Self {
        let palette = path
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| Palette::parse(&t));
        Self::resolve(palette.as_ref(), cfg)
    }
}

/// `~/.config/clipborg/colors.json` — where the TUI has always read its wallust palette.
///
/// Uses `dirs::config_dir()` rather than `$XDG_CONFIG_HOME`, because that is what the TUI
/// shipped with; changing it here would silently move the file under existing users.
pub fn default_palette_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("clipborg/colors.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PALETTE: &str = r##"{
        "background": "#101010", "foreground": "#eeeeee",
        "color0": "#202020", "color8": "#808080", "color9": "#ff0000", "color12": "#0000ff",
        "wallpaper": "/some/path.png"
    }"##;

    #[test]
    fn missing_palette_is_the_fallback() {
        assert_eq!(
            Colors::resolve(None, &ThemeConfig::default()),
            Colors::fallback()
        );
    }

    #[test]
    fn warm_and_pinned_keep_the_brand_base_and_accent() {
        let p = Palette::parse(PALETTE).unwrap();
        let c = Colors::resolve(Some(&p), &ThemeConfig::default());
        assert_eq!(c.bg, FB_BG);
        assert_eq!(c.surface, FB_SURFACE);
        assert_eq!(c.accent, FB_ACCENT);
        assert_eq!(c.border, FB_ACCENT);
        // fg/subtext/urgent always follow the wallpaper, exactly as Theme.qml does.
        assert_eq!(c.fg, Rgb(0xee, 0xee, 0xee));
        assert_eq!(c.subtext, Rgb(0x80, 0x80, 0x80));
        assert_eq!(c.urgent, Rgb(0xff, 0, 0));
    }

    #[test]
    fn unpinned_follows_every_slot() {
        let p = Palette::parse(PALETTE).unwrap();
        let cfg = ThemeConfig {
            warm_base: false,
            pin_accent: false,
        };
        let c = Colors::resolve(Some(&p), &cfg);
        assert_eq!(c.bg, Rgb(0x10, 0x10, 0x10));
        assert_eq!(c.surface, Rgb(0x20, 0x20, 0x20));
        assert_eq!(c.accent, Rgb(0, 0, 0xff));
        assert_eq!(c.border, c.accent);
    }

    #[test]
    fn a_bad_slot_falls_back_alone() {
        let p = Palette::parse(r##"{"foreground": "nope", "color8": "#123456"}"##).unwrap();
        let c = Colors::resolve(Some(&p), &ThemeConfig::default());
        assert_eq!(c.fg, FB_FG);
        assert_eq!(c.subtext, Rgb(0x12, 0x34, 0x56));
    }

    #[test]
    fn contrast_ratio_known_pairs() {
        let (k, w) = (Rgb(0, 0, 0), Rgb(255, 255, 255));
        assert!((contrast_ratio(k, w) - 21.0).abs() < 1e-9);
        assert!((contrast_ratio(w, k) - 21.0).abs() < 1e-9);
        assert!((contrast_ratio(w, w) - 1.0).abs() < 1e-9);
        // #767676 on white is the canonical 4.54:1 AA pass.
        let r = contrast_ratio(Rgb(0x76, 0x76, 0x76), w);
        assert!((4.5..4.6).contains(&r), "{r}");
    }

    #[test]
    fn default_and_fallback_hints_pass_aa() {
        // GUI/QML defaults (Theme.qml, theme.rs): bg #11111b, surface #1e1e2e, subtext #9399b2.
        let sub = Rgb(0x93, 0x99, 0xb2);
        assert!(contrast_ratio(sub, Rgb(0x11, 0x11, 0x1b)) >= AA_TEXT);
        assert!(contrast_ratio(sub, Rgb(0x1e, 0x1e, 0x2e)) >= AA_TEXT);
        assert!(contrast_ratio(FB_SUBTEXT, FB_BG) >= AA_TEXT);
        assert!(contrast_ratio(FB_SUBTEXT, FB_SURFACE) >= AA_TEXT);
        // Still dimmer than fg, so hints read as secondary.
        assert!(contrast_ratio(FB_SUBTEXT, FB_BG) < contrast_ratio(FB_FG, FB_BG));
    }

    #[test]
    fn guard_lightens_a_low_contrast_subtext() {
        let p = Palette::parse(r##"{"color8": "#3a3030"}"##).unwrap();
        let raw = Colors::resolve(Some(&p), &ThemeConfig::default());
        assert!(contrast_ratio(raw.subtext, raw.surface) < AA_TEXT);
        let c = raw.ensure_aa();
        assert!(contrast_ratio(c.subtext, c.bg) >= AA_TEXT);
        assert!(contrast_ratio(c.subtext, c.surface) >= AA_TEXT);
        // Only subtext moves, and only towards fg.
        assert_eq!(
            Colors {
                subtext: raw.subtext,
                ..c
            },
            raw
        );
        assert!(c.subtext.luminance() > raw.subtext.luminance());
    }

    #[test]
    fn guard_leaves_a_passing_palette_alone() {
        let c = Colors::fallback();
        assert_eq!(c.ensure_aa(), c);
    }

    #[test]
    fn guard_gives_up_at_fg_when_fg_itself_is_dim() {
        let mut c = Colors::fallback();
        c.fg = Rgb(0x30, 0x20, 0x20);
        c.subtext = Rgb(0x28, 0x18, 0x18);
        assert_eq!(c.ensure_aa().subtext, c.fg);
    }

    #[test]
    fn geometry_follows_font_size() {
        assert_eq!(hint_size(13.0), 12.0);
        assert_eq!(hint_size(8.0), MIN_HINT_PX);
        assert_eq!(hint_size(20.0), 18.0);
        assert_eq!(row_height(13.0), 44.0);
        assert_eq!(preview_line(13.0), 40.0);
        assert!(row_height(8.0) >= 44.0 && preview_line(8.0) >= 40.0);
        assert!(row_height(32.0) > row_height(20.0));
        assert_eq!((overlay_top(13.0), overlay_bottom(13.0)), (74.0, 22.0));
        assert_eq!((overlay_top(8.0), overlay_bottom(8.0)), (74.0, 22.0));
        assert!(overlay_top(20.0) > 74.0 && overlay_bottom(20.0) > 22.0);
        assert!(row_height(20.0) >= 2.0 * 20.0 + 8.0);
    }

    #[test]
    fn hex_parsing_is_strict() {
        assert_eq!(Rgb::parse_hex("#ff6600"), Some(FB_ACCENT));
        assert_eq!(Rgb::parse_hex("ff6600"), Some(FB_ACCENT));
        assert_eq!(Rgb::parse_hex("#f60"), None);
        assert_eq!(Rgb::parse_hex("#ff660080"), None);
        assert_eq!(Rgb::parse_hex("#ééé"), None);
        assert_eq!(FB_ACCENT.to_u32(), 0xff6600);
    }
}
