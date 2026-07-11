use ratatui::style::Color;
use serde::Deserialize;
use std::collections::HashMap;

use crate::config::ThemeConfig;

/// Terminal-flavored theme tokens, mirroring quickshell's `Theme.qml` field set and
/// fallback semantics so the TUI and the shell bar read as the same palette.
pub struct Theme {
    pub bg: Color,
    pub surface: Color,
    pub fg: Color,
    pub subtext: Color,
    pub accent: Color,
    pub urgent: Color,
    pub border: Color,
}

// fallback constants — same values as Theme.qml's fbBg/fbSurface/fbFg/fbSubtext/fbAccent/fbUrgent
const FB_BG: Color = Color::Rgb(0x1a, 0x08, 0x08);
const FB_SURFACE: Color = Color::Rgb(0x2a, 0x10, 0x10);
const FB_FG: Color = Color::Rgb(0xcd, 0xd6, 0xf4);
const FB_SUBTEXT: Color = Color::Rgb(0x58, 0x55, 0x55);
const FB_ACCENT: Color = Color::Rgb(0xff, 0x66, 0x00);
const FB_URGENT: Color = Color::Rgb(0xff, 0xaa, 0x00);

#[derive(Deserialize, Default)]
struct Palette {
    background: Option<String>,
    foreground: Option<String>,
    #[serde(flatten)]
    colors: HashMap<String, String>,
}

impl Palette {
    fn color(&self, key: &str) -> Option<Color> {
        self.colors.get(key).and_then(|s| parse_hex(s))
    }
}

fn parse_hex(s: &str) -> Option<Color> {
    let s = s.strip_prefix('#').unwrap_or(s);
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some(Color::Rgb(r, g, b))
}

impl Theme {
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

    /// Reads `~/.config/clipvault/colors.json` (wallust-generated, same shape as
    /// quickshell's `colors-quickshell.json`). Falls back to hardcoded defaults on any
    /// missing file / read / parse error — the TUI must never hard-fail on missing theming.
    pub fn load(cfg: &ThemeConfig) -> Self {
        let fallback = Self::fallback();
        let path = match dirs::config_dir() {
            Some(d) => d.join("clipvault/colors.json"),
            None => return fallback,
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return fallback;
        };
        let Ok(palette) = serde_json::from_str::<Palette>(&text) else {
            return fallback;
        };

        let bg = if cfg.warm_base {
            fallback.bg
        } else {
            palette
                .background
                .as_deref()
                .and_then(parse_hex)
                .unwrap_or(fallback.bg)
        };
        let surface = if cfg.warm_base {
            fallback.surface
        } else {
            palette.color("color0").unwrap_or(fallback.surface)
        };
        let fg = palette
            .foreground
            .as_deref()
            .and_then(parse_hex)
            .unwrap_or(fallback.fg);
        let subtext = palette.color("color8").unwrap_or(fallback.subtext);
        let accent = if cfg.pin_accent {
            fallback.accent
        } else {
            palette.color("color12").unwrap_or(fallback.accent)
        };
        let urgent = palette.color("color9").unwrap_or(fallback.urgent);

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
}
