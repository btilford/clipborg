.pragma library

// The `:` command line — vim's, for the QuickShell dialog. Pure functions only: the dialog
// decides what each parsed command does, this file only says what was typed.
//
// It mirrors the GPUI popup's `crates/clipborg-gui/src/command.rs` — same command names,
// same `:set` forms, same vim error wording (E492, E518, …) — except that `:set` here
// manages the dialog's own settings (dialog.json), not a theme: the host shell themes the
// dialog, so there are no colours, fonts or opacity to set.

// ---- the dialog's settings ----------------------------------------------------------------

// Header icon variants, in the order the settings panel offers them. "theme" is clipborg's
// icon from the icon theme (assets/icons/install.sh), the default; "none" is the wordmark
// alone. The rest are the files under assets/icons/ that the GPUI popup embeds.
var ICONS = [
    "theme", "flat", "shaded", "duotone", "ink", "orange", "line-ink",
    "claude-line-thin", "claude-line-medium", "claude-line-bold",
    "claude-line-s1-medium", "claude-line-s1-bold",
    "claude-line-s2-medium", "claude-line-s2-bold",
    "claude-line-s3-medium", "claude-line-s3-bold",
    "none"
];

// Path of a variant relative to assets/icons/, and whether it is line art drawn in
// `currentColor` (which the dialog recolours to the accent). null for "theme"/"none".
function iconFile(name) {
    switch (name) {
    case "flat":
    case "shaded":
    case "duotone":
        return { path: "header/" + name + "-64.png", line: false };
    case "ink":
    case "orange":
        return { path: name + ".svg", line: false };
    default:
        if (name === "line-ink" || String(name).indexOf("claude-line-") === 0)
            return { path: "line/" + name + ".svg", line: true };
        return null;
    }
}

// Tab names `:tab` and the `tab` setting take — the content-type tab labels minus their
// emoji. Kept in step with `allTabs` in ClipboardDialog.qml.
var TABS = ["all", "text", "code", "urls", "images", "files", "colors", "emails", "registers"];

// One entry per setting. `type` decides which `:set` forms apply and how the panel steps it.
var OPTIONS = [
    { name: "icon", type: "choice", choices: ICONS, def: "theme",
      help: "header icon" },
    { name: "tab", type: "choice", choices: TABS, def: "all",
      help: "tab the dialog opens on" },
    { name: "tree", type: "bool", def: false,
      help: "open in tree mode" },
    { name: "preview", type: "bool", def: true,
      help: "show the preview pane" },
    { name: "close_on_select", type: "bool", def: true,
      help: "Enter / click closes after copying" },
    { name: "limit", type: "int", min: 10, max: 1000, step: 50, def: 100,
      help: "rows fetched per query" },
    // External programs for :edit / :gedit / :term. Empty = the fallback in `help`.
    { name: "editor", type: "string", def: "",
      help: ":edit's terminal editor (unset: $EDITOR)" },
    { name: "gui_editor", type: "string", def: "",
      help: ":gedit's graphical editor (code, zed, idea, …)" },
    { name: "terminal", type: "string", def: "",
      help: ":term / :edit terminal (unset: the daemon's, $TERMINAL, ghostty)" }
];

var ALIASES = {
    deftab: "tab",
    closeonselect: "close_on_select",
    cos: "close_on_select",
    pv: "preview",
    guieditor: "gui_editor",
    term: "terminal"
};

function option(name) {
    var n = String(name || "").toLowerCase();
    if (ALIASES[n])
        n = ALIASES[n];
    for (var i = 0; i < OPTIONS.length; i++)
        if (OPTIONS[i].name === n)
            return OPTIONS[i];
    return null;
}

// Coerce typed text to an option's value: { value } or { error }.
function coerce(opt, text) {
    var t = String(text).trim();
    if (opt.type === "bool") {
        var l = t.toLowerCase();
        if (["on", "true", "yes", "1"].indexOf(l) >= 0)
            return { value: true };
        if (["off", "false", "no", "0"].indexOf(l) >= 0)
            return { value: false };
        return { error: "E474: Invalid argument: " + opt.name + "=" + t + " (on/off)" };
    }
    if (opt.type === "int") {
        if (!/^-?[0-9]+$/.test(t))
            return { error: "E521: Number required after =: " + opt.name + "=" + t };
        var n = parseInt(t, 10);
        if (n < opt.min || n > opt.max)
            return { error: "E474: Invalid argument: " + opt.name + "=" + t + " (" + opt.min + "–" + opt.max + ")" };
        return { value: n };
    }
    if (opt.type === "string")
        return { value: t };
    // choice
    var c = t.toLowerCase();
    if (opt.choices.indexOf(c) < 0)
        return { error: "E474: Invalid argument: " + opt.name + "=" + t + " (one of: " + opt.choices.join(", ") + ")" };
    return { value: c };
}

// ---- durations ----------------------------------------------------------------------------

// "24h" / "30m" / "90s" / "7d" / "1w" -> seconds, or null.
function parseDurationSecs(s) {
    var m = String(s || "").trim().match(/^([0-9]+)([smhdw])$/);
    if (!m)
        return null;
    var mult = { s: 1, m: 60, h: 3600, d: 86400, w: 604800 }[m[2]];
    return parseInt(m[1], 10) * mult;
}

// ---- parsing ------------------------------------------------------------------------------

// Commands, for completion and :help.
var COMMANDS = ["set", "w", "wq", "x", "q", "q!", "settings", "tab", "tree", "pin", "delete",
                "help", "yank", "save", "term", "edit", "gedit", "fetch", "play", "title", "note",
                "category", "tag", "untag"];

// `line` (without or with its leading ':') -> a command object, or { error }.
// An empty line is { error: "" }: nothing to run, nothing to report.
function parse(line) {
    var l = String(line || "").trim().replace(/^:+/, "").trim();
    if (!l.length)
        return { error: "" };
    if (l[0] === "!") {
        var sh = l.slice(1).trim();
        return sh.length ? { cmd: "shell", arg: sh }
                         : { error: "E471: Argument required: :!command  (% = the clip as a file)" };
    }
    var ws = l.search(/\s/);
    var cmd = ws < 0 ? l : l.slice(0, ws);
    var rest = ws < 0 ? "" : l.slice(ws).trim();
    switch (cmd) {
    case "w": case "write":
        return { cmd: "write" };
    case "wq": case "x": case "xit": case "wq!": case "x!":
        return { cmd: "writequit" };
    case "q": case "quit":
        return { cmd: "quit" };
    case "q!": case "quit!":
        return { cmd: "forcequit" };
    case "se": case "set":
        return parseSet(rest);
    case "settings": case "options": case "opt":
        return { cmd: "settings" };
    case "tab": case "tabn":
        return rest.length ? { cmd: "tab", arg: rest.toLowerCase() } : { error: "E471: Argument required" };
    case "tree":
        return { cmd: "tree" };
    case "pin":
        return parsePin(rest);
    case "d": case "delete":
        return { cmd: "delete" };
    case "h": case "help":
        return { cmd: "help" };
    case "y": case "yank":
        return { cmd: "yank" };
    case "sav": case "save":
        return { cmd: "save" };
    case "pl": case "play":
        return { cmd: "play" };
    case "fe": case "fetch":
        return { cmd: "fetch" };
    case "ti": case "title":
        return metaValue("title", rest);
    case "note":
        return metaValue("note", rest);
    case "cat": case "category":
        return metaValue("category", rest);
    case "tag": case "untag":
        return metaTags(cmd === "tag", rest);
    case "te": case "ter": case "term": case "terminal":
        return rest.length ? { cmd: "term", arg: rest }
                           : { error: "E471: Argument required: :term command  (e.g. :term nvim %)" };
    case "e": case "edit":
        return { cmd: "edit", arg: rest };
    case "ge": case "gedit":
        return { cmd: "gedit", arg: rest };
    default:
        return { error: "E492: Not an editor command: " + cmd };
    }
}


// ---- entry metadata: :title :note :category :tag :untag ------------------------------------
// The same rules as `clipborg_ipc::meta` in crates/clipborg-ipc/src/meta.rs, which is the
// source of truth (the daemon checks them again). Keep every constant and rule below in
// step with it: the GPUI popup calls that code directly, so both GUIs must reject the same
// input. Lengths count characters (code points), as Rust's `chars().count()` does.

var CATEGORIES = ["url", "color", "file-path", "email", "code", "text", "image", "files"];
var MAX_KEY_LEN = 32;
var MAX_VALUE_LEN = 4096;
var MAX_TAG_LEN = 64;

// Rust's `char::is_whitespace` (Unicode White_Space; U+0085 is also a control character).
var WS = "\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000";
var WS_ANY = new RegExp("[" + WS + "]");
var WS_SPLIT = new RegExp("[" + WS + "]+");
var WS_TRIM =new RegExp("^[" + WS + "]+|[" + WS + "]+$", "g");
// Rust's `char::is_control` (Cc): C0, DEL and C1.
var CONTROL = /[\u0000-\u001f\u007f-\u009f]/;

function charCount(s) {
    return Array.from(s).length;
}

// `meta::valid_key`: lowercase ASCII, starting with a letter, then letters, digits and `_`;
// `tags` is reserved.
function validKey(key) {
    return /^[a-z][a-z0-9_]*$/.test(key) && key !== "tags" && key.length <= MAX_KEY_LEN;
}

// `meta::check_value`: the reason `value` can't be stored under `key`, or null.
function checkValue(key, value) {
    if (!validKey(key))
        return "invalid key \"" + key + "\": lowercase letters, digits and _, starting with a letter, at most " + MAX_KEY_LEN;
    if (charCount(value) > MAX_VALUE_LEN)
        return key + ": longer than " + MAX_VALUE_LEN + " characters";
    if (value.indexOf("\u0000") >= 0)
        return key + ": contains a NUL byte";
    if (key === "category" && value.length && CATEGORIES.indexOf(value) < 0)
        return "category must be one of " + CATEGORIES.join(", ");
    return null;
}

// `meta::normalize_tag`: "#Work" -> "work"; null when empty, longer than 64 characters, or
// holding whitespace, a comma or a control character.
function normalizeTag(tag) {
    var t = String(tag === undefined || tag === null ? "" : tag).replace(WS_TRIM, "");
    if (t[0] === "#")
        t = t.slice(1);
    t = t.toLowerCase();
    if (!t.length || charCount(t) > MAX_TAG_LEN || WS_ANY.test(t) || t.indexOf(",") >= 0 || CONTROL.test(t))
        return null;
    return t;
}

// "tag:#Work sub:video rust docs" -> { query: "rust docs", tag: "work", sub: "video" }.
// Mirrors `split_search` in crates/clipborg-gui/src/model.rs and the TUI's `tag:` filter:
// tags are normalised, several `tag:` words accumulate, `tag:a,b` matches either, and when
// none is valid (a bare `tag:`) `tag` is the invalid text so the daemon matches nothing;
// `tag` is null for no filter. `sub:` is last-wins ("" when absent).
function splitSearch(text) {
    var tags = [];
    var bad = null;
    var sub = "";
    var words = [];
    String(text || "").split(WS_SPLIT).forEach(function (w) {
        if (!w.length)
            return;
        if (w.indexOf("tag:") === 0) {
            w.slice(4).split(",").forEach(function (part) {
                var t = normalizeTag(part);
                if (t === null)
                    bad = part;
                else if (tags.indexOf(t) < 0)
                    tags.push(t);
            });
        } else if (w.indexOf("sub:") === 0) {
            if (w.length > 4)
                sub = w.slice(4);
        } else {
            words.push(w);
        }
    });
    return { query: words.join(" "), tag: tags.length ? tags.join(",") : bad, sub: sub };
}

// `:title Some text` sets the clip's own title; `:title` alone unsets it.
function metaValue(key, rest) {
    if (!rest.length)
        return { cmd: "meta", edit: { unset: [key] } };
    // Rust lowercases the category with `to_ascii_lowercase`
    var v = key === "category" ? rest.replace(/[A-Z]/g, function (c) { return c.toLowerCase(); }) : rest;
    var bad = checkValue(key, v);
    if (bad !== null)
        return { error: "E474: " + bad };
    var set = {};
    set[key] = v;
    return { cmd: "meta", edit: { set: set } };
}

// `:tag a b` / `:untag a b`
function metaTags(add, rest) {
    var words = rest.split(/\s+/).filter(function (w) { return w.length; });
    if (!words.length)
        return { error: "E471: Argument required: :" + (add ? "tag" : "untag") + " TAG…" };
    var tags = [];
    for (var i = 0; i < words.length; i++) {
        var t = normalizeTag(words[i]);
        if (t === null)
            return { error: "E474: invalid tag \"" + words[i] + "\"" };
        tags.push(t);
    }
    return { cmd: "meta", edit: add ? { tag_add: tags } : { tag_remove: tags } };
}
function parsePin(arg) {
    if (!arg.length)
        return { error: "E471: Argument required: forever, session, none, or a duration like 24h" };
    if (arg === "forever" || arg === "session" || arg === "none")
        return { cmd: "pin", mode: arg };
    var secs = parseDurationSecs(arg);
    return secs === null ? { error: "E474: Invalid argument: " + arg } : { cmd: "pin", mode: "until", secs: secs };
}

// :set forms — `opt=v`, `opt v`, `opt:v`, `opt?`, `opt&`, `opt+=n`/`opt-=n`, and for
// switches bare `opt` (on), `noopt` (off), `opt!`/`invopt` (toggle). A bare non-switch
// `opt` shows the value, as in vim.
function parseSet(arg) {
    if (!arg.length)
        return { error: "E471: Argument required (see :help)" };
    var m = arg.match(/^([A-Za-z0-9_]+)(.*)$/);
    if (!m)
        return { error: "E518: Unknown option: " + arg };
    var name = m[1];
    var t = m[2];
    var opt = option(name);
    if (!opt) {
        // noopt / invopt only exist for switches
        var low = name.toLowerCase();
        var sw;
        if (low.indexOf("no") === 0 && option(low.slice(2)) && option(low.slice(2)).type === "bool") {
            opt = option(low.slice(2));
            sw = false;
        } else if (low.indexOf("inv") === 0 && option(low.slice(3)) && option(low.slice(3)).type === "bool") {
            opt = option(low.slice(3));
            sw = "toggle";
        } else {
            return { error: "E518: Unknown option: " + name };
        }
        if (t.trim().length)
            return { error: "E474: Invalid argument: " + arg };
        return { cmd: "set", opt: opt.name, action: "switch", value: sw };
    }
    if (!t.trim().length)
        return opt.type === "bool" ? { cmd: "set", opt: opt.name, action: "switch", value: true }
                                   : { cmd: "set", opt: opt.name, action: "show" };
    if (t === "?")
        return { cmd: "set", opt: opt.name, action: "show" };
    if (t === "&")
        return { cmd: "set", opt: opt.name, action: "reset" };
    if (t === "!") {
        if (opt.type !== "bool")
            return { error: "E488: Trailing characters: " + arg };
        return { cmd: "set", opt: opt.name, action: "switch", value: "toggle" };
    }
    var add = t.match(/^([+-])=\s*(.*)$/);
    if (add) {
        if (opt.type !== "int")
            return { error: "E521: Number required: " + opt.name + " is not a number" };
        if (!/^[0-9]+$/.test(add[2].trim()))
            return { error: "E521: Number required after =: " + arg };
        var n = parseInt(add[2], 10);
        return { cmd: "set", opt: opt.name, action: "add", value: add[1] === "-" ? -n : n };
    }
    var v;
    if (t[0] === "=" || t[0] === ":")
        v = t.slice(1);
    else if (/^\s/.test(t))
        v = t.trim();
    else
        return { error: "E518: Unknown option: " + name + t };
    var c = coerce(opt, v);
    if (c.error)
        return { error: c.error };
    return { cmd: "set", opt: opt.name, action: "assign", value: c.value };
}

// ---- completion ---------------------------------------------------------------------------

// Tab completion: the line completed to the longest unambiguous prefix, or null when there is
// nothing to add. Completes a command name, a `:set` option name, or a `:tab` name.
function complete(line) {
    var l = String(line || "");
    var m = l.match(/^(\s*:?\s*)(se|set)(\s+)([A-Za-z0-9_]*)$/);
    if (m)
        return extend(l, m[4], OPTIONS.map(function (o) { return o.name; }));
    m = l.match(/^(\s*:?\s*)(tab|tabn)(\s+)([A-Za-z]*)$/);
    if (m)
        return extend(l, m[4], TABS);
    m = l.match(/^(\s*:?\s*)([A-Za-z!]*)$/);
    if (m)
        return extend(l, m[2], COMMANDS);
    return null;
}

function extend(line, word, candidates) {
    var hits = candidates.filter(function (c) { return c.indexOf(word) === 0; });
    if (!hits.length)
        return null;
    var common = hits[0];
    for (var i = 1; i < hits.length; i++) {
        var j = 0;
        while (j < common.length && j < hits[i].length && common[j] === hits[i][j])
            j++;
        common = common.slice(0, j);
    }
    // a unique hit gets a trailing space so the next word can be typed straight away
    var add = common.slice(word.length) + (hits.length === 1 ? " " : "");
    return add.length ? line + add : null;
}

function help() {
    return ":set opt=v|opt?|opt&|noopt  ·  :w  :q  :q!  :wq  ·  :settings  ·  :tab NAME|N  ·  :tree  ·  " +
           ":pin forever|session|none|24h  ·  :delete  ·  :!cmd (% = the clip as a file)  :yank  :save  ·  " +
           ":term cmd  ·  :edit [editor]  :gedit [editor]  ·  Ctrl+I / :fetch (remote images, page card; needs [remote] … = ask or on in config.toml)  :play (media)  ·  " +
           ":title :note :category [v]  :tag :untag TAG…  ·  options: " +
           OPTIONS.map(function (o) { return o.name; }).join(" ");
}
