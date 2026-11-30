//! The popup's design tokens: the QuickShell `Theme.qml` set (bg, surface, surfaceOpacity,
//! fg, subtext, accent, radius, pad, fontSize, fontUi, fontMono, animMed) plus `urgent`, with
//! Theme.qml's defaults.
//!
//! Three layers, later wins:
//!
//! 1. **Defaults** — `examples/quickshell/Clipborg/Theme.qml`, value for value.
//! 2. **wallust** — a `colors.json` palette, mapped by `clipborg_ipc::theme::Colors::resolve`:
//!    the same mapping, warm pins and per-slot fallbacks as the TUI and the dotfiles
//!    Theme.qml. Watched, so a wallpaper switch repaints the open window.
//! 3. **`gui.toml` `[theme]`** — any token set explicitly, for people who want a fixed look.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use clipborg_ipc::theme::{Colors, Palette, Rgb, ThemeConfig};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq)]
pub struct Tokens {
    pub bg: Rgb,
    pub surface: Rgb,
    /// Alpha of the dialog frame. Below 1 the window behind shows through, through `backdrop`.
    pub surface_opacity: f32,
    pub fg: Rgb,
    pub subtext: Rgb,
    pub accent: Rgb,
    pub urgent: Rgb,
    pub radius: f32,
    pub pad: f32,
    pub font_size: f32,
    pub font_ui: String,
    pub font_mono: String,
    /// Backdrop fade, in ms. Carried for parity; the prototype doesn't animate yet.
    pub anim_med: u32,
    /// What shows through a translucent frame. Not a Theme.qml token: the QML dialog gets blur
    /// from a compositor rule instead. Only matters when `surface_opacity < 1`.
    pub backdrop: Backdrop,
    /// The header icon: a variant name from `icons::names()`, or `"none"`.
    pub icon: String,
}

/// The window backdrop behind a translucent frame — GPUI's `WindowBackgroundAppearance`,
/// minus `Opaque` (that's `surface_opacity = 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Backdrop {
    /// Plain alpha: the desktop shows through unblurred.
    None,
    /// Compositor blur. Wayland: `ext-background-effect-v1`, else KDE blur. macOS:
    /// `NSVisualEffectView`. Windows: GPUI's blur-behind. X11: whatever the compositor does.
    #[default]
    Blur,
    /// Windows 11 Mica; `Blur` everywhere else.
    Mica,
    /// Windows 11 Mica Alt; `Blur` everywhere else.
    MicaAlt,
}

impl Backdrop {
    pub const ALL: [Backdrop; 4] = [
        Backdrop::None,
        Backdrop::Blur,
        Backdrop::Mica,
        Backdrop::MicaAlt,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Backdrop::None => "none",
            Backdrop::Blur => "blur",
            Backdrop::Mica => "mica",
            Backdrop::MicaAlt => "mica-alt",
        }
    }
}

impl Tokens {
    fn contrast_guarded_subtext(&self) -> Rgb {
        clipborg_ipc::theme::Colors {
            bg: self.bg,
            surface: self.surface,
            fg: self.fg,
            subtext: self.subtext,
            accent: self.accent,
            urgent: self.urgent,
            border: self.accent,
        }
        .ensure_aa()
        .subtext
    }
}

impl Default for Tokens {
    /// `examples/quickshell/Clipborg/Theme.qml`.
    fn default() -> Self {
        Self {
            bg: Rgb(0x11, 0x11, 0x1b),
            surface: Rgb(0x1e, 0x1e, 0x2e),
            surface_opacity: 0.92,
            fg: Rgb(0xcd, 0xd6, 0xf4),
            subtext: Rgb(0x93, 0x99, 0xb2),
            accent: Rgb(0x89, 0xb4, 0xfa),
            // Theme.qml has no `urgent`; this is the dotfiles one, so a wallust-less config
            // still has a distinct colour for destructive confirms.
            urgent: clipborg_ipc::theme::FB_URGENT,
            radius: 8.0,
            pad: 12.0,
            font_size: 13.0,
            font_ui: "sans-serif".into(),
            font_mono: "monospace".into(),
            anim_med: 200,
            backdrop: Backdrop::Blur,
            icon: crate::icons::DEFAULT.into(),
        }
    }
}

/// `[theme]` in gui.toml: every token optional.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TokenOverrides {
    pub bg: Option<String>,
    pub surface: Option<String>,
    pub surface_opacity: Option<f32>,
    pub fg: Option<String>,
    pub subtext: Option<String>,
    pub accent: Option<String>,
    pub urgent: Option<String>,
    pub radius: Option<f32>,
    pub pad: Option<f32>,
    pub font_size: Option<f32>,
    pub font_ui: Option<String>,
    pub font_mono: Option<String>,
    pub anim_med: Option<u32>,
    pub backdrop: Option<Backdrop>,
    pub icon: Option<String>,
}

/// `[wallust]` in gui.toml.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WallustConfig {
    /// Unset = on when the palette file exists, which is what the TUI has always done.
    pub enabled: Option<bool>,
    /// Unset = `~/.config/clipborg/colors.json`, the TUI's file.
    pub path: Option<PathBuf>,
    /// Unset = the daemon's `[theme] warm_base` (served by the `config` op).
    pub warm_base: Option<bool>,
    /// Unset = the daemon's `[theme] pin_accent`.
    pub pin_accent: Option<bool>,
}

/// `[commands]` in gui.toml: what `:term`, `:edit` and `:gedit` launch.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CommandsConfig {
    /// Terminal emulator, run as `TERMINAL -e sh -c …`. Unset = the daemon's `terminal`, then
    /// `$TERMINAL`, then ghostty — the same chain the daemon's terminal actions use.
    pub terminal: Option<String>,
    /// `:edit`'s editor — a terminal one (nvim, hx, …), opened in the terminal. `"builtin"` =
    /// the popup's own editor. Unset = `$EDITOR`, then builtin.
    pub editor: Option<String>,
    /// `:gedit`'s editor — a graphical one (idea, zed, code, …), opened directly. It must block
    /// until closed; `--wait` & co. are added for the editors known to need it. No fallback:
    /// `$VISUAL` is a terminal editor as often as not.
    pub gui_editor: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GuiConfig {
    pub theme: TokenOverrides,
    pub wallust: WallustConfig,
    pub commands: CommandsConfig,
}

fn expand_tilde(p: &Path) -> PathBuf {
    match (p.strip_prefix("~"), dirs::home_dir()) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => p.to_path_buf(),
    }
}

impl Tokens {
    /// The effective backdrop: none at all for an opaque frame, since nothing shows through.
    pub fn effective_backdrop(&self) -> Option<Backdrop> {
        (self.surface_opacity < 1.0 && self.backdrop != Backdrop::None).then_some(self.backdrop)
    }

    /// Relative luminance of `bg` is below the WCAG midpoint — pick dark syntax colours.
    pub fn is_dark(&self) -> bool {
        let lin = |c: u8| {
            let v = c as f32 / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let Rgb(r, g, b) = self.bg;
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b) < 0.18
    }
}

impl GuiConfig {
    /// `$XDG_CONFIG_HOME/clipborg/gui.toml` (falling back to the platform config dir), the
    /// same directory resolution the daemon uses for config.toml.
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(dirs::config_dir)
            .map(|d| d.join("clipborg/gui.toml"))
    }

    /// A missing file is the default config; a malformed one is an error worth showing,
    /// because silently ignoring it would look like the setting doesn't work.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        match std::fs::read_to_string(path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn palette_path(&self) -> Option<PathBuf> {
        self.wallust
            .path
            .as_deref()
            .map(expand_tilde)
            .or_else(clipborg_ipc::theme::default_palette_path)
    }

    /// The palette file to watch, or `None` when the wallust source is off.
    pub fn wallust_source(&self) -> Option<PathBuf> {
        let path = self.palette_path()?;
        match self.wallust.enabled {
            Some(false) => None,
            Some(true) => Some(path),
            None => path.exists().then_some(path),
        }
    }

    fn theme_config(&self, daemon: &ThemeConfig) -> ThemeConfig {
        ThemeConfig {
            warm_base: self.wallust.warm_base.unwrap_or(daemon.warm_base),
            pin_accent: self.wallust.pin_accent.unwrap_or(daemon.pin_accent),
        }
    }

    /// Resolve the tokens. `palette` is the current `colors.json` text when the wallust
    /// source is on (`None` = off); `daemon` is the daemon's `[theme]` table.
    pub fn tokens(&self, palette: Option<&str>, daemon: &ThemeConfig) -> Tokens {
        let mut t = Tokens::default();

        if let Some(text) = palette {
            // A file that exists but doesn't parse still goes through `resolve(None)`, which
            // is the warm fallback palette — exactly what the TUI shows in that case.
            let parsed = Palette::parse(text);
            let c = Colors::resolve(parsed.as_ref(), &self.theme_config(daemon));
            t.bg = c.bg;
            t.surface = c.surface;
            t.fg = c.fg;
            t.subtext = c.subtext;
            t.accent = c.accent;
            t.urgent = c.urgent;
        }

        let o = &self.theme;
        let color = |v: &Option<String>, slot: &mut Rgb| {
            if let Some(c) = v.as_deref().and_then(Rgb::parse_hex) {
                *slot = c;
            }
        };
        color(&o.bg, &mut t.bg);
        color(&o.surface, &mut t.surface);
        color(&o.fg, &mut t.fg);
        color(&o.subtext, &mut t.subtext);
        color(&o.accent, &mut t.accent);
        color(&o.urgent, &mut t.urgent);
        if let Some(v) = o.surface_opacity {
            t.surface_opacity = v.clamp(0.0, 1.0);
        }
        if let Some(v) = o.radius {
            t.radius = v;
        }
        if let Some(v) = o.pad {
            t.pad = v;
        }
        if let Some(v) = o.font_size {
            t.font_size = v;
        }
        if let Some(v) = &o.font_ui {
            t.font_ui = v.clone();
        }
        if let Some(v) = &o.font_mono {
            t.font_mono = v.clone();
        }
        if let Some(v) = o.anim_med {
            t.anim_med = v;
        }
        if let Some(v) = o.backdrop {
            t.backdrop = v;
        }
        // An unknown name (a typo, or a variant from a newer build) keeps the default rather
        // than leaving the header empty.
        if let Some(v) = o.icon.as_ref().filter(|v| crate::icons::is_known(v)) {
            t.icon = v.clone();
        }
        // AA guard, after every override: a wallust or user `subtext` under 4.5:1 on bg or
        // surface is lightened towards fg (see `Colors::ensure_aa`).
        t.subtext = t.contrast_guarded_subtext();
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PALETTE: &str = r##"{"background":"#101010","foreground":"#eeeeee","color0":"#202020",
        "color8":"#808080","color9":"#ff0000","color12":"#0000ff"}"##;

    #[test]
    fn defaults_are_theme_qml() {
        let t = GuiConfig::default().tokens(None, &ThemeConfig::default());
        assert_eq!(t, Tokens::default());
        assert_eq!(t.bg, Rgb(0x11, 0x11, 0x1b));
        assert_eq!(t.surface_opacity, 0.92);
    }

    #[test]
    fn wallust_uses_the_shared_mapping() {
        let cfg = GuiConfig::default();
        // daemon defaults: warm base + pinned accent, like the dotfiles Theme.qml
        let t = cfg.tokens(Some(PALETTE), &ThemeConfig::default());
        assert_eq!(t.bg, clipborg_ipc::theme::FB_BG);
        assert_eq!(t.accent, clipborg_ipc::theme::FB_ACCENT);
        assert_eq!(t.fg, Rgb(0xee, 0xee, 0xee));
        // the daemon unpins; gui.toml can re-pin
        let loose = ThemeConfig {
            warm_base: false,
            pin_accent: false,
        };
        assert_eq!(cfg.tokens(Some(PALETTE), &loose).accent, Rgb(0, 0, 0xff));
        let mut pinned = GuiConfig::default();
        pinned.wallust.pin_accent = Some(true);
        assert_eq!(
            pinned.tokens(Some(PALETTE), &loose).accent,
            clipborg_ipc::theme::FB_ACCENT
        );
        // garbage file → warm fallback palette, not Theme.qml defaults (TUI behaviour)
        assert_eq!(
            cfg.tokens(Some("not json"), &loose).bg,
            clipborg_ipc::theme::FB_BG
        );
    }

    #[test]
    fn explicit_tokens_win() {
        let cfg: GuiConfig = toml::from_str(
            r##"
            [theme]
            accent = "#00ff00"
            radius = 0
            font_mono = "JetBrains Mono"
            [wallust]
            enabled = false
            "##,
        )
        .unwrap();
        let t = cfg.tokens(Some(PALETTE), &ThemeConfig::default());
        assert_eq!(t.accent, Rgb(0, 0xff, 0));
        assert_eq!(t.radius, 0.0);
        assert_eq!(t.font_mono, "JetBrains Mono");
        assert_eq!(cfg.wallust_source(), None);
    }

    #[test]
    fn backdrop() {
        let cfg: GuiConfig = toml::from_str("[theme]\nbackdrop = \"mica-alt\"").unwrap();
        let t = cfg.tokens(None, &ThemeConfig::default());
        assert_eq!(t.effective_backdrop(), Some(Backdrop::MicaAlt));
        let opaque = Tokens {
            surface_opacity: 1.0,
            ..t.clone()
        };
        assert_eq!(opaque.effective_backdrop(), None);
        let none = Tokens {
            backdrop: Backdrop::None,
            ..t
        };
        assert_eq!(none.effective_backdrop(), None);
        assert!(toml::from_str::<GuiConfig>("[theme]\nbackdrop = \"frosted\"").is_err());
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(toml::from_str::<GuiConfig>("[theme]\nacent = \"#000000\"").is_err());
    }
}
