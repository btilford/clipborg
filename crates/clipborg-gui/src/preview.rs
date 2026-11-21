//! What the preview pane renders a clip as: Markdown, highlighted code, or plain text.
//!
//! Everything is rendered through gpui-component's Markdown `TextView`; code is wrapped in a
//! fenced block whose info string names the language, and the syntect backend highlights it.
//! One renderer means one look for code whether it arrived bare or inside a Markdown note.
//!
//! The language comes from the entry's `filetype` when nvim supplied one (the TUI's rule), and
//! otherwise from a deliberately small content sniffer. A wrong guess costs wrong colours, so
//! the sniffer only answers when a signal is strong, and plain text is the fallback.

use clipborg_ipc::Entry;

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

/// The Markdown source to hand the `TextView`.
pub fn markdown_source(kind: &Kind, content: &str) -> String {
    match kind {
        Kind::Markdown => disarm_images(content),
        Kind::Code(lang) => fenced(lang, content),
        Kind::Plain => fenced("", content),
    }
}

/// Markdown with every image turned into a plain link, so rendering a clip never loads anything.
///
/// GPUI's `img()` loads a URI through the app's HTTP client, and the QuickShell dialog's Markdown
/// reader was verified to fetch `![](http://…)` just to render it: previewing a copied tracking
/// pixel would tell its host what you copied. Remote loading is meant to be an explicit opt-in
/// (`[remote]`, a later change), never a side effect of moving the selection.
///
/// Every image — inline, reference or shortcut form — becomes a link to the same target labelled
/// `🖼 alt`; a badge `[![alt](img)](url)` becomes one link to `url`; raw `<img>` tags are dropped.
/// Code fences, code spans and indented code are left literal. The QML dialog does the same
/// (`colorLinks` in `examples/quickshell/Clipborg/preview.js`), so both front-ends agree.
pub fn disarm_images(md: &str) -> String {
    use regex::Regex;
    use std::sync::LazyLock;
    static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^ {0,3}(`{3,}|~{3,})").unwrap());
    static SPAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`+[^`]*`+").unwrap());
    static BADGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[!\[([^\[\]\n]*)\]\([^()\s]*\)\]\(").unwrap());
    static IMAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(^|[^\\])!\[").unwrap());
    static IMG_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<img\b[^>]*>").unwrap());

    let segment = |s: &str| -> String {
        let s = BADGE.replace_all(s, "[\u{1F5BC} ${1}](");
        let s = IMAGE.replace_all(&s, "${1}[\u{1F5BC} ");
        IMG_TAG.replace_all(&s, "\u{1F5BC}").into_owned()
    };

    let mut out = String::with_capacity(md.len());
    let mut fence: Option<String> = None;
    let (mut prev_blank, mut indented) = (true, false);
    for line in md.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let opener = FENCE.captures(body).map(|c| c[1].to_string());
        if let Some(f) = &fence {
            if opener
                .as_ref()
                .is_some_and(|o| o.starts_with(&f[..1]) && o.len() >= f.len())
            {
                fence = None;
            }
            out.push_str(line);
            continue;
        }
        let blank = body.trim().is_empty();
        // indented code can't interrupt a paragraph: it starts after a blank line
        indented = !blank
            && (body.starts_with("    ") || body.starts_with('\t'))
            && (prev_blank || indented);
        prev_blank = blank;
        if opener.is_some() {
            fence = opener;
            out.push_str(line);
            continue;
        }
        if indented {
            out.push_str(line);
            continue;
        }
        // keep code spans literal, rewrite what's between them
        let mut last = 0;
        for m in SPAN.find_iter(line) {
            out.push_str(&segment(&line[last..m.start()]));
            out.push_str(m.as_str());
            last = m.end();
        }
        out.push_str(&segment(&line[last..]));
    }
    out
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
        // left alone: escaped, code span, fence, indented code, plain links
        assert_eq!(d("\\![x](y)"), "\\![x](y)");
        assert_eq!(d("`![x](y)` and ![z](w)"), "`![x](y)` and [\u{1F5BC} z](w)");
        assert_eq!(
            d("```\n![x](y)\n```\n![z](w)"),
            "```\n![x](y)\n```\n[\u{1F5BC} z](w)"
        );
        assert_eq!(d("para\n\n    ![x](y)\n"), "para\n\n    ![x](y)\n");
        assert_eq!(d("[a](b)\r\n"), "[a](b)\r\n");
        // and the Markdown path uses it
        assert_eq!(
            markdown_source(&Kind::Markdown, "# T\n![p](http://h/p)\n"),
            "# T\n[\u{1F5BC} p](http://h/p)\n"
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
        let src = markdown_source(&Kind::Code("md".into()), "a ``` b\n");
        assert!(src.starts_with("````md\n"), "{src}");
        assert!(src.ends_with("\n````\n"));
        assert_eq!(markdown_source(&Kind::Plain, "x"), "```\nx\n```\n");
    }

    #[test]
    fn huge_clips_stay_plain() {
        let big = "fn x() {}\n".repeat(RICH_MAX_BYTES / 10 + 1);
        assert_eq!(classify(&entry("code", Some("rust")), &big), Kind::Plain);
    }
}
