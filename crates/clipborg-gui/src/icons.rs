//! The icon in the popup's header, chosen by `[theme] icon` / `:set icon=…`.
//!
//! Every variant in `assets/icons/` is embedded, so switching needs no file on disk and works
//! however clipborg-gui was installed. `shaded` is the Venice render; `flat`, `duotone`, `ink`,
//! `orange` and `line-ink` are processed from it; the `claude-` variants are line art drawn by
//! hand (see `assets/icons/README.md`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use clipborg_ipc::theme::Rgb;
use gpui_kit::{Image, ImageFormat};

enum Source {
    /// A raster icon, shown as drawn.
    Png(&'static [u8]),
    /// A vector icon with its own colours.
    Svg(&'static str),
    /// Single-colour line art (`currentColor`), drawn in the theme's accent.
    Line(&'static str),
}

macro_rules! asset {
    ($path:literal) => {
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/icons/", $path)
    };
}

const VARIANTS: &[(&str, Source)] = &[
    (
        "shaded",
        Source::Png(include_bytes!(asset!("header/shaded-64.png"))),
    ),
    (
        "flat",
        Source::Png(include_bytes!(asset!("header/flat-64.png"))),
    ),
    (
        "duotone",
        Source::Png(include_bytes!(asset!("header/duotone-64.png"))),
    ),
    ("ink", Source::Svg(include_str!(asset!("ink.svg")))),
    ("orange", Source::Svg(include_str!(asset!("orange.svg")))),
    (
        "line-ink",
        Source::Line(include_str!(asset!("line/line-ink.svg"))),
    ),
    (
        "claude-line-thin",
        Source::Line(include_str!(asset!("line/claude-line-thin.svg"))),
    ),
    (
        "claude-line-medium",
        Source::Line(include_str!(asset!("line/claude-line-medium.svg"))),
    ),
    (
        "claude-line-bold",
        Source::Line(include_str!(asset!("line/claude-line-bold.svg"))),
    ),
    (
        "claude-line-s1-medium",
        Source::Line(include_str!(asset!("line/claude-line-s1-medium.svg"))),
    ),
    (
        "claude-line-s1-bold",
        Source::Line(include_str!(asset!("line/claude-line-s1-bold.svg"))),
    ),
    (
        "claude-line-s2-medium",
        Source::Line(include_str!(asset!("line/claude-line-s2-medium.svg"))),
    ),
    (
        "claude-line-s2-bold",
        Source::Line(include_str!(asset!("line/claude-line-s2-bold.svg"))),
    ),
    (
        "claude-line-s3-medium",
        Source::Line(include_str!(asset!("line/claude-line-s3-medium.svg"))),
    ),
    (
        "claude-line-s3-bold",
        Source::Line(include_str!(asset!("line/claude-line-s3-bold.svg"))),
    ),
];

/// Shown when nothing is configured. Provisional: the choice between `shaded` and
/// `flat` is to be made after trying both on real desktops.
pub const DEFAULT: &str = "flat";

/// Every accepted `icon` value, in the order the settings panel steps through them.
pub fn names() -> impl Iterator<Item = &'static str> {
    VARIANTS
        .iter()
        .map(|(n, _)| *n)
        .chain(std::iter::once("none"))
}

pub fn is_known(name: &str) -> bool {
    names().any(|n| n == name)
}

/// The header image for `name`, line art drawn in `accent`. `None` for `"none"` or an
/// unknown name. Cached per (variant, colour): the theme repaints on every wallust change, and
/// re-decoding an image each frame would be waste.
pub fn image(name: &str, accent: Rgb) -> Option<Arc<Image>> {
    type Cache = Mutex<HashMap<(String, u32), Arc<Image>>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let (_, src) = VARIANTS.iter().find(|(n, _)| *n == name)?;
    let key = (
        name.to_string(),
        if matches!(src, Source::Line(_)) {
            accent.to_u32()
        } else {
            0
        },
    );
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    Some(
        cache
            .entry(key)
            .or_insert_with(|| {
                Arc::new(match src {
                    Source::Png(b) => Image::from_bytes(ImageFormat::Png, b.to_vec()),
                    Source::Svg(s) => Image::from_bytes(ImageFormat::Svg, s.as_bytes().to_vec()),
                    Source::Line(s) => {
                        let hex = format!("#{:06x}", accent.to_u32());
                        Image::from_bytes(
                            ImageFormat::Svg,
                            s.replace("currentColor", &hex).into_bytes(),
                        )
                    }
                })
            })
            .clone(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variant_is_embedded_and_named() {
        assert!(is_known(DEFAULT));
        assert!(is_known("shaded") && is_known("none"));
        assert!(!is_known("clippy"));
        for (name, src) in VARIANTS {
            let ok = match src {
                Source::Png(b) => b.starts_with(b"\x89PNG"),
                Source::Svg(s) => s.contains("<svg"),
                Source::Line(s) => s.contains("<svg") && s.contains("currentColor"),
            };
            assert!(ok, "{name}");
            // claude- marks exactly the hand-drawn line art, and nothing else.
            let hand_drawn = matches!(src, Source::Line(_)) && *name != "line-ink";
            assert_eq!(name.starts_with("claude-"), hand_drawn, "{name}");
        }
    }

    #[test]
    fn line_art_takes_the_accent() {
        let a = image("claude-line-s2-bold", Rgb(0xff, 0x66, 0)).unwrap();
        let b = image("claude-line-s2-bold", Rgb(0, 0x66, 0xff)).unwrap();
        assert!(!Arc::ptr_eq(&a, &b), "a new colour is a new image");
        assert!(image("none", Rgb(0, 0, 0)).is_none());
    }
}
