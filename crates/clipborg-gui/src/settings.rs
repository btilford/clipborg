//! The settings sub-mode (`Ctrl-,`): edit the look in place, preview live, save to gui.toml.
//!
//! In the popup rather than a tray or a separate app because there is nothing resident to
//! hang a tray icon on — each summon is a fresh process — and because the popup is the thing
//! being themed, so it is the best preview there is. Edits change an in-memory `GuiConfig`;
//! Enter writes only the keys this screen manages back into gui.toml with `toml_edit`, so
//! the user's comments, ordering and any keys edited by hand survive. Esc throws the edits
//! away.

use anyhow::{Context as _, Result};
use clipborg_ipc::theme::ThemeConfig;
use toml_edit::{DocumentMut, Item, Table, value};

use crate::theme::{Backdrop, GuiConfig, Tokens};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Opacity,
    Backdrop,
    FontSize,
    Radius,
    Pad,
    Wallust,
    WarmBase,
    PinAccent,
}

pub const FIELDS: [Field; 8] = [
    Field::Opacity,
    Field::Backdrop,
    Field::FontSize,
    Field::Radius,
    Field::Pad,
    Field::Wallust,
    Field::WarmBase,
    Field::PinAccent,
];

impl Field {
    pub fn label(self) -> &'static str {
        match self {
            Field::Opacity => "opacity",
            Field::Backdrop => "backdrop",
            Field::FontSize => "font size",
            Field::Radius => "corner radius",
            Field::Pad => "padding",
            Field::Wallust => "follow wallust",
            Field::WarmBase => "warm base",
            Field::PinAccent => "pin accent",
        }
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
            Field::Wallust => w.enabled.is_some(),
            Field::WarmBase => w.warm_base.is_some(),
            Field::PinAccent => w.pin_accent.is_some(),
        }
    }

    /// The effective value, as shown. Inherited tri-states say where they come from.
    pub fn display(self, cfg: &GuiConfig, tokens: &Tokens, daemon: &ThemeConfig) -> String {
        let onoff = |b: bool| if b { "on" } else { "off" };
        let inherited = |set: Option<bool>, from: bool, src: &str| match set {
            Some(b) => onoff(b).to_string(),
            None => format!("{} ({src})", onoff(from)),
        };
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
            Field::Wallust => match cfg.wallust.enabled {
                Some(b) => onoff(b).to_string(),
                None => format!("{} (auto)", onoff(cfg.wallust_source().is_some())),
            },
            Field::WarmBase => inherited(cfg.wallust.warm_base, daemon.warm_base, "daemon"),
            Field::PinAccent => inherited(cfg.wallust.pin_accent, daemon.pin_accent, "daemon"),
        }
    }

    /// Step the value by `dir` (±1), starting from the effective one.
    pub fn adjust(self, cfg: &mut GuiConfig, tokens: &Tokens, dir: i32) {
        let d = dir as f32;
        let (t, w) = (&mut cfg.theme, &mut cfg.wallust);
        match self {
            Field::Opacity => {
                let v =
                    ((tokens.surface_opacity + 0.02 * d).clamp(0.3, 1.0) * 100.0).round() / 100.0;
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
            Field::Wallust => w.enabled = None,
            Field::WarmBase => w.warm_base = None,
            Field::PinAccent => w.pin_accent = None,
        }
    }
}

fn cycle(v: Option<bool>, dir: i32) -> Option<bool> {
    const ORDER: [Option<bool>; 3] = [None, Some(true), Some(false)];
    let i = ORDER.iter().position(|o| *o == v).unwrap_or(0) as i32;
    ORDER[(i + dir).rem_euclid(3) as usize]
}

fn table<'a>(doc: &'a mut DocumentMut, name: &str) -> &'a mut Table {
    if !doc.contains_table(name) {
        doc.insert(name, Item::Table(Table::new()));
    }
    doc[name].as_table_mut().expect("just ensured a table")
}

fn put_f32(t: &mut Table, key: &str, v: Option<f32>) {
    match v {
        // Through a 2-decimal string so 0.9f32 is written as 0.9, not 0.8999999761581421.
        Some(v) => t[key] = value(format!("{v:.2}").parse::<f64>().unwrap_or(v as f64)),
        None => {
            t.remove(key);
        }
    }
}

fn put_bool(t: &mut Table, key: &str, v: Option<bool>) {
    match v {
        Some(v) => t[key] = value(v),
        None => {
            t.remove(key);
        }
    }
}

/// gui.toml's text with this screen's keys set to `cfg`. Everything else in `existing` —
/// comments, order, keys this screen doesn't manage — is left as it was. A file that doesn't
/// parse is an error rather than something to overwrite.
pub fn write(cfg: &GuiConfig, existing: &str) -> Result<String> {
    let mut doc: DocumentMut = existing
        .parse()
        .context("gui.toml doesn't parse; not overwriting it")?;
    let t = table(&mut doc, "theme");
    put_f32(t, "surface_opacity", cfg.theme.surface_opacity);
    match cfg.theme.backdrop {
        Some(b) => t["backdrop"] = value(b.name()),
        None => {
            t.remove("backdrop");
        }
    }
    put_f32(t, "font_size", cfg.theme.font_size);
    put_f32(t, "radius", cfg.theme.radius);
    put_f32(t, "pad", cfg.theme.pad);
    let w = table(&mut doc, "wallust");
    put_bool(w, "enabled", cfg.wallust.enabled);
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
    fn unparseable_file_is_not_overwritten() {
        assert!(write(&GuiConfig::default(), "[theme\nbroken").is_err());
    }
}
