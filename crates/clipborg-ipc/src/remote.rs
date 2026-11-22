//! Remote content: the `[remote]` modes the `config` op serves, and which image URLs a clip
//! holds.
//!
//! The image scan lives here, not in the daemon, because three parties must agree on it: the
//! daemon fetches exactly the URLs [`image_spans`] finds, and each front-end swaps exactly
//! those spans for the cached files it gets back. The QuickShell dialog can't link this, so
//! `examples/quickshell/Clipborg/preview.js` (`imageSpans`) carries the same two patterns;
//! the tests below and there use the same inputs.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::sync::LazyLock;

/// How a kind of remote content is loaded: never, on an explicit key or command, or
/// automatically. Every kind defaults to `off`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RemoteMode {
    #[default]
    Off,
    /// Load only on an explicit request (`Ctrl+I` / `:fetch`), never on selection.
    Ask,
    /// Load on selection, still through the daemon and its rules.
    On,
}

impl RemoteMode {
    /// Lenient parse for a value served over the wire: anything this client doesn't know (a
    /// newer daemon's mode) is `off`, the one reading that can't leak anything.
    pub fn from_wire(v: Option<&serde_json::Value>) -> Self {
        match v.and_then(|v| v.as_str()) {
            Some("ask") => Self::Ask,
            Some("on") => Self::On,
            _ => Self::Off,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Ask => "ask",
            Self::On => "on",
        }
    }
}

/// The page a `url` clip holds — one http(s) URL, nothing else — which is what `fetch
/// kind=page_thumb` makes a card of. `None` for every other clip.
pub fn page_url(entry: &crate::Entry) -> Option<String> {
    let t = entry.content.as_deref()?.trim();
    (entry.category == "url" && is_http(t) && !t.contains(char::is_whitespace))
        .then(|| t.to_string())
}

/// Whether the first bytes of a file are a media container a player opens as itself: MP4 /
/// MOV / M4A (ISO BMFF), Matroska / WebM, Ogg, FLAC, WAV, MP3 (ID3 or a frame sync) or ADTS
/// AAC. Anything else is refused — above all a text playlist or manifest (HLS `#EXTM3U`, DASH
/// `<MPD`) saved under a media name, which a player would follow out to the network.
/// In this change the daemon uses it before it caches a download; the GPUI popup will use it
/// too, before opening a local file.
pub fn is_media_container(head: &[u8]) -> bool {
    let at = |i: usize, sig: &[u8]| head.get(i..i + sig.len()) == Some(sig);
    (head.len() >= 12
        && [&b"ftyp"[..], b"moov", b"mdat", b"free", b"wide", b"skip"]
            .iter()
            .any(|box_| at(4, box_)))
        || at(0, &[0x1A, 0x45, 0xDF, 0xA3])
        || at(0, b"OggS")
        || at(0, b"fLaC")
        || (at(0, b"RIFF") && at(8, b"WAVE"))
        || at(0, b"ID3")
        || (head.len() >= 2 && head[0] == 0xFF && head[1] & 0xE0 == 0xE0)
}

/// Which `[remote]` mode governs a clip's `fetch`: the page card for a URL clip, its
/// Markdown images otherwise.
pub fn mode_key(entry: &crate::Entry) -> &'static str {
    if page_url(entry).is_some() {
        "page_thumbnails"
    } else {
        "preview_images"
    }
}

/// Most image URLs one `fetch` will consider; the rest of a clip's images stay placeholders.
pub const MAX_IMAGES: usize = 16;

/// One image reference in a clip's Markdown: where it is, its alt text, and its URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageSpan {
    /// Byte range of the whole reference (`![alt](url "t")` or the `<img …>` tag).
    pub range: Range<usize>,
    pub alt: String,
    pub url: String,
}

// `![alt](url)`, `![alt](<url>)`, `![alt](url "title")`, one level of parens in the url.
// Reference-style images (`![alt][ref]`) are not matched: they stay placeholders.
static INLINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"!\[([^\[\]\n]*)\]\(\s*(?:<([^<>\n]*)>|((?:[^\s()<>]|\([^\s()<>]*\))+))(?:\s+"[^"\n]*")?\s*\)"#,
    )
    .unwrap()
});
// `<img … src="url" …>`, any quoting, any case.
static IMG_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<img\b[^>]*?\ssrc\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))[^>]*>"#).unwrap()
});
static IMG_ALT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\salt\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#).unwrap());
static OPENER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^ {0,3}(?:(`{3,})[^`]*|(~{3,}).*)$").unwrap());
static CLOSER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^ {0,3}(`{3,}|~{3,})[ \t]*$").unwrap());

/// Every image reference in `md` outside fenced code, in source order. A `\![` is not an
/// image. URLs of any scheme are returned; [`image_urls`] narrows to http(s).
pub fn image_spans(md: &str) -> Vec<ImageSpan> {
    let mut out = Vec::new();
    for range in prose_runs(md) {
        spans_in(&md[range.clone()], range.start, &mut out);
    }
    out
}

/// The distinct http(s) image URLs of `md`, in first-seen order, at most [`MAX_IMAGES`].
pub fn image_urls(md: &str) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    for s in image_spans(md) {
        if is_http(&s.url) && !urls.contains(&s.url) {
            urls.push(s.url);
            if urls.len() == MAX_IMAGES {
                break;
            }
        }
    }
    urls
}

fn is_http(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn spans_in(text: &str, base: usize, out: &mut Vec<ImageSpan>) {
    let mut found: Vec<ImageSpan> = Vec::new();
    for c in INLINE.captures_iter(text) {
        let m = c.get(0).unwrap();
        if text[..m.start()].ends_with('\\') {
            continue;
        }
        let url = c.get(2).or_else(|| c.get(3)).map_or("", |u| u.as_str());
        found.push(ImageSpan {
            range: base + m.start()..base + m.end(),
            alt: c[1].to_string(),
            url: url.trim().to_string(),
        });
    }
    for c in IMG_TAG.captures_iter(text) {
        let m = c.get(0).unwrap();
        let url = c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3));
        let alt = IMG_ALT
            .captures(m.as_str())
            .and_then(|a| a.get(1).or_else(|| a.get(2)).or_else(|| a.get(3)))
            .map_or("", |a| a.as_str());
        found.push(ImageSpan {
            range: base + m.start()..base + m.end(),
            alt: alt.to_string(),
            url: url.map_or("", |u| u.as_str()).trim().to_string(),
        });
    }
    found.sort_by_key(|s| s.range.start);
    out.extend(found);
}

/// Byte ranges of `md` outside fenced code blocks, by the same CommonMark rules the
/// front-ends' disarming uses (an unclosed fence runs to the end).
fn prose_runs(md: &str) -> Vec<Range<usize>> {
    let mut runs = Vec::new();
    let mut start = 0;
    let mut at = 0;
    let mut fence: Option<(char, usize)> = None;
    for line in md.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let end = at + line.len();
        match fence {
            Some((ch, len)) => {
                if let Some(c) = CLOSER.captures(body)
                    && c[1].starts_with(ch)
                    && c[1].len() >= len
                {
                    fence = None;
                    start = end;
                }
            }
            None => {
                if let Some(c) = OPENER.captures(body) {
                    let run = c.get(1).or_else(|| c.get(2)).unwrap().as_str();
                    fence = Some((run.chars().next().unwrap(), run.len()));
                    if at > start {
                        runs.push(start..at);
                    }
                }
            }
        }
        at = end;
    }
    if fence.is_none() && md.len() > start {
        runs.push(start..md.len());
    }
    runs
}

/// What a downloaded or copied file may be: what both GUIs' players open. The daemon gates
/// downloads on it and the GUI gates the player on it. The QuickShell dialog can't link this;
/// `examples/quickshell/Clipborg/preview.js` carries the same list.
pub const MEDIA_EXTS: &[&str] = &[
    "mp4", "m4v", "webm", "mkv", "mov", "m4a", "mp3", "ogg", "oga", "opus", "flac", "wav", "aac",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(md: &str) -> Vec<String> {
        image_urls(md)
    }

    #[test]
    fn finds_inline_and_tag_images() {
        assert_eq!(urls("![a](http://h/x.png)"), ["http://h/x.png"]);
        assert_eq!(urls("![a](<http://h/x y.png>)"), ["http://h/x y.png"]);
        assert_eq!(urls(r#"![a](http://h/x.png "t")"#), ["http://h/x.png"]);
        assert_eq!(urls("![a](http://h/Foo_(b).png)"), ["http://h/Foo_(b).png"]);
        assert_eq!(
            urls(r#"<img src="https://h/i.gif" alt="z">"#),
            ["https://h/i.gif"]
        );
        assert_eq!(urls("<IMG alt=q SRC=https://h/i.gif>"), ["https://h/i.gif"]);
        // a badge's image is an image; its link target is not
        assert_eq!(
            urls("[![b](https://h/badge.svg)](https://h/repo)"),
            ["https://h/badge.svg"]
        );
    }

    #[test]
    fn skips_what_is_not_a_rendered_remote_image() {
        assert!(urls(r"\![a](http://h/x.png)").is_empty());
        assert!(urls("[a](http://h/x.png)").is_empty());
        assert!(urls("![a](/local/x.png)").is_empty());
        assert!(urls("![a](file:///x.png)").is_empty());
        assert!(urls("![a][ref]\n\n[ref]: http://h/x.png").is_empty());
        assert!(urls("```\n![a](http://h/x.png)\n```\n").is_empty());
        assert!(urls("~~~~\n![a](http://h/x.png)\n~~~\n").is_empty());
        // an unclosed fence runs to the end
        assert!(urls("```\n![a](http://h/x.png)").is_empty());
    }

    #[test]
    fn text_after_a_fence_counts() {
        let md = "```\ncode\n```\n![a](http://h/1.png)\n";
        assert_eq!(urls(md), ["http://h/1.png"]);
        let s = image_spans(md);
        assert_eq!(&md[s[0].range.clone()], "![a](http://h/1.png)");
    }

    #[test]
    fn dedups_and_caps() {
        let md = "![a](http://h/1.png) ![b](http://h/1.png)";
        assert_eq!(urls(md), ["http://h/1.png"]);
        let many: String = (0..40)
            .map(|i| format!("![x](http://h/{i}.png)\n"))
            .collect();
        assert_eq!(urls(&many).len(), MAX_IMAGES);
    }

    #[test]
    fn spans_carry_alt_and_range_in_order() {
        let md = r#"x <img alt="cat" src="http://h/c.png"> y ![dog](http://h/d.png)"#;
        let s = image_spans(md);
        assert_eq!(s.len(), 2);
        assert_eq!(
            (s[0].alt.as_str(), s[0].url.as_str()),
            ("cat", "http://h/c.png")
        );
        assert_eq!(
            (s[1].alt.as_str(), s[1].url.as_str()),
            ("dog", "http://h/d.png")
        );
        assert_eq!(&md[s[1].range.clone()], "![dog](http://h/d.png)");
    }

    #[test]
    fn url_clips_get_a_page_card() {
        let e = |cat: &str, c: &str| crate::Entry {
            category: cat.into(),
            content: Some(c.into()),
            ..Default::default()
        };
        assert_eq!(
            page_url(&e("url", " https://example.com/a \n")).as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(page_url(&e("text", "https://example.com/a")), None);
        assert_eq!(page_url(&e("url", "ftp://example.com/a")), None);
        assert_eq!(page_url(&e("url", "https://a.com b")), None);
        assert_eq!(mode_key(&e("url", "https://a.com")), "page_thumbnails");
        assert_eq!(
            mode_key(&e("text", "![x](https://a.com/x.png)")),
            "preview_images"
        );
    }

    #[test]
    fn media_containers_by_their_bytes() {
        let ok: &[&[u8]] = &[
            b"\x00\x00\x00\x20ftypisom\x00\x00",
            b"\x1A\x45\xDF\xA3\x01\x00",
            b"OggS\x00\x02",
            b"fLaC\x00\x00",
            b"RIFF\x24\x00\x00\x00WAVEfmt ",
            b"ID3\x04\x00",
            b"\xFF\xFB\x90\x00",
            b"\xFF\xF1\x50\x80",
        ];
        for h in ok {
            assert!(is_media_container(h), "{h:?}");
        }
        let refused: &[&[u8]] = &[
            b"#EXTM3U\n#EXTINF:1,\nhttp://127.0.0.1:9/a.ts\n",
            b"<?xml version=\"1.0\"?><MPD",
            b"<html>",
            b"",
            b"ftyp",
        ];
        for h in refused {
            assert!(!is_media_container(h), "{h:?}");
        }
    }

    #[test]
    fn modes_parse_leniently_from_the_wire() {
        use serde_json::json;
        assert_eq!(RemoteMode::from_wire(Some(&json!("ask"))), RemoteMode::Ask);
        assert_eq!(RemoteMode::from_wire(Some(&json!("on"))), RemoteMode::On);
        assert_eq!(RemoteMode::from_wire(Some(&json!("auto"))), RemoteMode::Off);
        assert_eq!(RemoteMode::from_wire(None), RemoteMode::Off);
    }
}
