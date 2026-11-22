use regex::Regex;
use std::sync::LazyLock;

static URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*://\S+$").unwrap());
static COLOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(#([0-9a-fA-F]{3}|[0-9a-fA-F]{4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})|rgba?\([^)]+\)|hsla?\([^)]+\))$")
        .unwrap()
});
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\w.+-]+@[\w-]+(\.[\w-]+)+$").unwrap());
static FILE_PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(file://|~?/)[^\n]*$").unwrap());

/// Categorize text content. `filetype` is nvim-provided metadata; when present
/// and not plain prose, the content is code by definition.
pub fn categorize_text(content: &str, filetype: Option<&str>) -> &'static str {
    if let Some(ft) = filetype
        && !ft.is_empty()
        && !matches!(ft, "text" | "markdown" | "gitcommit" | "mail")
    {
        return "code";
    }
    let trimmed = content.trim();
    if trimmed.lines().count() == 1 {
        if FILE_PATH.is_match(trimmed) {
            // A path to an image is still a path, but every consumer wants to treat it as
            // an image (preview it, offer image actions), so it gets its own category
            // rather than forcing each one to re-sniff the extension.
            return if is_image_path(trimmed) {
                "image-path"
            } else {
                "file-path"
            };
        }
        if URL.is_match(trimmed) {
            return "url";
        }
        if COLOR.is_match(trimmed) {
            return "color";
        }
        if EMAIL.is_match(trimmed) {
            return "email";
        }
    }
    if looks_like_code(trimmed) {
        return "code";
    }
    "text"
}

/// Multi-line + symbol-density heuristic.
fn looks_like_code(s: &str) -> bool {
    let lines: Vec<&str> = s.lines().collect();
    if lines.len() < 2 {
        return false;
    }
    let indented = lines
        .iter()
        .filter(|l| l.starts_with("    ") || l.starts_with('\t'))
        .count();
    let symbols = s
        .chars()
        .filter(|c| matches!(c, '{' | '}' | ';' | '(' | ')' | '=' | '<' | '>' | '[' | ']'))
        .count();
    let density = symbols as f64 / s.len().max(1) as f64;
    indented * 2 >= lines.len() || density > 0.04
}

/// Extensions the image preview path can actually decode — kept in step with the `image`
/// crate features enabled in Cargo.toml.
const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp"];

/// Case-insensitive test against `IMAGE_EXTS`. Takes a bare extension, no dot.
pub fn is_image_ext(ext: &str) -> bool {
    IMAGE_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

/// Whether a path-like string names an image file. Query strings and fragments aren't
/// stripped — this is only ever called on things that already matched `FILE_PATH`.
fn is_image_path(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, ext)| is_image_ext(ext))
}

/// Hostname of a URL, for grouping url entries by site. Lowercased, with any userinfo,
/// port, and leading `www.` stripped so `https://www.Example.com:443/x` and
/// `http://example.com/y` land in the same group.
///
/// Deliberately hand-rolled rather than pulling in a URL crate: this only has to handle
/// strings that already matched the `URL` regex, and a wrong answer degrades to a
/// less-useful group header, not a bug.
pub fn host_of(url: &str) -> Option<String> {
    let after_scheme = url.trim().split_once("://")?.1;
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .filter(|s| !s.is_empty())?;
    let host = authority.rsplit('@').next()?; // drop user:pass@
    let host = if host.starts_with('[') {
        // An IPv6 literal is bracketed and full of colons; it ends at the bracket, and
        // anything after that is the port.
        match host.find(']') {
            Some(i) => &host[..=i],
            None => host,
        }
    } else {
        match host.rsplit_once(':') {
            Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h,
            _ => host,
        }
    };
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    (!host.is_empty()).then(|| host.to_string())
}

/// First-line preview, truncated, for list display.
pub fn preview_of(content: &str, max: usize) -> String {
    let first = content.trim_start().lines().next().unwrap_or("");
    let mut p: String = first.chars().take(max).collect();
    if first.chars().count() > max || content.trim_start().lines().nth(1).is_some() {
        p.push('…');
    }
    p
}

pub fn ext_for_mime(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        _ => "bin",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(categorize_text("https://example.com/a?b=c", None), "url");
        assert_eq!(categorize_text("not a url https://x.com", None), "text");
    }

    #[test]
    fn colors() {
        for c in [
            "#fff",
            "#a1b2c3",
            "#a1b2c3ff",
            "rgb(1,2,3)",
            "hsl(200, 50%, 50%)",
        ] {
            assert_eq!(categorize_text(c, None), "color", "{c}");
        }
    }

    #[test]
    fn emails_and_paths() {
        assert_eq!(categorize_text("user@example.com", None), "email");
        assert_eq!(categorize_text("/etc/hostname", None), "file-path");
        assert_eq!(categorize_text("~/dotfiles/CLAUDE.md", None), "file-path");
        assert_eq!(categorize_text("file:///tmp/x", None), "file-path");
    }

    #[test]
    fn image_paths_split_out_from_plain_paths() {
        assert_eq!(categorize_text("~/shots/grab.PNG", None), "image-path");
        assert_eq!(categorize_text("file:///tmp/a.jpeg", None), "image-path");
        assert_eq!(categorize_text("/etc/hostname", None), "file-path");
        // The extension has to belong to the basename, not a parent directory.
        assert_eq!(categorize_text("/srv/photos.png/index", None), "file-path");
    }

    #[test]
    fn hosts() {
        assert_eq!(
            host_of("https://www.Example.com/a?b=c").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            host_of("http://u:p@example.com:8080/x").as_deref(),
            Some("example.com")
        );
        assert_eq!(host_of("https://[::1]:9000/x").as_deref(), Some("[::1]"));
        assert_eq!(host_of("not a url"), None);
    }

    #[test]
    fn code_heuristic() {
        let code = "fn main() {\n    println!(\"hi\");\n}";
        assert_eq!(categorize_text(code, None), "code");
        assert_eq!(categorize_text("hello world", None), "text");
        assert_eq!(
            categorize_text("plain prose\nsecond line of prose here", None),
            "text"
        );
    }

    #[test]
    fn filetype_wins() {
        assert_eq!(categorize_text("x", Some("lua")), "code");
        assert_eq!(categorize_text("hello", Some("markdown")), "text");
    }

    #[test]
    fn previews() {
        assert_eq!(preview_of("one\ntwo", 80), "one…");
        assert_eq!(preview_of("short", 80), "short");
        assert_eq!(
            preview_of(&"x".repeat(100), 10),
            format!("{}…", "x".repeat(10))
        );
    }
}
