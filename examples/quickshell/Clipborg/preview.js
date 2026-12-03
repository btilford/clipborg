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

// What the Markdown preview is handed: nothing in it can load from the network, and links are
// drawn in the theme's colour.
//
// Loading: Qt's Markdown reader fetches over the network just to render — verified with a local
// listener for `![](http://…)` images (inline, reference, in list continuations) and for raw HTML
// carrying `background="…"` attributes or CSS `url(…)`. `<img>` tags themselves were not fetched.
// So, outside fenced code (which renders literally):
//  * every Markdown image becomes a link to its target, labelled 🖼 (a badge
//    `[![alt](img)](url)` becomes one link to `url`), and raw `<img …>` tags become 🖼;
//  * any raw HTML tag that has attributes (anything with `=`), `<style>` / `<link>`, and any tag
//    at the start of a line (which would open an HTML block) has its `<` escaped, so it shows
//    as text and loads nothing. Inline tags without attributes (`<b>`, `<br>`) still render.
// Both run over whole runs of non-fence text, not line by line, so a tag or image split across
// lines, or sitting inside an indented block or a code span, is caught too. The cost is fidelity
// in a rare case: such text inside inline code or an indented code block shows the rewrite.
// Fences are recognised by CommonMark's own rules, so text Qt treats as a fence and text this
// treats as one agree.
//
// Colour: Qt paints links in the application palette's link blue, which no item property
// reaches. `[text](url)` and `<https://…>` autolinks are rewritten to `<a href><span style>`
// HTML in the accent. That is cosmetic only, so it keeps skipping code spans and indented code,
// where the inserted HTML would show literally.
//
// `fetched` (optional): url -> local path, the images the daemon downloaded under `[remote]`
// (the `fetch` op). Those, and only those, stay images, of the cached file; see `disarm`.
function colorLinks(md, hex, fetched) {
    var out = [];
    // an unclosed fence runs to the end, as in CommonMark
    forEachOutsideFence(String(md).split("\n"), function (run) {
        disarm(run.join("\n"), fetched).split("\n").forEach(function (l) { out.push(l); });
    }, function (l) { out.push(l); });
    return recolor(out, hex);
}

// Walks `ls` (an array of lines) and splits it at CommonMark fences. `onText(run)` gets each
// maximal run of lines outside a fence (never an empty run), in order, before the fence that
// ends it; `onFence(line, isOpen)` (optional) gets every line of a fence — opener, body and
// closer — with `isOpen` true for the opener. An unclosed fence runs to the end. `stripCR`
// makes the fence tests ignore a trailing "\r"; the lines handed to the callbacks stay as is.
function forEachOutsideFence(ls, onText, onFence, stripCR) {
    var run = [];
    var fence = null; // the opening marker while inside a fenced block
    var flush = function () {
        if (!run.length)
            return;
        var r = run;
        run = [];
        onText(r);
    };
    for (var i = 0; i < ls.length; i++) {
        var l = ls[i];
        var t = stripCR ? l.replace(/\r$/, "") : l;
        if (fence) {
            if (onFence)
                onFence(l, false);
            if (isFenceClose(t, fence))
                fence = null;
            continue;
        }
        var open = fenceOpen(t);
        if (open) {
            flush();
            fence = open;
            if (onFence)
                onFence(l, true);
            continue;
        }
        run.push(l);
    }
    flush();
}

// A fence opener's marker (``` / ~~~ …), or null. CommonMark: up to 3 spaces of indent, three
// or more of one character, and for backticks no backtick in the info string.
function fenceOpen(l) {
    var m = l.match(/^ {0,3}(`{3,})([^`]*)$/) || l.match(/^ {0,3}(~{3,})(.*)$/);
    return m ? m[1] : null;
}
function isFenceClose(l, open) {
    var m = l.match(/^ {0,3}(`{3,}|~{3,})[ \t\r]*$/);
    return !!m && m[1][0] === open[0] && m[1].length >= open.length;
}

function disarm(s, fetched) {
    // Fetched images first, swapped for placeholders disarming can't touch and restored after
    // it. A clip's own copies of the placeholder characters are dropped, so none can be forged.
    s = s.replace(/[]/g, "");
    var kept = [];
    if (fetched) {
        var spans = imageSpans(s);
        var swapped = "", at = 0;
        for (var i = 0; i < spans.length; i++) {
            // own properties only: a URL like `__proto__` must not find the prototype
            if (!Object.prototype.hasOwnProperty.call(fetched, spans[i].url))
                continue;
            var path = fetched[spans[i].url];
            if (typeof path !== "string" || !path)
                continue;
            swapped += s.slice(at, spans[i].start) + "" + kept.length + "";
            kept.push("![" + spans[i].alt.replace(/[\[\]<>\\\r\n]/g, "") + "](" + fileUri(path) + ")");
            at = spans[i].end;
        }
        s = swapped + s.slice(at);
    }
    // a badge first: one link to its target, the image dropped
    s = s.replace(/\[!\[([^\[\]\n]*)\]\([^()\s]*\)\]\(/g, "[\u{1F5BC} $1](");
    s = s.replace(/(^|[^\\])!\[/g, "$1[\u{1F5BC} ");
    s = s.replace(/<img\b[^>]*>/gi, "\u{1F5BC}");
    // raw HTML that could reference anything: tags with attributes, and stylesheets
    s = s.replace(/<(?=(?:[A-Za-z][\w:-]*[^>]*=|\/?(?:style|link)\b))/gi, "&lt;");
    // and every tag that would open an HTML *block* (one at the start of a line): a block is
    // raw HTML to its end, so a ``` inside it would be a fence to this code but HTML to Qt
    s = s.replace(/(^|\n)( {0,3})<(?=[A-Za-z\/!?])/g, "$1$2&lt;");
    for (var k = 0; k < kept.length; k++)
        s = s.replace("" + k + "", function () { return kept[k]; });
    return s;
}

// ---- remote images ([remote] preview_images) ----------------------------------------------
// Which images a clip holds, as the daemon sees them: a port of `clipborg-ipc`'s
// `remote::image_spans` / `image_urls`, same two patterns, same fence rules. The daemon fetches
// exactly these URLs; `disarm` swaps exactly these spans for the files it returns.

var MAX_IMAGES = 16;
var INLINE_IMG = /!\[([^\[\]\n]*)\]\(\s*(?:<([^<>\n]*)>|((?:[^\s()<>]|\([^\s()<>]*\))+))(?:\s+"[^"\n]*")?\s*\)/g;
var TAG_IMG = /<img\b[^>]*?\ssrc\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))[^>]*>/gi;
var TAG_ALT = /\salt\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))/i;

function firstDefined(a, b, c) {
    return a !== undefined ? a : b !== undefined ? b : c !== undefined ? c : "";
}

// [{ start, end, alt, url }] in source order, for text with no fences in it. (Matches are
// walked with `replace` callbacks; the replaced string itself is thrown away.)
function imageSpans(s) {
    var found = [];
    s.replace(INLINE_IMG, function (all, alt, angled, bare, at) {
        if (!(at > 0 && s[at - 1] === "\\"))
            found.push({ start: at, end: at + all.length, alt: alt,
                         url: String(firstDefined(angled, bare)).trim() });
        return all;
    });
    s.replace(TAG_IMG, function (all, dq, sq, uq, at) {
        var a = all.match(TAG_ALT);
        found.push({ start: at, end: at + all.length, alt: a ? firstDefined(a[1], a[2], a[3]) : "",
                     url: String(firstDefined(dq, sq, uq)).trim() });
        return all;
    });
    found.sort(function (x, y) { return x.start - y.start; });
    return found;
}

// The distinct http(s) image URLs outside fenced code, first-seen order, at most MAX_IMAGES.
function imageUrls(md) {
    var urls = [];
    forEachOutsideFence(String(md || "").split("\n"), function (run) {
        imageSpans(run.join("\n")).forEach(function (sp) {
            if (/^https?:\/\//i.test(sp.url) && urls.indexOf(sp.url) < 0 && urls.length < MAX_IMAGES)
                urls.push(sp.url);
        });
    }, null, true);
    return urls;
}

// A file:// URI that is one Markdown link destination even with spaces or parens in the path.
function fileUri(path) {
    return "file://" + String(path).split("/").map(function (seg) {
        return encodeURIComponent(seg).replace(/[!'()*]/g, function (c) {
            return "%" + c.charCodeAt(0).toString(16).toUpperCase();
        });
    }).join("/");
}

function images(n) {
    return n === 1 ? "1 remote image" : n + " remote images";
}
function refusedSuffix(refused) {
    return refused.length ? " · " + refused.length + " refused: " + refused[0] : "";
}

// The line over the preview: what there is to load and how. "" = nothing to say. Same words
// as the GPUI popup's `preview::remote_hint`.
//   mode: "off" | "ask" | "on"; fetched: the `fetch` answer's items, or null.
function remoteHint(mode, total, fetched, fetching) {
    if (!total || mode !== "ask" && mode !== "on")
        return "";
    if (fetching || (mode === "on" && !fetched))
        return "\u{1F5BC} loading " + images(total) + "…";
    if (!fetched)
        return "\u{1F5BC} " + images(total) + " · Ctrl+I or :fetch to load";
    var loaded = fetched.filter(function (i) { return !!i.path; }).length;
    if (loaded >= total)
        return "";
    var refused = fetched.filter(function (i) { return !!i.refused; }).map(function (i) { return i.refused; });
    return "\u{1F5BC} " + loaded + " of " + images(total) + " loaded" + refusedSuffix(refused);
}

// The status line after a `fetch`.
function fetchSummary(loaded, refused) {
    return "fetched " + loaded + (loaded === 1 ? " image" : " images") + refusedSuffix(refused);
}

function recolor(lines, hex) {
    var out = [];
    // Indented code (4 spaces / a tab) can't interrupt a paragraph, so it starts after a blank
    // line; HTML inserted there would show literally.
    var prevBlank = true, indented = false;
    forEachOutsideFence(lines, function (run) {
        run.forEach(function (l) {
            var blank = !l.trim().length;
            indented = !blank && /^( {4}|\t)/.test(l) && (prevBlank || indented);
            prevBlank = blank;
            if (indented) {
                out.push(l);
                return;
            }
            // odd segments are code spans: leave them as they are
            out.push(l.split(/(`+[^`]*`+)/).map(function (seg, k) {
                return k % 2 ? seg : linkSegment(seg, hex);
            }).join(""));
        });
    }, function (l, isOpen) {
        out.push(l);
        // an opener is a non-blank, non-indented line to the state that follows
        if (isOpen) {
            prevBlank = false;
            indented = false;
        }
    });
    return out.join("\n");
}

function escapeAttr(s) {
    return s.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

function linkSegment(s, hex) {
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

// The cached files `colorLinks(md, …, fetched)` swaps in, in document order — so the n-th
// image (U+FFFC) in the rendered text is the n-th path here. The dialog lays an AnimatedImage
// over each GIF/WebP among them: Qt's rich text only ever draws an animation's first frame.
function swappedPaths(md, fetched) {
    var out = [];
    if (!fetched)
        return out;
    forEachOutsideFence(String(md || "").split("\n"), function (run) {
        var s = run.join("\n").replace(/[]/g, "");
        imageSpans(s).forEach(function (sp) {
            if (Object.prototype.hasOwnProperty.call(fetched, sp.url) && typeof fetched[sp.url] === "string" && fetched[sp.url])
                out.push(fetched[sp.url]);
        });
    });
    return out;
}

function isAnimatable(path) {
    return /\.(gif|webp)$/i.test(String(path || ""));
}

// ---- page cards ([remote] page_thumbnails) -------------------------------------------------
// Ports of `clipborg-ipc`'s `remote::page_url` / `mode_key` and the GPUI popup's
// `preview::page_hint` / `site_line` / `page_summary`: same rules, same words.

// The page a `url` clip holds (one http(s) URL, nothing else), or "".
function pageUrl(e) {
    if (!e || e.category !== "url")
        return "";
    var t = String(e.content || "").trim();
    return /^https?:\/\//i.test(t) && !/\s/.test(t) ? t : "";
}

// Which [remote] mode governs a clip's fetch.
function modeKey(e) {
    return pageUrl(e) ? "page_thumbnails" : "preview_images";
}

// The dim line that says remote content exists but [remote] keeps it off: the key to set
// first (an elided line keeps the part to act on), then the noun Ctrl+I's "… are off" uses.
// Same words as the GPUI popup's `preview::PAGE_OFF_HINT` / `IMAGES_OFF_HINT`.
var PAGE_OFF_HINT = "set [remote] page_thumbnails = \"ask\" for page previews";
var IMAGES_OFF_HINT = "set [remote] preview_images = \"ask\" for remote images";

// PAGE_OFF_HINT (a URL clip's page card) or IMAGES_OFF_HINT (`images` remote images) when
// `mode`, the one modeKey picks for the clip (the one Ctrl+I / :fetch checks), is off. "" in
// ask / on (their own line says how to load it) and for clips with nothing remote. Same rule
// as the GPUI popup's `preview::remote_off_hint`.
function remoteOffHint(mode, page, images) {
    if (mode === "ask" || mode === "on" || !(page || images > 0))
        return "";
    return page ? PAGE_OFF_HINT : IMAGES_OFF_HINT;
}

// The line over a URL clip while it has no thumbnail. "" = nothing to say.
//   fetched: the `fetch` answer's items, or null.
function pageHint(mode, fetched, fetching) {
    if (mode !== "ask" && mode !== "on")
        return "";
    if (fetching || (mode === "on" && !fetched))
        return "\u{1F310} loading page preview…";
    if (!fetched || !fetched.length)
        return fetched ? "\u{1F310} no page preview: nothing came back"
                       : "\u{1F310} page preview · Ctrl+I or :fetch to load";
    if (fetched[0].path)
        return "";
    return "\u{1F310} no page preview: " + (fetched[0].refused || "nothing came back");
}

// `Site name · host`, or the host alone.
function siteLine(site, url) {
    var rest = String(url).replace(/^[a-z][a-z0-9+.-]*:\/\//i, "");
    var host = rest.split(/[\/?#]/)[0] || "";
    var at = host.lastIndexOf("@");
    if (at >= 0)
        host = host.slice(at + 1);
    var s = String(site || "").trim();
    return s && s.toLowerCase() !== host.toLowerCase() ? s + " · " + host : host;
}

// The status line after a page card's fetch.
function pageSummary(items) {
    if (!items || !items.length)
        return "no page preview";
    return items[0].path ? "fetched the page preview"
                         : "no page preview: " + (items[0].refused || "nothing came back");
}

// ---- media ([remote] media, and local media files) ------------------------------------------
// Ports of the GPUI popup's `preview::local_media` / `media_hint`.

// Copy of the Rust list; `clipborg_ipc` is the source of truth.
var MEDIA_EXTS = ["mp4", "m4v", "webm", "mkv", "mov", "m4a", "mp3", "ogg", "oga", "opus", "flac", "wav", "aac"];

function isMediaPath(p) {
    var m = String(p || "").match(/\.([A-Za-z0-9]+)$/);
    return !!m && MEDIA_EXTS.indexOf(m[1].toLowerCase()) >= 0;
}

// A copied path to a local media file (an absolute path or a file:// URI), or "". Judged by
// extension alone: QML does not read the file, so the player (not clipborg) validates what
// it is actually handed.
function localMedia(e) {
    if (!e)
        return "";
    var t;
    if (e.category === "file-path" || e.category === "text") {
        t = String(e.content || "").trim();
    } else if (e.category === "files") {
        // a file manager's copy: a uri-list; its first file, as "Open first file" uses
        t = String(e.content || "").split("\n").map(function (l) {
            return l.trim();
        }).filter(function (l) {
            return l !== "" && l[0] !== "#";
        })[0] || "";
    } else {
        return "";
    }
    if (/^file:\/\//i.test(t))
        t = decodeURIComponent(t.replace(/^file:\/\/(localhost)?/i, ""));
    return t[0] === "/" && t.indexOf("\n") < 0 && isMediaPath(t) ? t : "";
}

// The line about a URL clip's remote media. "" = nothing to say.
//   fetched: the media `fetch` answer's items, or null.
function mediaHint(mode, fetched, fetching) {
    if (mode !== "ask")
        return "";
    if (fetching)
        return "▶ fetching media…";
    if (!fetched)
        return "▶ media · Space in the preview or :play to fetch and play";
    if (fetched.length && (fetched[0].path || fetched[0].stream))
        return "";
    return "▶ no media: " + (fetched.length && fetched[0].refused || "nothing came back");
}

// Media that is there to play (a local file, or already fetched) but not opened yet: opening
// waits for Space.
var LOCAL_MEDIA_HINT = "\u25B6 media · Space in the preview or :play to play";

// ---- entry metadata ------------------------------------------------------------------------
// Ports of `clipborg_ipc::Entry::title` and the GPUI popup's `model::split_search` /
// `preview::tag_line`, so a clip is named and searched the same way in both front-ends.

// The clip's own title (or a fetched page title), trimmed; "" when it has none.
function entryTitle(e) {
    var t = e && e.meta && typeof e.meta.title === "string" ? e.meta.title.trim() : "";
    return t;
}

// One metadata value, or "".
function metaValue(e, key) {
    var v = e && e.meta && Object.prototype.hasOwnProperty.call(e.meta, key) ? e.meta[key] : "";
    return typeof v === "string" ? v : "";
}

// `#work  #to-read`
function tagLine(tags) {
    return (tags || []).map(function (t) { return "#" + t; }).join("  ");
}

// A URL clip's card text: the clip's title (its own over the page's), and the page's site and
// description from this fetch or, before one, from what the entry has saved ([remote]
// metadata). null when there is nothing to say. Port of the GPUI popup's `preview::card_meta`.
function cardMeta(e, fetchedPage) {
    var f = fetchedPage || {};
    function pick(key) {
        // a value the user hid (:title set to "") stays hidden, whatever the page says now
        if (e && e.meta && Object.prototype.hasOwnProperty.call(e.meta, key) && e.meta[key] === "")
            return "";
        var v = typeof f[key] === "string" ? f[key].trim() : "";
        return v.length ? f[key] : metaValue(e, key);
    }
    var m = {
        title: entryTitle(e) || pick("title"),
        site: pick("site"),
        description: pick("description")
    };
    return m.title || m.site || m.description ? m : null;
}
