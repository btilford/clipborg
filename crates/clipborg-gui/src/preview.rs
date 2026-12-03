//! What the preview pane renders a clip as: Markdown, highlighted code, or plain text.
//!
//! Everything is rendered through gpui-component's Markdown `TextView`; code is wrapped in a
//! fenced block whose info string names the language, and the syntect backend highlights it.
//! One renderer means one look for code whether it arrived bare or inside a Markdown note.
//!
//! The language comes from the entry's `filetype` when nvim supplied one (the TUI's rule), and
//! otherwise from a deliberately small content sniffer. A wrong guess costs wrong colours, so
//! the sniffer only answers when a signal is strong, and plain text is the fallback.

use clipborg_ipc::remote::MEDIA_EXTS;
use clipborg_ipc::{Entry, PageMeta};

/// Past this, highlighting and Markdown layout cost more than a preview is worth. Plain text
/// still renders (truncated by the caller).
pub const RICH_MAX_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Markdown,
    Code(String),
    Plain,
}

/// nvim filetypes that are prose, not code — same list the daemon's categorizer uses.
const PROSE_FILETYPES: [&str; 4] = ["text", "markdown", "gitcommit", "mail"];

pub fn classify(e: &Entry, content: &str) -> Kind {
    if content.len() > RICH_MAX_BYTES {
        return Kind::Plain;
    }
    if let Some(ft) = e.filetype.as_deref().filter(|f| !f.is_empty()) {
        return match ft {
            "markdown" | "md" | "vimwiki" => Kind::Markdown,
            f if PROSE_FILETYPES.contains(&f) => Kind::Plain,
            f => Kind::Code(fence_lang(f).to_string()),
        };
    }
    // Unambiguous signals first, then Markdown, then keyword guesses: a Markdown note with a
    // fenced `fn main` must stay Markdown, while a shebang script with `# ` comments is code.
    if let Some(lang) = sniff_strong(content) {
        return Kind::Code(lang.to_string());
    }
    if looks_like_markdown(content) {
        return Kind::Markdown;
    }
    if let Some(lang) = sniff_code(content) {
        return Kind::Code(lang.to_string());
    }
    if e.category == "code" {
        // The daemon is sure it's code but not of what; a fence without a language still
        // gets the monospace code-block treatment.
        return Kind::Code(String::new());
    }
    Kind::Plain
}

/// The Markdown source to hand the `TextView`. `fetched` maps a remote image URL to the local
/// file the daemon cached it in (`fetch`); only those images are shown, everything else stays a
/// placeholder link.
pub fn markdown_source(
    kind: &Kind,
    content: &str,
    fetched: &dyn Fn(&str) -> Option<String>,
) -> String {
    match kind {
        Kind::Markdown => disarm_images_with(content, fetched),
        Kind::Code(lang) => fenced(lang, content),
        Kind::Plain => fenced("", content),
    }
}

/// Markdown with every image turned into a plain link, so rendering a clip never loads anything.
///
/// GPUI's `img()` loads a URI through the app's HTTP client, and the QuickShell dialog's Markdown
/// reader was verified to fetch `![](http://…)` just to render it: previewing a copied tracking
/// pixel would tell its host what you copied. Remote loading is meant to be an explicit opt-in
/// (`[remote]`, a later change), never a side effect of moving the selection. This is the
/// first of two guards; the popup's `TextView` also resolves only local files
/// ([`local_image_path`]), so anything that slips past here still loads nothing.
///
/// Only true fenced code blocks are left literal, by CommonMark's rules: an opener is up to 3
/// spaces, then 3+ backticks with no backtick in the rest of the line, or 3+ tildes; the
/// closer is the same character, at least as long, up to 3 spaces before it and only
/// whitespace after; an unclosed fence runs to the end. Everywhere else — indented lines and
/// inline code spans included — a badge `[![alt](img)](url)` becomes one link `[🖼 alt](url)`,
/// any other `![` not preceded by `\` becomes `[🖼 ` (inline, reference and shortcut images all
/// turn into links to the same target), and raw `<img …>` tags, in any case and even spanning
/// lines, become `🖼`. Then raw HTML that could still fetch, or open an HTML block, is
/// escaped ([`escape_html`]). Disarming inside code spans and indented code costs some fidelity
/// (`[🖼 x](y)` where `![x](y)` was written) and is deliberate: telling those apart line by
/// line is exactly what a crafted clip can fool. The QML dialog applies the same rules
/// (`examples/quickshell/Clipborg/preview.js`), so both front-ends agree.
/// (Test-only: the popup always goes through [`disarm_images_with`], with whatever was fetched.)
#[cfg(test)]
pub fn disarm_images(md: &str) -> String {
    disarm_images_with(md, &|_| None)
}

/// [`disarm_images`], except that an image whose URL `fetched` resolves to a local file (one
/// the daemon downloaded under `[remote]`) is kept as an image of that file. The spans are
/// the daemon's own ([`clipborg_ipc::remote::image_spans`]), so what was fetched and what is
/// swapped are the same references. The swap happens before disarming, behind placeholders
/// disarming can't touch, and is restored after it: nothing in a clip can forge one, because
/// the placeholders use private-use characters a clip's own copies of are removed first.
pub fn disarm_images_with(md: &str, fetched: &dyn Fn(&str) -> Option<String>) -> String {
    use regex::Regex;
    use std::sync::LazyLock;
    static OPENER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^ {0,3}(?:(`{3,})[^`]*|(~{3,}).*)$").unwrap());
    static CLOSER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^ {0,3}(`{3,}|~{3,})[ \t]*$").unwrap());
    static BADGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[!\[([^\[\]\n]*)\]\([^()\s]*\)\]\(").unwrap());
    static IMG_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<img\b[^>]*>").unwrap());

    // Runs over a whole stretch of non-fence text at once, so a tag split across lines is
    // still one match.
    let disarm = |s: &str| -> String {
        // A clip's own placeholder characters go first, so only ours survive to be restored.
        let s: String = s
            .chars()
            .filter(|c| !matches!(c, '\u{E000}' | '\u{E001}'))
            .collect();
        let mut kept: Vec<String> = Vec::new();
        let mut swapped = String::with_capacity(s.len());
        let mut at = 0;
        for span in clipborg_ipc::remote::image_spans(&s) {
            let Some(path) = fetched(&span.url) else {
                continue;
            };
            swapped.push_str(&s[at..span.range.start]);
            swapped.push_str(&format!("\u{E000}{}\u{E001}", kept.len()));
            let alt: String = span
                .alt
                .chars()
                .filter(|c| !matches!(c, '[' | ']' | '<' | '>' | '\\' | '\n' | '\r'))
                .collect();
            kept.push(format!("![{alt}]({})", file_uri_of(&path)));
            at = span.range.end;
        }
        swapped.push_str(&s[at..]);
        let s = swapped;

        let s = BADGE.replace_all(&s, "[\u{1F5BC} ${1}](");
        let s = IMG_TAG.replace_all(&s, "\u{1F5BC}");
        let mut out = String::with_capacity(s.len() + 8);
        let mut prev = None;
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '!' && chars.peek() == Some(&'[') && prev != Some('\\') {
                chars.next();
                out.push_str("[\u{1F5BC} ");
                prev = Some('[');
                continue;
            }
            out.push(c);
            prev = Some(c);
        }
        let mut out = escape_html(&out);
        for (i, image) in kept.iter().enumerate() {
            out = out.replacen(&format!("\u{E000}{i}\u{E001}"), image, 1);
        }
        out
    };

    let mut out = String::with_capacity(md.len());
    let mut text = String::new();
    // (fence character, opener length) while inside a fenced block
    let mut fence: Option<(char, usize)> = None;
    for line in md.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        match fence {
            Some((ch, len)) => {
                if let Some(c) = CLOSER.captures(body)
                    && c[1].starts_with(ch)
                    && c[1].len() >= len
                {
                    fence = None;
                }
                out.push_str(line);
            }
            None => {
                if let Some(c) = OPENER.captures(body) {
                    let run = c.get(1).or_else(|| c.get(2)).unwrap().as_str();
                    fence = Some((run.chars().next().unwrap(), run.len()));
                    out.push_str(&disarm(&std::mem::take(&mut text)));
                    out.push_str(line);
                } else {
                    text.push_str(line);
                }
            }
        }
    }
    out.push_str(&disarm(&text));
    out
}

/// The raw-HTML half of [`disarm_images`], run after the image rules: escape (`&lt;`) the `<`
/// of any tag with attributes (Qt's reader fetches `background="…"` and CSS `url(…)` in
/// `style`), of any `<style` / `<link`, opening or closing, and of any tag at the start of a
/// line after up to 3 spaces (it would open an HTML block, turning a following fence into raw
/// HTML). Inline tags without attributes (`<b>`, `<br>`) stay. Mirrors the QML dialog's
/// `/<(?=(?:[A-Za-z][\w:-]*[^>]*=|\/?(?:style|link)\b))/gi` and
/// `/(^|\n)( {0,3})<(?=[A-Za-z\/!?])/g`.
fn escape_html(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    for (i, _) in s.match_indices('<') {
        let after = &s[i + 1..];
        let next = after.bytes().next();
        // a tag with an `=` before its `>` (or before the end, when it never closes)
        let has_attrs = next.is_some_and(|c| c.is_ascii_alphabetic())
            && after[..after.find('>').unwrap_or(after.len())].contains('=');
        let style_or_link = {
            let name = after.strip_prefix('/').unwrap_or(after);
            ["style", "link"].iter().any(|t| {
                name.get(..t.len())
                    .is_some_and(|n| n.eq_ignore_ascii_case(t))
                    && !name[t.len()..]
                        .bytes()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')
            })
        };
        let line_start = next.is_some_and(|c| c.is_ascii_alphabetic() || b"/!?".contains(&c)) && {
            let lead = b[..i].iter().rev().take_while(|&&c| c == b' ').count();
            lead <= 3 && (i == lead || b[i - lead - 1] == b'\n')
        };
        if has_attrs || style_or_link || line_start {
            out.push_str(&s[last..i]);
            out.push_str("&lt;");
            last = i + 1;
        }
    }
    out.push_str(&s[last..]);
    out
}

/// The preview's image resolver: the local file an image URI names, or `None` to refuse it.
///
/// Only an absolute path (not `//host/…`, which is a scheme-relative URL) or a `file://` URI
/// with an empty or `localhost` host resolves. Every other scheme — `http`, `https`, `data`,
/// `ftp`, … — and every relative reference is refused, so the `TextView` can never be made
/// to fetch anything however the Markdown got past [`disarm_images`].
pub fn local_image_path(uri: &str) -> Option<std::path::PathBuf> {
    let path = if uri.starts_with('/') {
        if uri.starts_with("//") {
            return None;
        }
        uri.to_string()
    } else {
        let (scheme, rest) = uri.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        if !rest.starts_with('/') || rest.starts_with("//") {
            return None;
        }
        percent_decode(rest.split(['?', '#']).next().unwrap_or(rest))?
    };
    Some(std::path::PathBuf::from(path))
}

fn images(n: usize) -> String {
    if n == 1 {
        "1 remote image".into()
    } else {
        format!("{n} remote images")
    }
}

/// The dim line that says a URL clip's page card exists but `[remote] page_thumbnails` keeps
/// it off. The action leads, so a narrow pane that cuts the line keeps the part to act on, and
/// the noun is the one Ctrl-I's "page previews are off" uses. Same words as the QML dialog's
/// `PAGE_OFF_HINT` (`preview.js`).
pub const PAGE_OFF_HINT: &str = "set [remote] page_thumbnails = \"ask\" for page previews";
/// [`PAGE_OFF_HINT`] for a Markdown clip's images under `[remote] preview_images`.
pub const IMAGES_OFF_HINT: &str = "set [remote] preview_images = \"ask\" for remote images";

/// [`PAGE_OFF_HINT`] (a URL clip) or [`IMAGES_OFF_HINT`] when the clip has remote content to show — a URL clip (`page`, its page
/// card) or Markdown holding `images` remote images — and `mode`, the one `remote::mode_key`
/// picks for that clip (the same one Ctrl-I / `:fetch` checks), is `off`. `None` in `ask` / `on`
/// (their own line says how to load it) and for clips with nothing remote. Same rule as the QML
/// dialog's `remoteOffHint`.
pub fn remote_off_hint(
    mode: clipborg_ipc::RemoteMode,
    page: bool,
    images: usize,
) -> Option<&'static str> {
    (mode == clipborg_ipc::RemoteMode::Off && (page || images > 0)).then_some(if page {
        PAGE_OFF_HINT
    } else {
        IMAGES_OFF_HINT
    })
}

/// [`remote_off_hint`] for a previewed clip under the daemon's `config`: the mode is the one
/// `remote::mode_key` picks, exactly as Ctrl-I / `:fetch` does.
pub fn entry_remote_off_hint(e: &Entry, config: &clipborg_ipc::ConfigResp) -> Option<&'static str> {
    remote_off_hint(
        config.remote_mode(clipborg_ipc::remote::mode_key(e)),
        clipborg_ipc::remote::page_url(e).is_some(),
        e.content
            .as_deref()
            .map_or(0, |t| clipborg_ipc::remote::image_urls(t).len()),
    )
}

/// The line over a Markdown preview that holds remote images: what there is, and how to load
/// it. `None` when there is nothing to say (no images, `off`, or all of them shown). Same
/// words as the QML dialog's `remoteHint` (`preview.js`).
pub fn remote_hint(
    mode: clipborg_ipc::RemoteMode,
    total: usize,
    fetched: Option<&clipborg_ipc::FetchResp>,
    fetching: bool,
) -> Option<String> {
    use clipborg_ipc::RemoteMode;
    if total == 0 || mode == RemoteMode::Off {
        return None;
    }
    if fetching || (mode == RemoteMode::On && fetched.is_none()) {
        return Some(format!("\u{1F5BC} loading {}…", images(total)));
    }
    match fetched {
        None => Some(format!(
            "\u{1F5BC} {} · Ctrl+I or :fetch to load",
            images(total)
        )),
        Some(r) => {
            let loaded = r.items.iter().filter(|i| i.path.is_some()).count();
            let refused: Vec<&str> = r
                .items
                .iter()
                .filter_map(|i| i.refused.as_deref())
                .collect();
            (loaded < total).then(|| {
                format!(
                    "\u{1F5BC} {loaded} of {} loaded{}",
                    images(total),
                    refused_suffix(&refused)
                )
            })
        }
    }
}

/// The line over a URL clip's card while there is no card: what `[remote] page_thumbnails`
/// will do, or why it didn't. `None` once the card has its thumbnail. Same words as the QML
/// dialog's `pageHint` (`preview.js`).
pub fn page_hint(
    mode: clipborg_ipc::RemoteMode,
    fetched: Option<&clipborg_ipc::FetchResp>,
    fetching: bool,
) -> Option<String> {
    use clipborg_ipc::RemoteMode;
    if mode == RemoteMode::Off {
        return None;
    }
    if fetching || (mode == RemoteMode::On && fetched.is_none()) {
        return Some("\u{1F310} loading page preview…".into());
    }
    let Some(r) = fetched else {
        return Some("\u{1F310} page preview · Ctrl+I or :fetch to load".into());
    };
    match r.items.first() {
        None => Some("\u{1F310} no page preview: nothing came back".into()),
        Some(i) if i.path.is_some() => None,
        Some(i) => Some(format!(
            "\u{1F310} no page preview: {}",
            i.refused.as_deref().unwrap_or("nothing came back")
        )),
    }
}

/// What a URL clip's card says: the clip's title (its own over the page's), and the page's
/// site and description from this fetch or, before one, from what the entry has saved
/// (`[remote] metadata`). `None` when there is nothing to say.
pub fn card_meta(e: &Entry, fetched: Option<&PageMeta>) -> Option<PageMeta> {
    // a value the user hid (`:title` set to "") stays hidden, whatever the page says now
    let hidden = |key: &str| e.meta.get(key).is_some_and(|v| v.is_empty());
    let pick = |key: &str, from_fetch: Option<&String>| {
        if hidden(key) {
            return None;
        }
        from_fetch
            .filter(|v| !v.trim().is_empty())
            .cloned()
            .or_else(|| e.meta(key).map(String::from))
    };
    let m = PageMeta {
        title: e
            .title()
            .map(String::from)
            .or_else(|| pick("title", fetched.and_then(|f| f.title.as_ref()))),
        site: pick("site", fetched.and_then(|f| f.site.as_ref())),
        description: pick("description", fetched.and_then(|f| f.description.as_ref())),
    };
    (m.title.is_some() || m.site.is_some() || m.description.is_some()).then_some(m)
}

/// A clip's tags as the preview shows them: `#work  #to-read`.
pub fn tag_line(tags: &[String]) -> String {
    tags.iter()
        .map(|t| format!("#{t}"))
        .collect::<Vec<_>>()
        .join("  ")
}

/// The card's source line: `Site name · host`, or the host alone.
pub fn site_line(site: Option<&str>, url: &str) -> String {
    let host = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    match site.filter(|s| !s.trim().is_empty()) {
        Some(s) if !s.eq_ignore_ascii_case(host) => format!("{s} · {host}"),
        _ => host.to_string(),
    }
}

/// What the player opens: [`MEDIA_EXTS`], shared with the daemon.
pub fn is_media_path(p: &str) -> bool {
    p.rsplit_once('.')
        .is_some_and(|(_, ext)| MEDIA_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// A copied path to a local media file (an absolute path or a `file://` URI), or a file
/// manager's copy of one (a `files` uri-list: its first file, as "Open first file" uses).
/// Same rule as the QML dialog's `localMedia` (`preview.js`).
pub fn local_media(e: &Entry) -> Option<String> {
    let content = e.content.as_deref()?;
    let t = match e.category.as_str() {
        "file-path" | "text" => content.trim(),
        "files" => content
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))?,
        _ => return None,
    };
    let path = if t.len() > 7
        && t.get(..7)
            .is_some_and(|s| s.eq_ignore_ascii_case("file://"))
    {
        let rest = &t[7..];
        percent_decode(rest.strip_prefix("localhost").unwrap_or(rest))?
    } else {
        t.to_string()
    };
    (path.starts_with('/') && !path.contains('\n') && is_media_path(&path)).then_some(path)
}

/// What Space on clip `id` does while `busy` is the clip a media fetch is running for.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "media"), allow(dead_code))]
pub enum FetchSlot {
    Free,
    /// This very clip is already being fetched.
    Same,
    /// Another clip holds the slot (one at a time): queue this one behind it.
    Queue,
}

#[cfg_attr(not(feature = "media"), allow(dead_code))]
pub fn fetch_slot(busy: Option<i64>, id: i64) -> FetchSlot {
    match busy {
        None => FetchSlot::Free,
        Some(b) if b == id => FetchSlot::Same,
        Some(_) => FetchSlot::Queue,
    }
}

/// The line about a URL clip's remote media (`[remote] media`). Same words as the QML
/// dialog's `mediaHint`.
pub fn media_hint(
    mode: clipborg_ipc::RemoteMode,
    fetched: Option<&clipborg_ipc::FetchResp>,
    fetching: bool,
) -> Option<String> {
    if mode != clipborg_ipc::RemoteMode::Ask {
        return None;
    }
    if fetching {
        return Some("\u{25B6} fetching media…".into());
    }
    let Some(r) = fetched else {
        return Some("\u{25B6} media · Space in the preview or :play to fetch and play".into());
    };
    match r.items.first() {
        Some(i) if i.path.is_some() || i.stream.is_some() => None,
        i => Some(format!(
            "\u{25B6} no media: {}",
            i.and_then(|i| i.refused.as_deref())
                .unwrap_or("nothing came back")
        )),
    }
}

/// Media that is there to play (a local file, or already fetched) but not opened yet: opening
/// waits for Space. Same words as the QML dialog's `LOCAL_MEDIA_HINT`.
pub const READY_MEDIA_HINT: &str = "\u{25B6} media · Space in the preview or :play to play";

/// The status line after a page card's `fetch`.
pub fn page_summary(r: &clipborg_ipc::FetchResp) -> String {
    match r.items.first() {
        Some(i) if i.path.is_some() => "fetched the page preview".into(),
        Some(i) => format!(
            "no page preview: {}",
            i.refused.as_deref().unwrap_or("nothing came back")
        ),
        None => "no page preview".into(),
    }
}

/// The status line after a `fetch`: `fetched 2 images · 1 refused: private address`.
pub fn fetch_summary(loaded: usize, refused: &[&str]) -> String {
    let what = if loaded == 1 { "image" } else { "images" };
    format!("fetched {loaded} {what}{}", refused_suffix(refused))
}

fn refused_suffix(refused: &[&str]) -> String {
    match refused.first() {
        None => String::new(),
        Some(first) => format!(" · {} refused: {first}", refused.len()),
    }
}

/// A `file://` URI for a local path, percent-encoding everything but unreserved characters and
/// `/`, so a path with spaces or parentheses is still one Markdown link destination.
/// [`local_image_path`] decodes it back.
pub fn file_uri_of(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `%XX` decoding for a `file://` path; `None` on a malformed escape or non-UTF-8 result.
fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Wrap `content` in a backtick fence longer than any backtick run inside it, so a clip that
/// itself contains ``` can't close the block early.
fn fenced(lang: &str, content: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in content.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat((longest + 1).max(3));
    let body = content.strip_suffix('\n').unwrap_or(content);
    format!("{fence}{lang}\n{body}\n{fence}\n")
}

/// vim filetype → a token syntect's `find_syntax_by_token` knows.
fn fence_lang(ft: &str) -> &str {
    match ft {
        "sh" | "zsh" | "bash" => "bash",
        "javascriptreact" => "jsx",
        "typescriptreact" => "tsx",
        "dockerfile" => "Dockerfile",
        "make" => "makefile",
        "cs" => "c#",
        "jsonc" => "json",
        "yaml.ansible" => "yaml",
        other => other,
    }
}

/// Signals that can't be prose: a shebang, a whole valid JSON document, an XML/HTML prolog,
/// a unified diff.
fn sniff_strong(s: &str) -> Option<&'static str> {
    let t = s.trim_start();
    if let Some(first) = t.lines().next()
        && let Some(shebang) = first.strip_prefix("#!")
    {
        let interp = shebang.split_whitespace().last().unwrap_or("");
        let interp = interp.rsplit('/').next().unwrap_or(interp);
        return Some(match interp {
            i if i.starts_with("python") => "python",
            "node" | "deno" | "bun" => "javascript",
            "ruby" => "ruby",
            "perl" => "perl",
            "lua" => "lua",
            _ => "bash",
        });
    }
    let first = t.chars().next()?;
    if (first == '{' || first == '[') && serde_json::from_str::<serde_json::Value>(t).is_ok() {
        return Some("json");
    }
    if t.starts_with("<?xml") {
        return Some("xml");
    }
    if t.starts_with("<!DOCTYPE html") || t.starts_with("<html") {
        return Some("html");
    }
    if t.starts_with("diff --git") || (t.starts_with("--- ") && t.contains("\n+++ ")) {
        return Some("diff");
    }
    None
}

/// Keyword and shape guesses, for content Markdown detection didn't claim.
fn sniff_code(s: &str) -> Option<&'static str> {
    let t = s.trim_start();

    let has = |needle: &str| t.lines().any(|l| l.trim_start().starts_with(needle));
    if has("fn ") && (t.contains("let ") || t.contains("->") || t.contains("::"))
        || has("impl ")
        || has("use std")
    {
        return Some("rust");
    }
    if has("def ") && t.contains(':') || has("from ") && t.contains(" import ") {
        return Some("python");
    }
    if has("local ") && (t.contains(" = ") || t.contains("function"))
        || t.contains("vim.") && has("local ")
    {
        return Some("lua");
    }
    if has("package ") && t.contains("func ") {
        return Some("go");
    }
    let upper = t.to_ascii_uppercase();
    if [
        "SELECT ",
        "INSERT INTO",
        "UPDATE ",
        "DELETE FROM",
        "CREATE TABLE",
        "WITH ",
    ]
    .iter()
    .any(|k| upper.starts_with(k))
    {
        return Some("sql");
    }
    if has("const ") && (t.contains("=>") || t.contains("require("))
        || has("import ") && t.contains(" from '")
    {
        return Some("javascript");
    }
    // Config files: look past a leading comment block. `[section]` headers or `key = value`
    // lines; TOML when values look typed, INI (systemd units etc.) otherwise.
    let body: Vec<&str> = t
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with(';'))
        .collect();
    let is_section = |l: &&str| l.starts_with('[') && l.ends_with(']');
    let is_assign = |l: &&str| {
        l.split_once('=').is_some_and(|(k, _)| {
            let k = k.trim();
            !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || "_-.".contains(c))
        })
    };
    if !body.is_empty()
        && (body.first().is_some_and(is_section)
            || body.iter().all(|l| is_section(l) || is_assign(l)))
        && body.iter().any(is_assign)
    {
        let toml_ish = body.iter().any(|l| {
            l.contains("= \"")
                || l.contains("= [")
                || l.ends_with("= true")
                || l.ends_with("= false")
        });
        return Some(if toml_ish { "toml" } else { "ini" });
    }
    if t.lines()
        .filter(|l| !l.trim().is_empty())
        .take(5)
        .all(is_yaml_line)
        && t.contains(":")
        && t.lines().count() > 1
    {
        return Some("yaml");
    }
    if looks_like_shell(t) {
        return Some("bash");
    }
    None
}

fn is_yaml_line(l: &str) -> bool {
    let l = l.trim_start();
    l.starts_with("- ")
        || l.starts_with('#')
        || l.split_once(':').is_some_and(|(k, _)| {
            !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || "_-.".contains(c))
        })
}

/// Most `code` clips in a terminal-heavy history are shell commands. Recognised by the first
/// word being a command-shaped token that is a known command or a path, or by shell syntax.
fn looks_like_shell(t: &str) -> bool {
    const COMMANDS: &[&str] = &[
        "sudo",
        "cd",
        "ls",
        "cp",
        "mv",
        "rm",
        "mkdir",
        "chmod",
        "chown",
        "echo",
        "cat",
        "grep",
        "rg",
        "find",
        "sed",
        "awk",
        "curl",
        "wget",
        "ssh",
        "scp",
        "rsync",
        "git",
        "git-spice",
        "docker",
        "podman",
        "kubectl",
        "helm",
        "systemctl",
        "journalctl",
        "cargo",
        "npm",
        "pnpm",
        "yarn",
        "pip",
        "uv",
        "python",
        "python3",
        "mise",
        "make",
        "tar",
        "export",
        "source",
        "paru",
        "pacman",
        "yay",
        "apt",
        "brew",
        "gpg",
        "tmux",
        "nvim",
        "env",
        "insmod",
        "modprobe",
        "for",
        "if",
        "while",
        "set",
        "printf",
        "tee",
        "xargs",
        "jq",
        "hyprctl",
        "stow",
    ];
    let first_line = t
        .lines()
        .next()
        .unwrap_or("")
        .trim_start_matches("! ")
        .trim();
    let word = first_line.split_whitespace().next().unwrap_or("");
    COMMANDS.contains(&word)
        || word.starts_with("./")
        || word.starts_with("~/")
        || (word.starts_with('/') && word.len() > 1)
        || first_line.contains(" | sudo ")
        || first_line.contains(" && ")
}

fn looks_like_markdown(s: &str) -> bool {
    let lines: Vec<&str> = s.lines().map(str::trim_start).collect();
    let hashy = |i: usize| lines.get(i).is_some_and(|l| l.starts_with('#'));
    let mut signals = 0;
    // Bullets and quotes alone are also YAML lists and email quoting; Markdown needs at least
    // one marker nothing else uses.
    let mut strong = false;
    for (i, l) in lines.iter().enumerate() {
        // A heading stands alone; a run of `#` lines is a shell/TOML/Python comment block.
        let heading = (l.starts_with("# ") || l.starts_with("## ") || l.starts_with("### "))
            && !(i > 0 && hashy(i - 1))
            && !hashy(i + 1);
        if heading || l.starts_with("```") || l.starts_with("- [ ]") || l.starts_with("- [x]") {
            signals += 2;
            strong = true;
        } else if l.starts_with("- ")
            || l.starts_with("* ")
            || l.starts_with("> ")
            || (l.starts_with('|') && l.ends_with('|'))
        {
            signals += 1;
        }
        if l.contains("](") && l.contains('[') {
            signals += 1;
            strong = true;
        }
    }
    strong && signals >= 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_slot_queues_a_second_clip() {
        assert_eq!(fetch_slot(None, 2), FetchSlot::Free);
        assert_eq!(fetch_slot(Some(2), 2), FetchSlot::Same);
        assert_eq!(fetch_slot(Some(1), 2), FetchSlot::Queue);
    }

    fn entry(category: &str, filetype: Option<&str>) -> Entry {
        Entry {
            category: category.into(),
            filetype: filetype.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn images_never_load() {
        let d = disarm_images;
        assert_eq!(d("![x](http://h/p.png)"), "[\u{1F5BC} x](http://h/p.png)");
        assert_eq!(
            d("a ![alt][ref]\n\n[ref]: http://h/p\n"),
            "a [\u{1F5BC} alt][ref]\n\n[ref]: http://h/p\n"
        );
        assert_eq!(d("[![b](i.svg)](https://ci)"), "[\u{1F5BC} b](https://ci)");
        assert_eq!(d("x <img src=\"http://h/p\"> y"), "x \u{1F5BC} y");
        assert_eq!(d("<IMG SRC=x>"), "\u{1F5BC}");
        // left alone: escaped, fenced code, plain links
        assert_eq!(d("\\![x](y)"), "\\![x](y)");
        assert_eq!(
            d("```\n![x](y)\n```\n![z](w)"),
            "```\n![x](y)\n```\n[\u{1F5BC} z](w)"
        );
        assert_eq!(d("~~~ md\n![x](y)\n~~~\n"), "~~~ md\n![x](y)\n~~~\n");
        assert_eq!(d("[a](b)\r\n"), "[a](b)\r\n");
        // disarmed now: code spans and indented blocks, which a crafted clip can fake
        assert_eq!(
            d("`![x](y)` and ![z](w)"),
            "`[\u{1F5BC} x](y)` and [\u{1F5BC} z](w)"
        );
        assert_eq!(d("para\n\n    ![x](y)\n"), "para\n\n    [\u{1F5BC} x](y)\n");
        // an indented image in a list item's continuation is not indented code
        assert_eq!(
            d("- a\n\n    ![x](http://t)"),
            "- a\n\n    [\u{1F5BC} x](http://t)"
        );
        // a tag split across lines
        assert_eq!(d("<img\nsrc=\"http://t\">"), "\u{1F5BC}");
        assert_eq!(d("a <IMG\n  SRC=x\n> b"), "a \u{1F5BC} b");
        // code spans that cross lines can't shield anything
        assert_eq!(d("`a\nb` ![x](u) `c\nd`"), "`a\nb` [\u{1F5BC} x](u) `c\nd`");
        // a backtick in the info string means it isn't a fence
        assert_eq!(d("``` a`b\n![x](u)\n```"), "``` a`b\n[\u{1F5BC} x](u)\n```");
        // a shorter run doesn't close a longer fence
        assert_eq!(d("````\n```\n![x](u)\n````"), "````\n```\n![x](u)\n````");
        // nor does a closer with text after it, or the other fence character
        assert_eq!(
            d("```\n``` x\n~~~\n![x](u)\n"),
            "```\n``` x\n~~~\n![x](u)\n"
        );
        // four spaces is not a fence opener
        assert_eq!(d("    ```\n![x](u)\n"), "    ```\n[\u{1F5BC} x](u)\n");
        // an image in an image's alt text
        assert_eq!(d("![![x](a)](b)"), "[\u{1F5BC} \u{1F5BC} x](b)");
        // raw HTML that Qt's reader fetches from (`background=`, CSS `url(…)`) or that opens
        // an HTML block (which would turn a following ``` into raw HTML) is escaped
        assert_eq!(
            d("<div>\n```\nx\n```\n</div>"),
            "&lt;div>\n```\nx\n```\n&lt;/div>"
        );
        assert_eq!(d("a <b>x</b>"), "a <b>x</b>");
        assert_eq!(
            d("<table background=\"u\"><tr><td>x</td></tr></table>"),
            "&lt;table background=\"u\"><tr><td>x</td></tr></table>"
        );
        assert_eq!(
            d("<style>b{background:url(u)}</style>"),
            "&lt;style>b{background:url(u)}&lt;/style>"
        );
        assert_eq!(
            d("x <span\n style=\"background:url(u)\">y</span>"),
            "x &lt;span\n style=\"background:url(u)\">y</span>"
        );
        assert_eq!(d("a <LINK rel=x> <br>"), "a &lt;LINK rel=x> <br>");
        assert_eq!(d("   <p>x\n    <q>"), "   &lt;p>x\n    <q>");
        assert_eq!(
            d("```\n<div style=\"x\">\n```"),
            "```\n<div style=\"x\">\n```"
        );
        // and the Markdown path uses it
        assert_eq!(
            markdown_source(&Kind::Markdown, "# T\n![p](http://h/p)\n", &|_| None),
            "# T\n[\u{1F5BC} p](http://h/p)\n"
        );
    }

    #[test]
    fn only_local_images_resolve() {
        use std::path::PathBuf;
        let l = local_image_path;
        assert_eq!(l("/tmp/a.png"), Some(PathBuf::from("/tmp/a.png")));
        assert_eq!(l("file:///tmp/a.png"), Some(PathBuf::from("/tmp/a.png")));
        assert_eq!(l("FILE:///tmp/a.png"), Some(PathBuf::from("/tmp/a.png")));
        assert_eq!(
            l("file://localhost/tmp/a%20b.png"),
            Some(PathBuf::from("/tmp/a b.png"))
        );
        for refused in [
            "http://h/p.png",
            "https://h/p.png",
            "HTTPS://h/p.png",
            "data:image/png;base64,AAAA",
            "ftp://h/p.png",
            "//h/p.png",
            "file://h/p.png",
            "file:////h/p.png",
            "file:///tmp/%zz.png",
            "a.png",
            "./a.png",
            "",
            "javascript:alert(1)",
        ] {
            assert_eq!(l(refused), None, "{refused}");
        }
    }

    /// `[remote] preview_images = ask|on`: an image the daemon fetched shows as its cached local
    /// file; every other image, and every raw-HTML rule, is exactly as with nothing fetched.
    #[test]
    fn fetched_images_swap_in_as_local_files() {
        let cached = |u: &str| match u {
            "http://h/a.png" => Some("/data/remote/4/aa.png".to_string()),
            "http://h/b.png" => Some("/data/my dir/(b).png".to_string()),
            _ => None,
        };
        let d = |s: &str| disarm_images_with(s, &cached);
        assert_eq!(
            d("![a](http://h/a.png)"),
            "![a](file:///data/remote/4/aa.png)"
        );
        // a path with spaces and parens is one destination, and resolves back to itself
        assert_eq!(
            d("![b](http://h/b.png)"),
            "![b](file:///data/my%20dir/%28b%29.png)"
        );
        assert_eq!(
            local_image_path("file:///data/my%20dir/%28b%29.png"),
            Some(std::path::PathBuf::from("/data/my dir/(b).png"))
        );
        // not fetched: still a placeholder link; in a fence: untouched
        assert_eq!(
            d("![a](http://h/a.png) ![z](http://h/z.png)"),
            "![a](file:///data/remote/4/aa.png) [\u{1F5BC} z](http://h/z.png)"
        );
        assert_eq!(
            d("```\n![a](http://h/a.png)\n```"),
            "```\n![a](http://h/a.png)\n```"
        );
        // an <img> tag becomes a Markdown image of the file; a badge keeps its link
        assert_eq!(
            d("<img alt=\"x\" src=\"http://h/a.png\" onerror=\"y\">"),
            "![x](file:///data/remote/4/aa.png)"
        );
        assert_eq!(
            d("[![a](http://h/a.png)](https://h/repo)"),
            "[![a](file:///data/remote/4/aa.png)](https://h/repo)"
        );
        // alt text can't break out of the image, and HTML around it is still escaped
        assert_eq!(
            d("![a](x)<b style=\"u\">![<i>](http://h/a.png)"),
            "[\u{1F5BC} a](x)&lt;b style=\"u\">![i](file:///data/remote/4/aa.png)"
        );
        // a clip can't forge a placeholder to smuggle in a swapped image
        assert_eq!(
            d("\u{E000}0\u{E001} ![a](http://h/a.png)"),
            "0 ![a](file:///data/remote/4/aa.png)"
        );
    }

    #[test]
    fn remote_off_hint_by_clip_and_mode() {
        use clipborg_ipc::RemoteMode::*;
        // (mode, URL clip, remote images) → hint shown
        for (mode, page, images, shown) in [
            // off: only clips that have something remote
            (Off, true, 0, true),
            (Off, false, 2, true),
            (Off, false, 0, false),
            // ask / on: their own line says how to load it
            (Ask, true, 0, false),
            (Ask, false, 2, false),
            (On, true, 0, false),
            (On, false, 2, false),
        ] {
            assert_eq!(
                remote_off_hint(mode, page, images),
                shown.then_some(if page { PAGE_OFF_HINT } else { IMAGES_OFF_HINT }),
                "{mode:?} page={page} images={images}"
            );
        }
    }

    /// The hint names the key to set and leads with it (a cut line keeps the action), in
    /// the same noun as the Ctrl-I message.
    #[test]
    fn remote_off_hint_names_its_key_first() {
        assert!(PAGE_OFF_HINT.starts_with("set [remote] page_thumbnails"));
        assert!(PAGE_OFF_HINT.ends_with("page previews"));
        assert!(IMAGES_OFF_HINT.starts_with("set [remote] preview_images"));
        assert!(IMAGES_OFF_HINT.ends_with("remote images"));
    }

    #[test]
    fn remote_off_hint_follows_the_fetch_mode_key() {
        use clipborg_ipc::ConfigResp;
        let clip = |content: &str| Entry {
            kind: "text".into(),
            content: Some(content.into()),
            ..Default::default()
        };
        // only `off_key` is off; the other mode is `ask`
        let config = |off_key: &str| {
            let mode = |k: &str| if k == off_key { "off" } else { "ask" };
            ConfigResp {
                remote: serde_json::json!({
                    "preview_images": mode("preview_images"),
                    "page_thumbnails": mode("page_thumbnails"),
                    "media": mode("media"),
                }),
                ..Default::default()
            }
        };
        let url = Entry {
            category: "url".into(),
            ..clip("https://example.org/page")
        };
        let md = clip("# t\n\n![a](https://example.org/a.png)");
        let plain = clip("just words");
        // the mode Ctrl-I / `:fetch` checks decides, so the hint and the key always agree
        let hint = entry_remote_off_hint;
        assert_eq!(hint(&url, &config("page_thumbnails")), Some(PAGE_OFF_HINT));
        assert_eq!(hint(&url, &config("preview_images")), None);
        assert_eq!(hint(&md, &config("preview_images")), Some(IMAGES_OFF_HINT));
        assert_eq!(hint(&md, &config("page_thumbnails")), None);
        // `media` is not the key for either: a URL clip's hint follows page_thumbnails
        assert_eq!(hint(&url, &config("media")), None);
        assert_eq!(hint(&plain, &config("preview_images")), None);
        // no `[remote]` at all (the default): every mode is off
        assert_eq!(hint(&url, &ConfigResp::default()), Some(PAGE_OFF_HINT));
        assert_eq!(hint(&md, &ConfigResp::default()), Some(IMAGES_OFF_HINT));
    }

    #[test]
    fn remote_hints() {
        use clipborg_ipc::{FetchItem, FetchResp, RemoteMode::*};
        assert_eq!(remote_hint(Off, 3, None, false), None);
        assert_eq!(remote_hint(Ask, 0, None, false), None);
        assert_eq!(
            remote_hint(Ask, 3, None, false).unwrap(),
            "\u{1F5BC} 3 remote images · Ctrl+I or :fetch to load"
        );
        assert_eq!(
            remote_hint(Ask, 1, None, true).unwrap(),
            "\u{1F5BC} loading 1 remote image…"
        );
        assert_eq!(
            remote_hint(On, 2, None, false).unwrap(),
            "\u{1F5BC} loading 2 remote images…"
        );
        let item = |p: Option<&str>, r: Option<&str>| FetchItem {
            url: "u".into(),
            path: p.map(String::from),
            refused: r.map(String::from),
            stream: None,
        };
        let all = FetchResp {
            items: vec![item(Some("/a"), None), item(Some("/b"), None)],
            page: None,
        };
        assert_eq!(remote_hint(Ask, 2, Some(&all), false), None);
        let some = FetchResp {
            items: vec![item(Some("/a"), None), item(None, Some("private address"))],
            page: None,
        };
        assert_eq!(
            remote_hint(On, 2, Some(&some), false).unwrap(),
            "\u{1F5BC} 1 of 2 remote images loaded · 1 refused: private address"
        );
        assert_eq!(
            fetch_summary(1, &["timed out", "HTTP 404"]),
            "fetched 1 image · 2 refused: timed out"
        );
        assert_eq!(fetch_summary(2, &[]), "fetched 2 images");
    }

    #[test]
    fn page_cards() {
        use clipborg_ipc::{FetchItem, FetchResp, RemoteMode::*};
        let resp = |path: Option<&str>, refused: Option<&str>| FetchResp {
            items: vec![FetchItem {
                url: "https://h/".into(),
                path: path.map(String::from),
                refused: refused.map(String::from),
                stream: None,
            }],
            page: None,
        };
        assert_eq!(page_hint(Off, None, false), None);
        assert_eq!(
            page_hint(Ask, None, false).unwrap(),
            "\u{1F310} page preview · Ctrl+I or :fetch to load"
        );
        assert_eq!(
            page_hint(On, None, false).unwrap(),
            "\u{1F310} loading page preview…"
        );
        assert_eq!(
            page_hint(Ask, None, true).unwrap(),
            "\u{1F310} loading page preview…"
        );
        assert_eq!(
            page_hint(Ask, Some(&resp(Some("/t.png"), None)), false),
            None
        );
        assert_eq!(
            page_hint(Ask, Some(&resp(None, Some("private address"))), false).unwrap(),
            "\u{1F310} no page preview: private address"
        );
        assert_eq!(
            page_summary(&resp(Some("/t.png"), None)),
            "fetched the page preview"
        );
        assert_eq!(
            page_summary(&resp(None, Some("timed out"))),
            "no page preview: timed out"
        );

        assert_eq!(
            site_line(Some("Lab"), "https://x.example.com/a?b"),
            "Lab · x.example.com"
        );
        assert_eq!(site_line(None, "http://127.0.0.1:8765/p"), "127.0.0.1:8765");
        assert_eq!(
            site_line(Some("GitHub"), "https://github.com/x"),
            "GitHub · github.com"
        );
        assert_eq!(
            site_line(Some("github.com"), "https://github.com/x"),
            "github.com"
        );
    }

    #[test]
    fn media_clips() {
        let e = |cat: &str, c: &str| Entry {
            category: cat.into(),
            content: Some(c.into()),
            ..Default::default()
        };
        assert_eq!(
            local_media(&e("file-path", " /home/u/Videos/a b.MP4 \n")).as_deref(),
            Some("/home/u/Videos/a b.MP4")
        );
        assert_eq!(
            local_media(&e("file-path", "file:///home/u/a%20b.mp3")).as_deref(),
            Some("/home/u/a b.mp3")
        );
        assert_eq!(local_media(&e("file-path", "/home/u/a.txt")), None);
        assert_eq!(local_media(&e("url", "https://h/a.mp4")), None);
        assert_eq!(local_media(&e("file-path", "relative/a.mp4")), None);
        // a file manager's copy (uri-list): the first file, comments skipped
        assert_eq!(
            local_media(&e(
                "files",
                "# copied\r\nfile:///home/u/My%20Clip.webm\r\nfile:///home/u/b.txt\r\n"
            ))
            .as_deref(),
            Some("/home/u/My Clip.webm")
        );
        assert_eq!(
            local_media(&e("files", "file:///home/u/b.txt\nfile:///home/u/a.mp4")),
            None
        );
        // byte 7 inside a multi-byte char must not panic
        assert_eq!(local_media(&e("text", "Checki─ macOS")), None);

        use clipborg_ipc::{FetchItem, FetchResp, RemoteMode::*};
        let r = |path: Option<&str>, stream: Option<&str>, refused: Option<&str>| FetchResp {
            items: vec![FetchItem {
                url: "u".into(),
                path: path.map(String::from),
                stream: stream.map(String::from),
                refused: refused.map(String::from),
            }],
            page: None,
        };
        assert_eq!(media_hint(Off, None, false), None);
        assert_eq!(
            media_hint(Ask, None, false).unwrap(),
            "\u{25B6} media · Space in the preview or :play to fetch and play"
        );
        assert_eq!(
            media_hint(Ask, None, true).unwrap(),
            "\u{25B6} fetching media…"
        );
        assert_eq!(
            media_hint(Ask, Some(&r(Some("/c/a.mp4"), None, None)), false),
            None
        );
        assert_eq!(
            media_hint(Ask, Some(&r(None, Some("https://s/x"), None)), false),
            None
        );
        assert_eq!(
            media_hint(Ask, Some(&r(None, None, Some("timed out"))), false).unwrap(),
            "\u{25B6} no media: timed out"
        );
    }

    #[test]
    fn filetype_wins() {
        assert_eq!(
            classify(&entry("code", Some("lua")), "x"),
            Kind::Code("lua".into())
        );
        assert_eq!(
            classify(&entry("code", Some("sh")), "x"),
            Kind::Code("bash".into())
        );
        assert_eq!(
            classify(&entry("text", Some("markdown")), "x"),
            Kind::Markdown
        );
        assert_eq!(
            classify(&entry("text", Some("gitcommit")), "fn x"),
            Kind::Plain
        );
    }

    #[test]
    fn sniffing() {
        let e = entry("code", None);
        assert_eq!(
            classify(&e, "#!/usr/bin/env python3\nprint(1)"),
            Kind::Code("python".into())
        );
        assert_eq!(
            classify(&e, "#!/bin/sh\necho hi"),
            Kind::Code("bash".into())
        );
        assert_eq!(classify(&e, r#"{"a": [1, 2]}"#), Kind::Code("json".into()));
        assert_eq!(
            classify(&e, "fn main() {\n    let x = 1;\n}"),
            Kind::Code("rust".into())
        );
        assert_eq!(
            classify(&e, "SELECT path FROM notes"),
            Kind::Code("sql".into())
        );
        assert_eq!(
            classify(&e, "local ok = pcall(require, 'x')"),
            Kind::Code("lua".into())
        );
        // code the sniffer can't name still gets a code block
        assert_eq!(classify(&e, "x <- 1"), Kind::Code(String::new()));
        assert_eq!(
            classify(&e, "sudo tee /sys/x <<< on"),
            Kind::Code("bash".into())
        );
        assert_eq!(
            classify(&e, "! cd ~/x && git status"),
            Kind::Code("bash".into())
        );
        assert_eq!(
            classify(&e, "[Service]\nExecStart=/bin/x"),
            Kind::Code("ini".into())
        );
        assert_eq!(
            classify(&e, "[llm]\ndefault = \"claude\""),
            Kind::Code("toml".into())
        );
        assert_eq!(
            classify(&e, "entryPoints:\n  web:\n    address: ':80'"),
            Kind::Code("yaml".into())
        );
        let yaml_list = "entryPoints:\n  http:\n    middlewares:\n      - a@file\n      - b@file\n      - c@file\n";
        assert_eq!(classify(&e, yaml_list), Kind::Code("yaml".into()));
        // prose stays prose
        assert_eq!(
            classify(&entry("text", None), "the quick brown fox"),
            Kind::Plain
        );
        assert_eq!(classify(&entry("text", None), "{not json"), Kind::Plain);
    }

    #[test]
    fn markdown_detection() {
        let md = "# Title\n\nSome text with a [link](https://x).\n\n- one\n- two\n";
        assert_eq!(classify(&entry("text", None), md), Kind::Markdown);
        assert_eq!(
            classify(&entry("text", None), "- just one bullet"),
            Kind::Plain
        );
        let fenced_rust =
            "# Notes\n\nSome **bold**.\n\n```rust\nfn main() {\n    let x = 1;\n}\n```\n";
        assert_eq!(classify(&entry("code", None), fenced_rust), Kind::Markdown);
        // a comment block over a config line is TOML, not three Markdown headings
        let toml = "# Pipe an entry\n# Prompt files live here.\n#\n# There are NO built-ins\ndefault_harness = \"claude\"";
        assert_eq!(
            classify(&entry("text", None), toml),
            Kind::Code("toml".into())
        );
        let sh = "# one\n# two\n# three\nexport FOO=1";
        assert_ne!(classify(&entry("text", None), sh), Kind::Markdown);
    }

    #[test]
    fn fences_survive_backticks_in_content() {
        let src = markdown_source(&Kind::Code("md".into()), "a ``` b\n", &|_| None);
        assert!(src.starts_with("````md\n"), "{src}");
        assert!(src.ends_with("\n````\n"));
        assert_eq!(
            markdown_source(&Kind::Plain, "x", &|_| None),
            "```\nx\n```\n"
        );
    }

    #[test]
    fn huge_clips_stay_plain() {
        let big = "fn x() {}\n".repeat(RICH_MAX_BYTES / 10 + 1);
        assert_eq!(classify(&entry("code", Some("rust")), &big), Kind::Plain);
    }

    #[test]
    fn card_from_saved_metadata() {
        let mut e = entry("url", None);
        assert_eq!(card_meta(&e, None), None);
        e.meta.insert("title".into(), "Saved".into());
        e.meta.insert("site".into(), "Site".into());
        let m = card_meta(&e, None).unwrap();
        assert_eq!(
            (m.title.as_deref(), m.site.as_deref(), m.description),
            (Some("Saved"), Some("Site"), None)
        );
        // a fetch's site and description are fresher; the clip's own title still wins
        let fetched = PageMeta {
            title: Some("Page".into()),
            site: Some("New site".into()),
            description: Some("About".into()),
        };
        let m = card_meta(&e, Some(&fetched)).unwrap();
        assert_eq!(m.title.as_deref(), Some("Saved"));
        assert_eq!(m.site.as_deref(), Some("New site"));
        assert_eq!(m.description.as_deref(), Some("About"));
        e.meta.clear();
        assert_eq!(
            card_meta(&e, Some(&fetched)).unwrap().title.as_deref(),
            Some("Page")
        );
    }

    #[test]
    fn a_hidden_value_stays_hidden_on_the_card() {
        let mut e = entry("url", None);
        e.meta.insert("title".into(), String::new());
        let fetched = PageMeta {
            title: Some("Page".into()),
            site: Some("Site".into()),
            ..Default::default()
        };
        let m = card_meta(&e, Some(&fetched)).unwrap();
        assert_eq!((m.title, m.site.as_deref()), (None, Some("Site")));
    }
}
