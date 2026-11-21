.pragma library

// How the preview pane shows a text clip: Markdown, highlighted code, or plain text.
// A port of the GPUI popup's `crates/clipborg-gui/src/preview.rs` `classify` — same order of
// signals, same thresholds — so a clip previews the same way in both front-ends.
//
// classify(entry, content) -> { kind: "markdown" | "code" | "plain", lang: "" | "rust" | … }

var RICH_MAX = 128 * 1024; // bytes of UTF-8, as `RICH_MAX_BYTES` there
var PROSE_FILETYPES = ["text", "markdown", "gitcommit", "mail"];

// UTF-8 length of `s` past `max` (stops counting there): a JS length is UTF-16 code units,
// so non-ASCII text would otherwise pass a cap the Rust side measures in bytes.
function utf8Over(s, max) {
    if (s.length > max)
        return true;
    if (s.length * 3 <= max)
        return false;
    var n = 0;
    for (var i = 0; i < s.length; i++) {
        var c = s.charCodeAt(i);
        if (c < 0x80) n += 1;
        else if (c < 0x800) n += 2;
        else if (c >= 0xd800 && c < 0xdc00 && i + 1 < s.length) { n += 4; i++; }
        else n += 3;
        if (n > max)
            return true;
    }
    return false;
}

function classify(e, content) {
    var s = String(content || "");
    if (utf8Over(s, RICH_MAX))
        return { kind: "plain", lang: "" };
    var ft = e && e.filetype ? String(e.filetype) : "";
    if (ft.length) {
        if (ft === "markdown" || ft === "md" || ft === "vimwiki")
            return { kind: "markdown", lang: "" };
        if (PROSE_FILETYPES.indexOf(ft) >= 0)
            return { kind: "plain", lang: "" };
        return { kind: "code", lang: fenceLang(ft) };
    }
    // Unambiguous signals first, then Markdown, then keyword guesses: a Markdown note with a
    // fenced `fn main` stays Markdown, while a shebang script with `# ` comments is code.
    var strong = sniffStrong(s);
    if (strong)
        return { kind: "code", lang: strong };
    if (looksLikeMarkdown(s))
        return { kind: "markdown", lang: "" };
    var guess = sniffCode(s);
    if (guess)
        return { kind: "code", lang: guess };
    if (e && e.category === "code")
        return { kind: "code", lang: "" };
    return { kind: "plain", lang: "" };
}

function fenceLang(ft) {
    switch (ft) {
    case "sh": case "zsh": case "bash": return "bash";
    case "javascriptreact": return "jsx";
    case "typescriptreact": return "tsx";
    case "dockerfile": return "Dockerfile";
    case "make": return "makefile";
    case "cs": return "c#";
    case "jsonc": return "json";
    case "yaml.ansible": return "yaml";
    default: return ft;
    }
}

// Rust's `str::lines`: no empty last line after a trailing "\n", and "\r\n" endings dropped.
// A bare `split("\n")` makes `"key: value\n"` two lines (so YAML) and leaves a `\r` on each.
function lines(s) {
    var ls = s.split("\n");
    if (ls.length && ls[ls.length - 1] === "")
        ls.pop();
    return ls.map(function (l) { return l.replace(/\r$/, ""); });
}
function hasLine(ls, needle) {
    return ls.some(function (l) { return l.replace(/^\s+/, "").indexOf(needle) === 0; });
}

// A shebang, a whole valid JSON document, an XML/HTML prolog, a unified diff.
function sniffStrong(s) {
    var t = s.replace(/^\s+/, "");
    var first = lines(t)[0] || "";
    if (first.indexOf("#!") === 0) {
        var words = first.slice(2).trim().split(/\s+/);
        var interp = (words[words.length - 1] || "").split("/").pop();
        if (interp.indexOf("python") === 0) return "python";
        if (interp === "node" || interp === "deno" || interp === "bun") return "javascript";
        if (interp === "ruby" || interp === "perl" || interp === "lua") return interp;
        return "bash";
    }
    if (t[0] === "{" || t[0] === "[") {
        try {
            JSON.parse(t);
            return "json";
        } catch (err) {}
    }
    if (t.indexOf("<?xml") === 0) return "xml";
    if (t.indexOf("<!DOCTYPE html") === 0 || t.indexOf("<html") === 0) return "html";
    if (t.indexOf("diff --git") === 0 || (t.indexOf("--- ") === 0 && t.indexOf("\n+++ ") >= 0)) return "diff";
    return null;
}

function sniffCode(s) {
    var t = s.replace(/^\s+/, "");
    var tl = lines(t); // split once: every check below walks the same lines
    var has = function (n) { return hasLine(tl, n); };
    var contains = function (n) { return t.indexOf(n) >= 0; };
    if ((has("fn ") && (contains("let ") || contains("->") || contains("::"))) || has("impl ") || has("use std"))
        return "rust";
    if ((has("def ") && contains(":")) || (has("from ") && contains(" import ")))
        return "python";
    if ((has("local ") && (contains(" = ") || contains("function"))) || (contains("vim.") && has("local ")))
        return "lua";
    if (has("package ") && contains("func "))
        return "go";
    var upper = t.toUpperCase();
    if (["SELECT ", "INSERT INTO", "UPDATE ", "DELETE FROM", "CREATE TABLE", "WITH "].some(function (k) { return upper.indexOf(k) === 0; }))
        return "sql";
    if ((has("const ") && (contains("=>") || contains("require("))) || (has("import ") && contains(" from '")))
        return "javascript";
    // Config files: past a leading comment block, `[section]` headers or `key = value` lines;
    // TOML when values look typed, INI otherwise.
    var body = tl.map(function (l) { return l.trim(); })
        .filter(function (l) { return l.length && l[0] !== "#" && l[0] !== ";"; });
    var isSection = function (l) { return l[0] === "[" && l[l.length - 1] === "]"; };
    var isAssign = function (l) {
        var i = l.indexOf("=");
        if (i < 0) return false;
        var k = l.slice(0, i).trim();
        return k.length > 0 && /^[\w\-.]+$/.test(k);
    };
    if (body.length && (isSection(body[0]) || body.every(function (l) { return isSection(l) || isAssign(l); })) && body.some(isAssign)) {
        var tomlish = body.some(function (l) {
            return l.indexOf("= \"") >= 0 || l.indexOf("= [") >= 0 || /= true$/.test(l) || /= false$/.test(l);
        });
        return tomlish ? "toml" : "ini";
    }
    var nonEmpty = tl.filter(function (l) { return l.trim().length; }).slice(0, 5);
    if (nonEmpty.every(isYamlLine) && contains(":") && tl.length > 1)
        return "yaml";
    if (looksLikeShell(tl))
        return "bash";
    return null;
}

function isYamlLine(l) {
    l = l.replace(/^\s+/, "");
    if (l.indexOf("- ") === 0 || l[0] === "#")
        return true;
    var i = l.indexOf(":");
    if (i < 0) return false;
    var k = l.slice(0, i);
    return k.length > 0 && /^[\w\-.]+$/.test(k);
}

var SHELL_COMMANDS = ["sudo", "cd", "ls", "cp", "mv", "rm", "mkdir", "chmod", "chown", "echo",
    "cat", "grep", "rg", "find", "sed", "awk", "curl", "wget", "ssh", "scp", "rsync", "git",
    "git-spice", "docker", "podman", "kubectl", "helm", "systemctl", "journalctl", "cargo",
    "npm", "pnpm", "yarn", "pip", "uv", "python", "python3", "mise", "make", "tar", "export",
    "source", "paru", "pacman", "yay", "apt", "brew", "gpg", "tmux", "nvim", "env", "insmod",
    "modprobe", "for", "if", "while", "set", "printf", "tee", "xargs", "jq", "hyprctl", "stow"];

function looksLikeShell(tl) {
    var firstLine = (tl[0] || "").replace(/^! /, "").trim();
    var word = firstLine.split(/\s+/)[0] || "";
    return SHELL_COMMANDS.indexOf(word) >= 0
        || word.indexOf("./") === 0 || word.indexOf("~/") === 0
        || (word[0] === "/" && word.length > 1)
        || firstLine.indexOf(" | sudo ") >= 0 || firstLine.indexOf(" && ") >= 0;
}

function looksLikeMarkdown(s) {
    var ls = lines(s).map(function (l) { return l.replace(/^\s+/, ""); });
    var hashy = function (i) { return i >= 0 && i < ls.length && ls[i][0] === "#"; };
    var signals = 0;
    // Bullets and quotes alone are also YAML lists and email quoting; Markdown needs at least
    // one marker nothing else uses.
    var strong = false;
    for (var i = 0; i < ls.length; i++) {
        var l = ls[i];
        // A heading stands alone; a run of `#` lines is a shell/TOML/Python comment block.
        var heading = (l.indexOf("# ") === 0 || l.indexOf("## ") === 0 || l.indexOf("### ") === 0)
            && !hashy(i - 1) && !hashy(i + 1);
        if (heading || l.indexOf("```") === 0 || l.indexOf("- [ ]") === 0 || l.indexOf("- [x]") === 0) {
            signals += 2;
            strong = true;
        } else if (l.indexOf("- ") === 0 || l.indexOf("* ") === 0 || l.indexOf("> ") === 0
                   || (l[0] === "|" && l[l.length - 1] === "|")) {
            signals += 1;
        }
        if (l.indexOf("](") >= 0 && l.indexOf("[") >= 0) {
            signals += 1;
            strong = true;
        }
    }
    return strong && signals >= 3;
}

// A file name KSyntaxHighlighting can resolve a definition from (`definitionForFileName`):
// its extension table is wider than any name list kept here.
var LANG_FILES = {
    rust: "x.rs", python: "x.py", javascript: "x.js", jsx: "x.jsx", typescript: "x.ts",
    tsx: "x.tsx", bash: "x.sh", sh: "x.sh", zsh: "x.zsh", fish: "x.fish", json: "x.json",
    yaml: "x.yaml", toml: "x.toml", ini: "x.ini", lua: "x.lua", go: "x.go", sql: "x.sql",
    html: "x.html", xml: "x.xml", diff: "x.diff", markdown: "x.md", c: "x.c", cpp: "x.cpp",
    java: "x.java", kotlin: "x.kt", ruby: "x.rb", perl: "x.pl", css: "x.css", qml: "x.qml",
    nix: "x.nix", vim: "x.vim", Dockerfile: "Dockerfile", makefile: "Makefile", "c#": "x.cs"
};
function highlightFile(lang) {
    if (!lang)
        return "";
    return LANG_FILES[lang] || ("x." + lang);
}

// Markdown links in the theme's colour. Qt's Markdown reader paints links in the application
// palette's link colour (a saturated blue, unreadable on a dark frame), and neither
// `palette.link` on the item nor `Text.linkColor` reaches it. Inline HTML does: each
// `[text](url)` and `<https://…>` autolink becomes `<a href><span style="color:…">`, which the
// reader passes through. Code fences and code spans are left alone, so a link-shaped string
// inside code stays literal. Reference-style links (`[text][ref]`) keep Qt's colour.
function colorLinks(md, hex) {
    var out = [];
    var fence = null; // the fence marker while inside a fenced block
    // Indented code (4 spaces / a tab) can't interrupt a paragraph, so it starts after a
    // blank line; raw HTML there would show literally. A list continuation indented the same
    // way is left alone too, which costs only its links' colour.
    var prevBlank = true, indented = false;
    var ls = String(md).split("\n");
    for (var i = 0; i < ls.length; i++) {
        var l = ls[i];
        var m = l.match(/^ {0,3}(`{3,}|~{3,})/);
        if (fence) {
            if (m && m[1][0] === fence[0] && m[1].length >= fence.length)
                fence = null;
            out.push(l);
            continue;
        }
        var blank = !l.trim().length;
        indented = !blank && /^( {4}|\t)/.test(l) && (prevBlank || indented);
        prevBlank = blank;
        if (m) {
            fence = m[1];
            out.push(l);
            continue;
        }
        if (indented) {
            out.push(l);
            continue;
        }
        // odd segments are code spans: leave them as they are
        out.push(l.split(/(`+[^`]*`+)/).map(function (seg, k) {
            return k % 2 ? seg : linkSegment(seg, hex);
        }).join(""));
    }
    return out.join("\n");
}

function escapeAttr(s) {
    return s.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

function linkSegment(s, hex) {
    // Images first, and always: Qt's Markdown reader fetches `![](http://…)` over the network
    // just to render it (verified), so previewing a copied tracking pixel would tell its host
    // what you copied. Every image — inline, reference or shortcut form — becomes a link to
    // the same target (`[🖼 alt](url)`), which shows where it points and loads nothing. Raw
    // `<img>` tags lose their tag the same way.
    // a badge `[![alt](img)](url)` first: one link to `url`, the image dropped
    s = s.replace(/\[!\[([^\[\]\n]*)\]\([^()\s]*\)\]\(/g, "[\u{1F5BC} $1](");
    s = s.replace(/(^|[^\\])!\[/g, "$1[\u{1F5BC} ");
    s = s.replace(/<img\b[^>]*>/gi, "\u{1F5BC}");
    var a = function (url, text) {
        return "<a href=\"" + escapeAttr(url) + "\"><span style=\"color:" + hex + "\">" + text + "</span></a>";
    };
    // [text](url) / [text](<url>) / [text](url "title"), one level of parens in the url
    // (`…/Foo_(bar)`). Not images (`![alt](src)`), not `\[`, and not a link whose text holds a
    // bracket: `[![badge](img)](url)` stays whole for Qt rather than being split mid-image.
    s = s.replace(/\[([^\[\]\n]+)\]\(\s*<?((?:[^\s()<>]|\([^\s()<>]*\))+)>?(?:\s+"[^"]*")?\s*\)/g, function (all, text, url, at, str) {
        var before = at > 0 ? str[at - 1] : "";
        return before === "!" || before === "\\" ? all : a(url, text);
    });
    // <https://…> autolinks
    s = s.replace(/<((?:https?|ftp|mailto):[^\s<>]+)>/g, function (all, url) {
        return a(url, escapeAttr(url));
    });
    return s;
}
