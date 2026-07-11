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
            return "file-path";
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
