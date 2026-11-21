.pragma library

// `:!cmd`, `:term`, `:edit`, `:gedit` — the pure half, ported from the GPUI popup's
// `crates/clipborg-gui/src/shell.rs`. Keep the two in step.
//
// The rule everything here follows: **the clip never becomes part of the command text.** A
// clip is untrusted data (anything ever copied, from any web page), and splicing it into a
// `sh -c` string would let a clip run itself. It reaches a command three ways, none of them
// parsed by the shell:
//
//  * `%` — replaced by the *path* of a file holding the clip (a private temp file, or the
//    image file for an image clip), single-quoted. `\%` is a literal `%`, as in vim.
//  * stdin — the clip's text (redirected from that same file).
//  * `$CLIPBORG_*` environment variables.
//
// The dialog side (ClipboardDialog.qml) writes the temp file through RUNNER below, which
// takes the clip on stdin and the command as an argv word: no clip byte is ever inside a
// string a shell parses.

var OUTPUT_CAP = 256 * 1024;
var TIMEOUT_MS = 30000;

// `'…'` with embedded `'` closed, escaped and reopened: safe for any string in POSIX sh.
function quote(s) {
    return "'" + String(s).replace(/'/g, "'\\''") + "'";
}

// Characters that may sit right before / after a `%` that stands for the clip. Anything else
// makes it part of a word — `printf %s`, `date +%Y`, `50%`, `%20` — and it is left alone.
var BEFORE = " \t(=<>|&;`\"'";
var AFTER = " \t)<>|&;`\"'";

// Indices of the `%`s that mean "the clip": unescaped, and standing as a word.
function clipRefs(cmd) {
    var out = [];
    for (var i = 0; i < cmd.length; i++) {
        var c = cmd[i];
        if (c === "\\") {
            i++;
            continue;
        }
        if (c === "%") {
            var beforeOk = i === 0 || BEFORE.indexOf(cmd[i - 1]) >= 0;
            var afterOk = i + 1 === cmd.length || AFTER.indexOf(cmd[i + 1]) >= 0;
            if (beforeOk && afterOk)
                out.push(i);
        }
    }
    return out;
}

function wantsFile(cmd) {
    return clipRefs(cmd).length > 0;
}

// Replace each `%` that stands for the clip with `file` (already quoted by the caller), and
// `\%` with a literal `%`. Everything else is left for the shell.
function expand(cmd, file) {
    var refs = clipRefs(cmd);
    var out = "";
    for (var i = 0; i < cmd.length; i++) {
        var c = cmd[i];
        if (c === "\\" && cmd[i + 1] === "%") {
            out += "%";
            i++;
        } else if (c === "%" && refs.indexOf(i) >= 0) {
            out += file;
        } else {
            out += c;
        }
    }
    return out;
}

// A `%` glued to other characters (`%s`, `%:p`) in a command with no standalone `%` — the
// likely typo for "the clip", worth a note since it is passed through untouched.
function stuckPercent(cmd) {
    if (wantsFile(cmd))
        return null;
    var i = cmd.indexOf("%");
    if (i < 0 || (i > 0 && cmd[i - 1] === "\\"))
        return null;
    var m = cmd.slice(i).match(/^[^\s"']+/);
    return m ? m[0] : null;
}

var TERMINAL_EDITORS = ["vi", "vim", "nvim", "view", "nano", "micro", "hx", "helix", "emacs",
                        "kak", "ne", "joe"];
var INTERACTIVE = ["less", "more", "most", "man", "htop", "top", "btop", "fzf", "sk", "ssh",
                   "mosh", "tmux", "screen", "nnn", "ranger", "yazi", "lf", "mc", "tig",
                   "lazygit", "watch", "ipython"];

function isTerminalEditor(prog) {
    return TERMINAL_EDITORS.indexOf(prog) >= 0;
}

// The first interactive program the command starts, or null. Each `|` / `&&` / `||` / `;`
// segment is checked, after `sudo`, `env` and `VAR=value` prefixes. A guard, not a sandbox:
// `command nvim` gets past it on purpose.
function interactiveProgram(cmd) {
    var segs = String(cmd).split(/[|;&]/);
    for (var s = 0; s < segs.length; s++) {
        var words = segs[s].split(/\s+/).filter(function (w) { return w.length; });
        var k = 0;
        while (k < words.length) {
            var w = words[k];
            if (["sudo", "doas", "env", "exec", "time", "nice"].indexOf(w) >= 0 || w[0] === "-"
                    || (w.indexOf("=") > 0))
                k++;
            else
                break;
        }
        if (k >= words.length)
            continue;
        var prog = words[k].split("/").pop();
        if (TERMINAL_EDITORS.indexOf(prog) >= 0 || INTERACTIVE.indexOf(prog) >= 0)
            return prog;
    }
    return null;
}

// Editors that return immediately unless told to wait, and the flag that makes them block.
// Without it the edit would be read back before anything was edited.
var WAIT_FLAGS = {
    code: "--wait", codium: "--wait", zed: "--wait", subl: "--wait",
    gvim: "-f", mvim: "-f", kate: "--block",
    idea: "--wait", pycharm: "--wait", rustrover: "--wait", goland: "--wait",
    webstorm: "--wait", clion: "--wait", phpstorm: "--wait", rider: "--wait",
    datagrip: "--wait",
    "gnome-text-editor": "--standalone"
};

function waitFlag(editor) {
    var prog = String(editor).trim().split(/\s+/)[0] || "";
    prog = prog.split("/").pop().replace(/\.sh$/, "");
    return Object.prototype.hasOwnProperty.call(WAIT_FLAGS, prog) ? WAIT_FLAGS[prog] : null;
}

function isGuiEditor(editor) {
    return waitFlag(editor) !== null;
}

function blockingEditor(editor) {
    var flag = waitFlag(editor);
    if (flag && String(editor).split(/\s+/).indexOf(flag) < 0)
        return editor + " " + flag;
    return editor;
}

function needsTerminal(editor) {
    return interactiveProgram(editor) !== null;
}

// A file extension for the temp file, so tools that sniff by name (`bat %`, `$EDITOR %`) see
// the right type. From the entry's filetype when it has one, else its category.
var EXT = {
    rust: "rs", python: "py", javascript: "js", jsx: "js", typescript: "ts", tsx: "ts",
    bash: "sh", sh: "sh", zsh: "sh", fish: "fish", json: "json", yaml: "yaml", toml: "toml",
    ini: "ini", lua: "lua", go: "go", sql: "sql", html: "html", xml: "xml", diff: "diff",
    markdown: "md", md: "md", c: "c", cpp: "cpp", java: "java", kotlin: "kt", ruby: "rb",
    css: "css", qml: "qml", nix: "nix", vim: "vim"
};
function extension(entry, lang) {
    var ft = lang || (entry && entry.filetype ? String(entry.filetype).toLowerCase() : "");
    if (ft && EXT[ft])
        return EXT[ft];
    if (ft === "")
        return "txt";
    return /^[a-z0-9]{1,8}$/.test(ft) ? ft : "txt";
}

// The `$CLIPBORG_*` environment for a clip (or a register, which has no entry).
function envFor(entry, file) {
    var env = {};
    if (entry) {
        env.CLIPBORG_ID = String(entry.id);
        env.CLIPBORG_KIND = entry.kind || "";
        env.CLIPBORG_CATEGORY = entry.category || "";
        env.CLIPBORG_APP = entry.app_class || "";
        env.CLIPBORG_TITLE = entry.window_title || "";
        env.CLIPBORG_SOURCE = entry.source || "";
        if (entry.filetype)
            env.CLIPBORG_FILETYPE = entry.filetype;
        if (entry.file_path)
            env.CLIPBORG_FILE_PATH = entry.file_path;
        if (entry.line_range)
            env.CLIPBORG_LINE_RANGE = entry.line_range;
        if (entry.image_path)
            env.CLIPBORG_IMAGE = entry.image_path;
    }
    if (file)
        env.CLIPBORG_FILE = file;
    return env;
}

// `export VAR='value'` lines, for a script that runs outside the dialog (a terminal may not
// pass the environment through) — quoted, so a window title can't run anything.
function exports(env) {
    var out = "";
    for (var k in env)
        out += "export " + k + "=" + quote(env[k]) + "\n";
    return out;
}

// The script `:term` runs in a terminal: the command, then remove the temp file, then hold
// the window open on the exit status until Enter — like vim's `:terminal`.
function termScript(env, cmd, tmp) {
    var rm = tmp ? "rm -f " + quote(tmp) + "\n" : "";
    return exports(env) + cmd + "\ns=$?\n" + rm +
           "printf '\\n[exit %d — press Enter to close]' \"$s\"\nread _\n";
}

// The script `:edit` / `:gedit` run: edit, then store the file as a new clip through
// `clipborg insert` (the daemon's insert gates: a credential is refused) if it changed, and
// remove it either way. `filetype` travels quoted.
function editScript(editor, file, filetype) {
    var f = quote(file);
    var ft = filetype ? " --filetype " + quote(filetype) : "";
    return "before=$(cksum < " + f + ")\n" +
           blockingEditor(editor) + " " + f + "\n" +
           "if [ \"$(cksum < " + f + ")\" != \"$before\" ]; then\n" +
           "  if out=$(clipborg insert --source dialog-edit" + ft + " < " + f + " 2>&1); then\n" +
           "    echo \"clipborg: saved\"\n" +
           "  else\n" +
           "    echo \"clipborg: not saved: $out\"; sleep 3\n" +
           "  fi\n" +
           "else\n" +
           "  echo 'clipborg: unchanged, nothing stored'\n" +
           "fi\n" +
           "rm -f " + f + "\n";
}

// The command runs as its own process group (setsid), so stopping it — Ctrl-C, the timeout,
// the dialog closing — takes its whole pipeline down, not just the outer `sh`.
var RUN_TAIL =
    "if command -v setsid >/dev/null 2>&1; then setsid sh -c \"$1\" <&3 & else sh -c \"$1\" <&3 & fi\n" +
    "pid=$!\n" +
    // only ever a real child pid: never 0/1/empty, which `kill -- -$pid` would widen
    "case $pid in ''|*[!0-9]*|0|1) exit 125 ;; esac\n" +
    "trap 'kill -TERM -- -$pid 2>/dev/null || kill -TERM $pid 2>/dev/null; exit 143' TERM INT HUP\n" +
    "wait $pid\n";

// Writes stdin to "$CLIPBORG_FILE" — a private file (umask 077, directory 0700, created
// exclusively so nothing pre-planted is followed) — and then, when given a command as $1,
// runs it with the clip on stdin and removes the file. Run as
//   sh -c RUNNER clipborg-run [COMMAND]
// with the clip written to the process's stdin. The command is the user's own text, an argv
// word here; the clip is only ever data — on stdin and in the file.
var RUNNER =
    "umask 077\n" +
    "mkdir -p -m 700 \"${CLIPBORG_FILE%/*}\" || exit 125\n" +
    "( set -C; cat > \"$CLIPBORG_FILE\" ) || exit 125\n" +
    "[ $# -gt 0 ] || exit 0\n" +
    "trap 'rm -f \"$CLIPBORG_FILE\"' EXIT\n" +
    "exec 3< \"$CLIPBORG_FILE\"\n" +
    RUN_TAIL;

// Starts a detached terminal / editor (argv after $1) and removes the temp file $1 when that
// couldn't even start (126/127: not executable / not found). Any other exit leaves the file to
// the launched script — a single-instance terminal returns at once while its window still
// needs the file.
var LAUNCH =
    "f=$1; shift\n" +
    "\"$@\"\n" +
    "s=$?\n" +
    "if [ \"$s\" -eq 126 ] || [ \"$s\" -eq 127 ]; then rm -f -- \"$f\"; fi\n";

// Same, for a clip with no text (an image, whose `%` is its own file): no stdin, no temp file.
var RUNNER_NOFILE = "exec 3< /dev/null\n" + RUN_TAIL;

// The longest prefix of `s` that fits in `maxBytes` of UTF-8: { text, bytes, cut }. Never splits
// a surrogate pair.
function utf8Take(s, maxBytes) {
    var n = 0, i = 0;
    while (i < s.length) {
        var c = s.charCodeAt(i);
        var w = c < 0x80 ? 1 : c < 0x800 ? 2 : (c >= 0xd800 && c < 0xdc00 && i + 1 < s.length) ? 4 : 3;
        if (n + w > maxBytes)
            break;
        n += w;
        i += w === 4 ? 2 : 1;
    }
    return { text: s.slice(0, i), bytes: n, cut: i < s.length };
}
