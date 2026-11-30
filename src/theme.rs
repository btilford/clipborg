use ratatui::style::Color;

use crate::config::ThemeConfig;
use clipborg_ipc::theme::{Colors, Rgb};

/// Terminal-flavored theme tokens, mirroring quickshell's `Theme.qml` field set and
/// fallback semantics so the TUI and the shell bar read as the same palette.
///
/// The palette → token mapping is `clipborg_ipc::theme::Colors::resolve`, shared with the
/// GPUI front-end; this is only the ratatui adapter over it.
pub struct Theme {
    pub bg: Color,
    pub surface: Color,
    pub fg: Color,
    pub subtext: Color,
    pub accent: Color,
    pub urgent: Color,
    pub border: Color,
}

fn rgb(c: Rgb) -> Color {
    Color::Rgb(c.0, c.1, c.2)
}

impl From<Colors> for Theme {
    fn from(c: Colors) -> Self {
        Self {
            bg: rgb(c.bg),
            surface: rgb(c.surface),
            fg: rgb(c.fg),
            subtext: rgb(c.subtext),
            accent: rgb(c.accent),
            urgent: rgb(c.urgent),
            border: rgb(c.border),
        }
    }
}

impl Theme {
    /// Reads `~/.config/clipborg/colors.json` (wallust-generated, same shape as
    /// quickshell's `colors-quickshell.json`). Falls back to hardcoded defaults on any
    /// missing file / read / parse error — the TUI must never hard-fail on missing theming.
    pub fn load(cfg: &ThemeConfig) -> Self {
        let path = clipborg_ipc::theme::default_palette_path();
        Colors::load(path.as_deref(), cfg).ensure_aa().into()
    }
}
