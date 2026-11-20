//! The settings panel (`Ctrl-,`, the ⚙ in the header, or `--settings`): edit the look in
//! place, preview live, save to gui.toml.
//!
//! In the popup rather than a tray or a separate app because there is nothing resident to
//! hang a tray icon on — each summon is a fresh process — and because the popup is the thing
//! being themed, so it is the best preview there is.
//!
//! Vim conventions, because Enter in this popup means "copy and close" everywhere else and
//! must not mean "save" here: `h`/`l` step a value, Enter (or `i`) edits a text field, and
//! the file is written with `:w`, `:wq`/`:x`; `:q` leaves (refusing while edits are unsaved),
//! `:q!` discards. Saving rewrites only the keys this panel manages, with `toml_edit`, so the
//! user's comments, ordering and other keys survive.

use anyhow::{Context as _, Result};
use clipborg_ipc::theme::{Rgb, ThemeConfig};
use std::path::PathBuf;
use toml_edit::{DocumentMut, Item, Table};

use crate::theme::{Backdrop, GuiConfig, Tokens};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Opacity,
    Backdrop,
    FontSize,
    Radius,
    Pad,
    FontUi,
    FontMono,
    Accent,
    Bg,
    Surface,
    Fg,
    Subtext,
    Urgent,
    Wallust,
    PalettePath,
    WarmBase,
    PinAccent,
}

pub const FIELDS: [Field; 17] = [
    Field::Opacity,
    Field::Backdrop,
    Field::FontSize,
    Field::Radius,
    Field::Pad,
    Field::FontUi,
    Field::FontMono,
    Field::Accent,
    Field::Bg,
    Field::Surface,
    Field::Fg,
    Field::Subtext,
    Field::Urgent,
    Field::Wallust,
    Field::PalettePath,
    Field::WarmBase,
    Field::PinAccent,
];

/// Below 0.1 the frame is effectively invisible and the text floats over the desktop.
const OPACITY: (f32, f32) = (0.1, 1.0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `h`/`l` step it; Enter also edits it as text.
    Stepped,
    /// Text only: Enter edits it.
    Text,
}

impl Field {
    pub fn label(self) -> &'static str {
        match self {
            Field::Opacity => "opacity",
            Field::Backdrop => "backdrop",
            Field::FontSize => "font size",
            Field::Radius => "corner radius",
            Field::Pad => "padding",
            Field::FontUi => "ui font",
            Field::FontMono => "mono font",
            Field::Accent => "accent",
            Field::Bg => "background",
            Field::Surface => "surface",
            Field::Fg => "text",
            Field::Subtext => "muted text",
            Field::Urgent => "urgent",
            Field::Wallust => "follow wallust",
            Field::PalettePath => "wallust file",
            Field::WarmBase => "warm base",
            Field::PinAccent => "pin accent",
        }
    }

    pub fn kind(self) -> Kind {
        match self {
            Field::FontUi
            | Field::FontMono
            | Field::Accent
            | Field::Bg
            | Field::Surface
            | Field::Fg
            | Field::Subtext
            | Field::Urgent
            | Field::PalettePath => Kind::Text,
            _ => Kind::Stepped,
        }
    }

    pub fn is_color(self) -> bool {
        matches!(
            self,
            Field::Accent | Field::Bg | Field::Surface | Field::Fg | Field::Subtext | Field::Urgent
        )
    }

    fn color_slot(self, cfg: &mut GuiConfig) -> Option<&mut Option<String>> {
        let t = &mut cfg.theme;
        Some(match self {
            Field::Accent => &mut t.accent,
            Field::Bg => &mut t.bg,
            Field::Surface => &mut t.surface,
            Field::Fg => &mut t.fg,
            Field::Subtext => &mut t.subtext,
            Field::Urgent => &mut t.urgent,
            _ => return None,
        })
    }

    /// The effective colour, for the swatch.
    pub fn color(self, tokens: &Tokens) -> Option<Rgb> {
        Some(match self {
            Field::Accent => tokens.accent,
            Field::Bg => tokens.bg,
            Field::Surface => tokens.surface,
            Field::Fg => tokens.fg,
            Field::Subtext => tokens.subtext,
            Field::Urgent => tokens.urgent,
            _ => return None,
        })
    }

    /// Is this field set in the config, rather than inherited?
    pub fn is_set(self, cfg: &GuiConfig) -> bool {
        let (t, w) = (&cfg.theme, &cfg.wallust);
        match self {
            Field::Opacity => t.surface_opacity.is_some(),
            Field::Backdrop => t.backdrop.is_some(),
            Field::FontSize => t.font_size.is_some(),
            Field::Radius => t.radius.is_some(),
            Field::Pad => t.pad.is_some(),
            Field::FontUi => t.font_ui.is_some(),
            Field::FontMono => t.font_mono.is_some(),
            Field::Accent => t.accent.is_some(),
            Field::Bg => t.bg.is_some(),
            Field::Surface => t.surface.is_some(),
            Field::Fg => t.fg.is_some(),
            Field::Subtext => t.subtext.is_some(),
            Field::Urgent => t.urgent.is_some(),
            Field::Wallust => w.enabled.is_some(),
            Field::PalettePath => w.path.is_some(),
            Field::WarmBase => w.warm_base.is_some(),
            Field::PinAccent => w.pin_accent.is_some(),
        }
    }

    /// The effective value, as shown. Inherited values say where they come from.
    pub fn display(self, cfg: &GuiConfig, tokens: &Tokens, daemon: &ThemeConfig) -> String {
        let onoff = |b: bool| if b { "on" } else { "off" };
        let inherited = |set: Option<bool>, from: bool, src: &str| match set {
            Some(b) => onoff(b).to_string(),
            None => format!("{} ({src})", onoff(from)),
        };
        let wallust_on = cfg.wallust_source().is_some();
        match self {
            Field::Opacity => format!("{:.2}", tokens.surface_opacity),
            Field::Backdrop => {
                let b = tokens.backdrop.name();
                if tokens.surface_opacity >= 1.0 {
                    format!("{b} (inactive: opaque)")
                } else {
                    b.to_string()
                }
            }
            Field::FontSize => format!("{}", tokens.font_size),
            Field::Radius => format!("{}", tokens.radius),
            Field::Pad => format!("{}", tokens.pad),
            Field::FontUi => tokens.font_ui.clone(),
            Field::FontMono => tokens.font_mono.clone(),
            f if f.is_color() => {
                let c = f.color(tokens).unwrap_or(Rgb(0, 0, 0));
                let hex = format!("#{:06x}", c.to_u32());
                if f.is_set(cfg) {
                    hex
                } else if wallust_on {
                    format!("{hex} (wallust)")
                } else {
                    format!("{hex} (default)")
                }
            }
            Field::Wallust => match cfg.wallust.enabled {
                Some(b) => onoff(b).to_string(),
                None => format!("{} (auto)", onoff(wallust_on)),
            },
            Field::PalettePath => {
                let p = cfg
                    .palette_path()
                    .map(|p| tilde(&p))
                    .unwrap_or_else(|| "(none)".into());
                if cfg.wallust.path.is_some() {
                    p
                } else {
                    format!("{p} (default)")
                }
            }
            Field::WarmBase => inherited(cfg.wallust.warm_base, daemon.warm_base, "daemon"),
            Field::PinAccent => inherited(cfg.wallust.pin_accent, daemon.pin_accent, "daemon"),
            _ => unreachable!("every field is handled above"),
        }
    }

    /// The text a text field's editor starts with: the effective value, so editing "#ff6600
    /// (wallust)" starts from "#ff6600".
    pub fn edit_text(self, cfg: &GuiConfig, tokens: &Tokens) -> String {
        let tri = |v: Option<bool>| match v {
            Some(true) => "on".to_string(),
            Some(false) => "off".to_string(),
            None => String::new(),
        };
        match self {
            Field::Opacity => format!("{:.2}", tokens.surface_opacity),
            Field::Backdrop => tokens.backdrop.name().to_string(),
            Field::FontSize => format!("{}", tokens.font_size),
            Field::Radius => format!("{}", tokens.radius),
            Field::Pad => format!("{}", tokens.pad),
            Field::Wallust => tri(cfg.wallust.enabled),
            Field::WarmBase => tri(cfg.wallust.warm_base),
            Field::PinAccent => tri(cfg.wallust.pin_accent),
            Field::FontUi => tokens.font_ui.clone(),
            Field::FontMono => tokens.font_mono.clone(),
            Field::PalettePath => cfg.palette_path().map(|p| tilde(&p)).unwrap_or_default(),
            f => f
                .color(tokens)
                .map(|c| format!("#{:06x}", c.to_u32()))
                .unwrap_or_default(),
        }
    }

    /// Set any field from text — what the panel's editor and `:set` both use. Empty text
    /// resets it to inherited. Out-of-range numbers are refused, not clamped: a typed value
    /// that silently became another one would be a surprise.
    pub fn set_text(self, cfg: &mut GuiConfig, text: &str) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() {
            self.reset(cfg);
            return Ok(());
        }
        let label = self.label();
        let num = |lo: f32, hi: f32| -> Result<f32, String> {
            let v: f32 = text
                .parse()
                .map_err(|_| format!("{label}: not a number: {text}"))?;
            if (lo..=hi).contains(&v) {
                Ok(v)
            } else {
                Err(format!("{label}: {v} is outside {lo}–{hi}"))
            }
        };
        let tri = || -> Result<Option<bool>, String> {
            match text.to_ascii_lowercase().as_str() {
                "on" | "true" | "yes" | "1" => Ok(Some(true)),
                "off" | "false" | "no" | "0" => Ok(Some(false)),
                "auto" | "daemon" | "inherit" | "default" => Ok(None),
                _ => Err(format!("{label}: on, off or inherit, not {text}")),
            }
        };
        match self {
            Field::Opacity => cfg.theme.surface_opacity = Some(num(OPACITY.0, OPACITY.1)?),
            Field::FontSize => cfg.theme.font_size = Some(num(8.0, 32.0)?),
            Field::Radius => cfg.theme.radius = Some(num(0.0, 32.0)?),
            Field::Pad => cfg.theme.pad = Some(num(0.0, 48.0)?),
            Field::Backdrop => {
                let b = Backdrop::ALL
                    .into_iter()
                    .find(|b| b.name() == text.to_ascii_lowercase())
                    .ok_or_else(|| format!("backdrop: none, blur, mica or mica-alt, not {text}"))?;
                cfg.theme.backdrop = Some(b);
            }
            Field::Wallust => cfg.wallust.enabled = tri()?,
            Field::WarmBase => cfg.wallust.warm_base = tri()?,
            Field::PinAccent => cfg.wallust.pin_accent = tri()?,
            Field::FontUi => cfg.theme.font_ui = Some(text.into()),
            Field::FontMono => cfg.theme.font_mono = Some(text.into()),
            Field::PalettePath => cfg.wallust.path = Some(PathBuf::from(text)),
            f if f.is_color() => {
                let c =
                    Rgb::parse_hex(text).ok_or_else(|| format!("not a #rrggbb colour: {text}"))?;
                *f.color_slot(cfg).expect("colour field") = Some(format!("#{:06x}", c.to_u32()));
            }
            _ => unreachable!("every field is handled above"),
        }
        Ok(())
    }

    /// Step the value by `dir` (±1), starting from the effective one. No-op for text fields.
    pub fn adjust(self, cfg: &mut GuiConfig, tokens: &Tokens, dir: i32) {
        let d = dir as f32;
        let (t, w) = (&mut cfg.theme, &mut cfg.wallust);
        match self {
            Field::Opacity => {
                let v = ((tokens.surface_opacity + 0.02 * d).clamp(OPACITY.0, OPACITY.1) * 100.0)
                    .round()
                    / 100.0;
                t.surface_opacity = Some(v);
            }
            Field::Backdrop => {
                let all = Backdrop::ALL;
                let i = all.iter().position(|b| *b == tokens.backdrop).unwrap_or(0) as i32;
                t.backdrop = Some(all[(i + dir).rem_euclid(all.len() as i32) as usize]);
            }
            Field::FontSize => t.font_size = Some((tokens.font_size + d).clamp(8.0, 32.0)),
            Field::Radius => t.radius = Some((tokens.radius + d).clamp(0.0, 32.0)),
            Field::Pad => t.pad = Some((tokens.pad + d).clamp(0.0, 48.0)),
            // Tri-states cycle unset → on → off → unset, so "back to inherited" is reachable
            // without the reset key.
            Field::Wallust => w.enabled = cycle(w.enabled, dir),
            Field::WarmBase => w.warm_base = cycle(w.warm_base, dir),
            Field::PinAccent => w.pin_accent = cycle(w.pin_accent, dir),
            _ => {}
        }
    }

    /// Back to inherited: remove the key.
    pub fn reset(self, cfg: &mut GuiConfig) {
        let (t, w) = (&mut cfg.theme, &mut cfg.wallust);
        match self {
            Field::Opacity => t.surface_opacity = None,
            Field::Backdrop => t.backdrop = None,
            Field::FontSize => t.font_size = None,
            Field::Radius => t.radius = None,
            Field::Pad => t.pad = None,
            Field::FontUi => t.font_ui = None,
            Field::FontMono => t.font_mono = None,
            Field::Accent => t.accent = None,
            Field::Bg => t.bg = None,
            Field::Surface => t.surface = None,
            Field::Fg => t.fg = None,
            Field::Subtext => t.subtext = None,
            Field::Urgent => t.urgent = None,
            Field::Wallust => w.enabled = None,
            Field::PalettePath => w.path = None,
            Field::WarmBase => w.warm_base = None,
            Field::PinAccent => w.pin_accent = None,
        }
    }
}

/// Show paths under $HOME as `~/…`, the way they are usually written in the config.
fn tilde(p: &std::path::Path) -> String {
    match dirs::home_dir().and_then(|h| p.strip_prefix(h).ok().map(|r| r.to_path_buf())) {
        Some(rest) => format!("~/{}", rest.display()),
        None => p.display().to_string(),
    }
}

fn cycle(v: Option<bool>, dir: i32) -> Option<bool> {
    const ORDER: [Option<bool>; 3] = [None, Some(true), Some(false)];
    let i = ORDER.iter().position(|o| *o == v).unwrap_or(0) as i32;
    ORDER[(i + dir).rem_euclid(3) as usize]
}

// ---- the `:` command line ---------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// `:w`
    Write,
    /// `:wq`, `:x`
    WriteQuit,
    /// `:q` — refused while there are unsaved edits.
    Quit,
    /// `:q!` — discard the edits and leave.
    ForceQuit,
}

/// Parse a command line (without the leading `:`). Errors are vim's own wording, since the
/// convention is borrowed from there.
pub fn parse_command(s: &str) -> Result<Command, String> {
    match s.trim() {
        "w" | "write" => Ok(Command::Write),
        "wq" | "x" | "xit" | "wq!" | "x!" => Ok(Command::WriteQuit),
        "q" | "quit" => Ok(Command::Quit),
        "q!" | "quit!" => Ok(Command::ForceQuit),
        "" => Err(String::new()),
        other => Err(format!("E492: Not an editor command: {other}")),
    }
}

// ---- writing gui.toml -------------------------------------------------------------------

fn table<'a>(doc: &'a mut DocumentMut, name: &str) -> &'a mut Table {
    if !doc.contains_table(name) {
        doc.insert(name, Item::Table(Table::new()));
    }
    doc[name].as_table_mut().expect("just ensured a table")
}

/// Set `key` to `new`, or remove it for `None`. An unchanged value is left untouched, and a
/// changed one keeps the old one's decoration — so `accent = "#ff6600" # brand` keeps its
/// comment through a save.
fn put(t: &mut Table, key: &str, new: Option<toml_edit::Value>) {
    let Some(mut new) = new else {
        t.remove(key);
        return;
    };
    if let Some(old) = t.get_mut(key).and_then(Item::as_value_mut) {
        if old.to_string().trim() == new.to_string().trim() {
            return;
        }
        *new.decor_mut() = old.decor().clone();
        *old = new;
        return;
    }
    t[key] = Item::Value(new);
}

fn put_f32(t: &mut Table, key: &str, v: Option<f32>) {
    // Through a 2-decimal string so 0.9f32 is written as 0.9, not 0.8999999761581421.
    put(
        t,
        key,
        v.map(|v| format!("{v:.2}").parse::<f64>().unwrap_or(v as f64).into()),
    );
}

fn put_bool(t: &mut Table, key: &str, v: Option<bool>) {
    put(t, key, v.map(Into::into));
}

fn put_str(t: &mut Table, key: &str, v: Option<&str>) {
    put(t, key, v.map(Into::into));
}

/// gui.toml's text with this panel's keys set to `cfg`. Everything else in `existing` —
/// comments, order, keys this panel doesn't manage — is left as it was. A file that doesn't
/// parse is an error rather than something to overwrite.
pub fn write(cfg: &GuiConfig, existing: &str) -> Result<String> {
    let mut doc: DocumentMut = existing
        .parse()
        .context("gui.toml doesn't parse; not overwriting it")?;
    let o = &cfg.theme;
    let t = table(&mut doc, "theme");
    put_f32(t, "surface_opacity", o.surface_opacity);
    put_str(t, "backdrop", o.backdrop.map(Backdrop::name));
    put_f32(t, "font_size", o.font_size);
    put_f32(t, "radius", o.radius);
    put_f32(t, "pad", o.pad);
    put_str(t, "font_ui", o.font_ui.as_deref());
    put_str(t, "font_mono", o.font_mono.as_deref());
    put_str(t, "accent", o.accent.as_deref());
    put_str(t, "bg", o.bg.as_deref());
    put_str(t, "surface", o.surface.as_deref());
    put_str(t, "fg", o.fg.as_deref());
    put_str(t, "subtext", o.subtext.as_deref());
    put_str(t, "urgent", o.urgent.as_deref());
    let w = table(&mut doc, "wallust");
    put_bool(w, "enabled", cfg.wallust.enabled);
    let path = cfg.wallust.path.as_ref().map(|p| p.display().to_string());
    put_str(w, "path", path.as_deref());
    put_bool(w, "warm_base", cfg.wallust.warm_base);
    put_bool(w, "pin_accent", cfg.wallust.pin_accent);
    // Don't leave empty `[theme]` / `[wallust]` headers behind a reset.
    for name in ["theme", "wallust"] {
        if doc
            .get(name)
            .and_then(Item::as_table)
            .is_some_and(|t| t.is_empty())
        {
            doc.remove(name);
        }
    }
    Ok(doc.to_string())
}

/// Write via a temp file + rename, so a watcher (ours, or a second popup's) never reads a
/// half-written file.
pub fn save(path: &std::path::Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(cfg: &GuiConfig) -> Tokens {
        cfg.tokens(None, &ThemeConfig::default())
    }

    fn step(cfg: &mut GuiConfig, f: Field, dir: i32) {
        let t = tokens(cfg);
        f.adjust(cfg, &t, dir);
    }

    #[test]
    fn adjust_steps_from_the_effective_value() {
        let mut cfg = GuiConfig::default();
        step(&mut cfg, Field::Opacity, -1);
        assert_eq!(cfg.theme.surface_opacity, Some(0.90));
        step(&mut cfg, Field::Opacity, 1);
        assert_eq!(cfg.theme.surface_opacity, Some(0.92));
        for _ in 0..10 {
            step(&mut cfg, Field::Opacity, 1);
        }
        assert_eq!(cfg.theme.surface_opacity, Some(1.0));
        step(&mut cfg, Field::Backdrop, 1);
        assert_eq!(cfg.theme.backdrop, Some(Backdrop::Mica));
        step(&mut cfg, Field::Backdrop, -1);
        step(&mut cfg, Field::Backdrop, -1);
        step(&mut cfg, Field::Backdrop, -1);
        assert_eq!(cfg.theme.backdrop, Some(Backdrop::MicaAlt), "wraps");
        step(&mut cfg, Field::WarmBase, 1);
        assert_eq!(cfg.wallust.warm_base, Some(true));
        step(&mut cfg, Field::WarmBase, 1);
        step(&mut cfg, Field::WarmBase, 1);
        assert_eq!(cfg.wallust.warm_base, None, "cycles back to inherited");
        Field::Opacity.reset(&mut cfg);
        assert!(!Field::Opacity.is_set(&cfg));
    }

    #[test]
    fn display_says_where_inherited_values_come_from() {
        let cfg = GuiConfig::default();
        let d = ThemeConfig {
            warm_base: false,
            pin_accent: true,
        };
        assert_eq!(
            Field::WarmBase.display(&cfg, &tokens(&cfg), &d),
            "off (daemon)"
        );
        assert_eq!(Field::Opacity.display(&cfg, &tokens(&cfg), &d), "0.92");
        let mut opaque = cfg.clone();
        opaque.theme.surface_opacity = Some(1.0);
        assert_eq!(
            Field::Backdrop.display(&opaque, &tokens(&opaque), &d),
            "blur (inactive: opaque)"
        );
    }

    #[test]
    fn write_keeps_comments_and_foreign_keys() {
        let existing = "# my theme\n[theme]\naccent = \"#ff6600\" # brand\nradius = 4\n\n[wallust]\npath = \"~/x.json\"\n";
        let mut cfg: GuiConfig = toml::from_str(existing).unwrap();
        cfg.theme.surface_opacity = Some(0.9);
        cfg.theme.backdrop = Some(Backdrop::None);
        cfg.theme.radius = None;
        cfg.wallust.warm_base = Some(false);
        let out = write(&cfg, existing).unwrap();
        assert!(out.contains("# my theme"), "{out}");
        assert!(out.contains("accent = \"#ff6600\" # brand"), "{out}");
        assert!(out.contains("surface_opacity = 0.9\n"), "{out}");
        assert!(out.contains("backdrop = \"none\""), "{out}");
        assert!(!out.contains("radius"), "{out}");
        assert!(out.contains("path = \"~/x.json\""), "{out}");
        assert!(out.contains("warm_base = false"), "{out}");
        // and it reads back to the same config
        let back: GuiConfig = toml::from_str(&out).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn write_from_nothing_and_back_to_nothing() {
        let mut cfg = GuiConfig::default();
        cfg.theme.font_size = Some(14.0);
        let out = write(&cfg, "").unwrap();
        assert_eq!(out.trim(), "[theme]\nfont_size = 14.0");
        cfg.theme.font_size = None;
        assert_eq!(write(&cfg, &out).unwrap().trim(), "");
    }

    #[test]
    fn text_fields() {
        let mut cfg = GuiConfig::default();
        assert_eq!(Field::Accent.set_text(&mut cfg, " #FF6600 "), Ok(()));
        assert_eq!(cfg.theme.accent.as_deref(), Some("#ff6600"));
        assert!(Field::Accent.set_text(&mut cfg, "orange").is_err());
        assert_eq!(
            cfg.theme.accent.as_deref(),
            Some("#ff6600"),
            "a bad value changes nothing"
        );
        assert_eq!(Field::Accent.set_text(&mut cfg, ""), Ok(()));
        assert_eq!(cfg.theme.accent, None, "empty = back to inherited");
        Field::FontMono
            .set_text(&mut cfg, "JetBrains Mono")
            .unwrap();
        Field::PalettePath
            .set_text(&mut cfg, "~/.config/quickshell/wallust/colors.json")
            .unwrap();
        let t = tokens(&cfg);
        assert_eq!(Field::FontMono.edit_text(&cfg, &t), "JetBrains Mono");
        assert_eq!(Field::Bg.edit_text(&cfg, &t), "#11111b");
        let out = write(&cfg, "").unwrap();
        assert!(out.contains("font_mono = \"JetBrains Mono\""), "{out}");
        assert!(
            out.contains("path = \"~/.config/quickshell/wallust/colors.json\""),
            "{out}"
        );
        let back: GuiConfig = toml::from_str(&out).unwrap();
        assert_eq!(back, cfg);
        // stepping a text field does nothing
        let before = cfg.clone();
        Field::FontMono.adjust(&mut cfg, &t, 1);
        assert_eq!(cfg, before);
        // stepped fields take typed values too
        assert_eq!(Field::Opacity.set_text(&mut cfg, "0.5"), Ok(()));
        assert_eq!(cfg.theme.surface_opacity, Some(0.5));
        assert!(
            Field::Opacity
                .set_text(&mut cfg, "1.5")
                .unwrap_err()
                .contains("outside")
        );
        assert!(Field::Opacity.set_text(&mut cfg, "half").is_err());
        assert_eq!(
            cfg.theme.surface_opacity,
            Some(0.5),
            "a bad value changes nothing"
        );
        Field::FontSize.set_text(&mut cfg, "15").unwrap();
        assert_eq!(cfg.theme.font_size, Some(15.0));
        Field::Backdrop.set_text(&mut cfg, "Mica-Alt").unwrap();
        assert_eq!(cfg.theme.backdrop, Some(Backdrop::MicaAlt));
        Field::WarmBase.set_text(&mut cfg, "off").unwrap();
        assert_eq!(cfg.wallust.warm_base, Some(false));
        Field::WarmBase.set_text(&mut cfg, "inherit").unwrap();
        assert_eq!(cfg.wallust.warm_base, None);
        let t = tokens(&cfg);
        assert_eq!(Field::Opacity.edit_text(&cfg, &t), "0.50");
        assert_eq!(Field::Backdrop.edit_text(&cfg, &t), "mica-alt");
    }

    #[test]
    fn commands() {
        assert_eq!(parse_command("w"), Ok(Command::Write));
        assert_eq!(parse_command("wq"), Ok(Command::WriteQuit));
        assert_eq!(parse_command("x"), Ok(Command::WriteQuit));
        assert_eq!(parse_command(" q "), Ok(Command::Quit));
        assert_eq!(parse_command("q!"), Ok(Command::ForceQuit));
        assert_eq!(
            parse_command("wqa"),
            Err("E492: Not an editor command: wqa".into())
        );
    }

    #[test]
    fn every_field_has_a_kind_and_display() {
        let cfg = GuiConfig::default();
        let t = tokens(&cfg);
        for f in FIELDS {
            let _ = f.kind();
            assert!(
                !f.display(&cfg, &t, &ThemeConfig::default()).is_empty(),
                "{f:?}"
            );
        }
    }

    #[test]
    fn unparseable_file_is_not_overwritten() {
        assert!(write(&GuiConfig::default(), "[theme\nbroken").is_err());
    }
}
