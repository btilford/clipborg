//! `:!cmd` — run a shell command on the selected clip.
//!
//! The rule that everything here follows: **the clip never becomes part of the command
//! text.** A clip is untrusted data (anything ever copied, from any web page), and splicing it
//! into a `sh -c` string would let a clip run itself. It reaches the command three ways, none
//! of them parsed by the shell:
//!
//! * `%` — replaced by the *path* of a file holding the clip (a private temp file, or the
//!   image file for an image clip), single-quoted. `\%` is a literal `%`, as in vim.
//! * stdin — the clip's text.
//! * `$CLIPBORG_*` environment variables — id, category, kind, filetype, app, window title,
//!   source file path and line range, and `$CLIPBORG_FILE` (= what `%` expands to).
//!
//! The output is shown, not stored: nothing here writes it anywhere. Keeping it is an explicit
//! `:yank` / `:save` in the popup.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use clipborg_ipc::Entry;

/// Per stream. Enough for a screenful of `jq` and then some; a command that prints a
/// gigabyte must not take the popup down with it.
pub const OUTPUT_CAP: usize = 256 * 1024;
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// `'…'` with embedded `'` closed, escaped and reopened: safe for any byte string in POSIX sh.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Characters that may sit right before / after a `%` that stands for the clip. Anything
/// else makes it part of a word — `printf %s`, `date +%Y`, `50%`, `%20` — and it is left alone.
/// (Vim expands every `%`; that is a trap in a shell command line, where `%` is common.)
const BEFORE: &[char] = &[' ', '\t', '(', '=', '<', '>', '|', '&', ';', '`', '"', '\''];
const AFTER: &[char] = &[' ', '\t', ')', '<', '>', '|', '&', ';', '`', '"', '\''];

/// The positions of the `%`s that mean "the clip": unescaped, and standing as a word.
fn clip_refs(cmd: &str) -> Vec<usize> {
    let chars: Vec<(usize, char)> = cmd.char_indices().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let (pos, c) = chars[i];
        if c == '\\' {
            i += 2;
            continue;
        }
        if c == '%' {
            let before_ok = i == 0 || BEFORE.contains(&chars[i - 1].1);
            let after_ok = i + 1 == chars.len() || AFTER.contains(&chars[i + 1].1);
            if before_ok && after_ok {
                out.push(pos);
            }
        }
        i += 1;
    }
    out
}

/// Terminal editors — the part of [`INTERACTIVE`] that `:edit` is the answer for.
const TERMINAL_EDITORS: &[&str] = &[
    "vi", "vim", "nvim", "view", "gvim -v", "nano", "micro", "hx", "helix", "emacs", "kak", "ne",
    "joe",
];

/// Programs that need a terminal: under `:!` (pipes, no tty) they hang until the timeout.
const INTERACTIVE: &[&str] = &[
    "less", "more", "most", "man", "htop", "top", "btop", "fzf", "sk", "ssh", "mosh", "tmux",
    "screen", "nnn", "ranger", "yazi", "lf", "mc", "tig", "lazygit", "watch", "ipython",
];

/// Is `prog` (a bare program name, as [`interactive_program`] returns it) a terminal editor?
pub fn is_terminal_editor(prog: &str) -> bool {
    TERMINAL_EDITORS.contains(&prog)
}

/// The first interactive program the command starts, if any. Each `|` / `&&` / `||` / `;`
/// segment is checked, after `sudo`, `env` and `VAR=value` prefixes. A guard, not a sandbox:
/// `command nvim` gets past it on purpose, for anyone who knows what they're doing.
pub fn interactive_program(cmd: &str) -> Option<&'static str> {
    for seg in cmd.split(['|', ';', '&']) {
        let mut words = seg.split_whitespace().skip_while(|w| {
            matches!(*w, "sudo" | "doas" | "env" | "exec" | "time" | "nice")
                || w.starts_with('-')
                || (w.contains('=') && !w.starts_with('='))
        });
        let Some(first) = words.next() else { continue };
        let prog = first.rsplit('/').next().unwrap_or(first);
        if let Some(hit) = TERMINAL_EDITORS
            .iter()
            .chain(INTERACTIVE)
            .find(|p| **p == prog)
        {
            return Some(hit);
        }
    }
    None
}

/// A `%` glued to other characters (`%s`, `%:p`) in a command with no standalone `%` — the
/// likely typo for "the clip", worth a note since it is passed through untouched.
pub fn stuck_percent(cmd: &str) -> Option<String> {
    if wants_file(cmd) {
        return None;
    }
    let i = cmd.find('%')?;
    if cmd[..i].ends_with('\\') {
        return None;
    }
    let tok: String = cmd[i..]
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'')
        .collect();
    Some(tok)
}

/// Does the command reference the clip as `%`?
pub fn wants_file(cmd: &str) -> bool {
    !clip_refs(cmd).is_empty()
}

/// Replace each `%` that stands for the clip with `file` (already quoted by the caller), and
/// `\%` with a literal `%`. Every other character, including other `%`s and backslashes, is
/// left for the shell.
pub fn expand(cmd: &str, file: &str) -> String {
    let refs = clip_refs(cmd);
    let mut out = String::with_capacity(cmd.len() + file.len());
    let mut chars = cmd.char_indices().peekable();
    while let Some((pos, c)) = chars.next() {
        if c == '\\' && chars.peek().map(|(_, n)| *n) == Some('%') {
            out.push('%');
            chars.next();
        } else if c == '%' && refs.contains(&pos) {
            out.push_str(file);
        } else {
            out.push(c);
        }
    }
    out
}

/// A file extension for the temp file, so tools that sniff by name (`bat %`, `$EDITOR %`)
/// see the right type.
pub fn extension(e: &Entry, content: &str) -> &'static str {
    use crate::preview::{Kind, classify};
    let lang = match classify(e, content) {
        Kind::Markdown => return "md",
        Kind::Code(lang) => lang,
        Kind::Plain => return "txt",
    };
    match lang.as_str() {
        "rust" => "rs",
        "python" => "py",
        "javascript" | "jsx" => "js",
        "typescript" | "tsx" => "ts",
        "bash" | "sh" | "zsh" => "sh",
        "json" => "json",
        "yaml" => "yaml",
        "toml" => "toml",
        "ini" => "ini",
        "lua" => "lua",
        "go" => "go",
        "sql" => "sql",
        "html" => "html",
        "xml" => "xml",
        "diff" => "diff",
        "md" | "markdown" => "md",
        _ => "txt",
    }
}

pub fn env_for(e: &Entry, file: Option<&Path>) -> Vec<(String, String)> {
    let mut v = vec![
        ("CLIPBORG_ID".into(), e.id.to_string()),
        ("CLIPBORG_KIND".into(), e.kind.clone()),
        ("CLIPBORG_CATEGORY".into(), e.category.clone()),
        ("CLIPBORG_APP".into(), e.app_class.clone()),
        ("CLIPBORG_TITLE".into(), e.window_title.clone()),
        ("CLIPBORG_SOURCE".into(), e.source.clone()),
    ];
    let opt = [
        ("CLIPBORG_FILETYPE", &e.filetype),
        ("CLIPBORG_FILE_PATH", &e.file_path),
        ("CLIPBORG_LINE_RANGE", &e.line_range),
        ("CLIPBORG_IMAGE", &e.image_path),
    ];
    for (k, val) in opt {
        if let Some(val) = val {
            v.push((k.into(), val.clone()));
        }
    }
    if let Some(f) = file {
        v.push(("CLIPBORG_FILE".into(), f.display().to_string()));
    }
    v
}

/// A private temp file holding the clip, deleted on drop. `$XDG_RUNTIME_DIR/clipborg-gui/`,
/// directory 0700 and file 0600: the clip may be anything, and other users don't get to read
/// it while the command runs.
pub struct TempClip(PathBuf);

impl TempClip {
    pub fn write(content: &str, ext: &str) -> std::io::Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let dir = clipborg_ipc::runtime_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("clipborg-gui");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("clip-{}-{nanos}.{ext}", std::process::id()));
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        f.write_all(content.as_bytes())?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Hand the file to something that outlives this process (`:term`, `:edit`, `:gedit`), which
    /// removes it itself.
    pub fn keep(self) -> PathBuf {
        let p = self.0.clone();
        std::mem::forget(self);
        p
    }
}

impl Drop for TempClip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `export VAR='value'` lines for a script that runs outside this process. The terminal (or a
/// single-instance terminal's existing server) may not pass our environment through, so the
/// variables travel inside the script — quoted, so a window title can't run anything.
pub fn exports(env: &[(String, String)]) -> String {
    env.iter()
        .map(|(k, v)| format!("export {k}={}\n", quote(v)))
        .collect()
}

/// The script `:term` runs in a terminal: the command, then remove the temp file, then keep
/// the window open on the exit status until Enter — like vim's `:terminal`, so `:term jq . %`
/// doesn't vanish before it can be read.
pub fn term_script(env: &[(String, String)], cmd: &str, tmp: Option<&Path>) -> String {
    let rm = tmp
        .map(|p| format!("rm -f {}\n", quote(&p.display().to_string())))
        .unwrap_or_default();
    format!(
        "{}{cmd}\ns=$?\n{rm}printf '\\n[exit %d — press Enter to close]' \"$s\"\nread _\n",
        exports(env)
    )
}

/// Editors that return immediately unless told to wait, and the flag that makes them block.
/// Without it clipborg would read the file back before anything was edited.
const WAIT_FLAGS: &[(&str, &str)] = &[
    ("code", "--wait"),
    ("codium", "--wait"),
    ("zed", "--wait"),
    ("subl", "--wait"),
    ("gvim", "-f"),
    ("mvim", "-f"),
    ("kate", "--block"),
    // JetBrains launchers (Toolbox scripts and `bin/*.sh` alike — `.sh` is stripped before
    // the lookup): `--wait` returns when the file's tab is closed, not when the IDE quits.
    ("idea", "--wait"),
    ("pycharm", "--wait"),
    ("rustrover", "--wait"),
    ("goland", "--wait"),
    ("webstorm", "--wait"),
    ("clion", "--wait"),
    ("phpstorm", "--wait"),
    ("rider", "--wait"),
    ("datagrip", "--wait"),
    ("gnome-text-editor", "--standalone"),
];

/// The blocking flag for `editor`'s program, if it is a graphical editor known to need one.
fn wait_flag(editor: &str) -> Option<&'static str> {
    let prog = editor.split_whitespace().next().unwrap_or("");
    let prog = prog.rsplit('/').next().unwrap_or(prog);
    let prog = prog.strip_suffix(".sh").unwrap_or(prog);
    WAIT_FLAGS
        .iter()
        .find(|(p, _)| *p == prog)
        .map(|(_, flag)| *flag)
}

/// A graphical editor clipborg knows (one in the `--wait` table), so it opens directly.
pub fn is_gui_editor(editor: &str) -> bool {
    wait_flag(editor).is_some()
}

/// The editor command for `:edit` / `:gedit`, with its blocking flag added when it is known
/// to need one.
pub fn blocking_editor(editor: &str) -> String {
    match wait_flag(editor) {
        Some(flag) if !editor.split_whitespace().any(|w| w == flag) => {
            format!("{editor} {flag}")
        }
        _ => editor.to_string(),
    }
}

pub fn needs_terminal(editor: &str) -> bool {
    interactive_program(editor).is_some()
}

/// The script `:edit` / `:gedit` run: edit, then hand the file to `clipborg-gui --store-edit`, which
/// stores it if it changed and removes it either way. In a terminal for a terminal editor.
pub fn edit_script(editor: &str, file: &Path, store: &[String]) -> String {
    let f = quote(&file.display().to_string());
    let store: Vec<String> = store.iter().map(|a| quote(a)).collect();
    format!(
        "{} {f}\nexec {}\n",
        blocking_editor(editor),
        store.join(" ")
    )
}

/// "Did the edit change anything?" across two runs of this same binary: `DefaultHasher::new()`
/// has fixed keys, so the popup and the `--store-edit` helper it launches agree.
pub fn content_hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Start `argv` detached from this process: its own session, no stdio. The popup is about to
/// close and must not take the terminal or editor down with it.
pub fn spawn_detached(argv: &[String]) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let (prog, rest) = argv
        .split_first()
        .ok_or_else(|| std::io::Error::other("empty command"))?;
    let mut cmd = Command::new(prog);
    cmd.args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe and touches nothing in the parent.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().map(|_| ())
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Exited(i32),
    /// Killed by a signal we didn't send.
    Signaled,
    /// Ctrl-C.
    Killed,
    TimedOut,
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub stdout: String,
    pub stderr: String,
    pub status: Status,
    pub truncated: bool,
}

fn read_capped(mut r: impl Read + Send + 'static) -> std::thread::JoinHandle<(Vec<u8>, bool)> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut truncated = false;
        while let Ok(n) = r.read(&mut chunk) {
            if n == 0 {
                break;
            }
            // Keep draining past the cap so the child never blocks on a full pipe.
            let room = OUTPUT_CAP.saturating_sub(buf.len());
            buf.extend_from_slice(&chunk[..n.min(room)]);
            truncated |= n > room;
        }
        (buf, truncated)
    })
}

/// Run `sh -c cmdline`, blocking. Returns when it exits, times out, or `cancel` is set.
pub fn run(
    cmdline: &str,
    env: &[(String, String)],
    stdin: Option<String>,
    cancel: Arc<AtomicBool>,
    timeout: Duration,
) -> Outcome {
    let failed = |msg: String| Outcome {
        stdout: String::new(),
        stderr: String::new(),
        status: Status::Failed(msg),
        truncated: false,
    };
    use std::os::unix::process::CommandExt;
    // Own process group, so cancel/timeout can kill the whole command. Killing only `sh`
    // is not enough: dash (Debian's /bin/sh) forks the last command instead of exec'ing
    // it, so the real work outlives its shell, keeps the stdout/stderr pipes open, and
    // the readers below block until it exits on its own.
    let mut child = match Command::new("sh")
        .process_group(0)
        .arg("-c")
        .arg(cmdline)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return failed(format!("spawning sh: {e}")),
    };
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        // On its own thread: a command that doesn't read stdin must not deadlock us.
        std::thread::spawn(move || {
            let _ = pipe.write_all(text.as_bytes());
        });
    }
    let out = read_capped(child.stdout.take().expect("piped"));
    let err = read_capped(child.stderr.take().expect("piped"));

    let kill_group = |child: &mut std::process::Child| {
        // The group id is the child's pid (process_group(0)). It cannot have been reused:
        // the child is not reaped until the wait() right after this.
        if let Ok(pgid) = libc::pid_t::try_from(child.id()) {
            // SAFETY: kill(2) with a negative pid signals that process group; no memory
            // is touched.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    };
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                break match st.code() {
                    Some(c) => Status::Exited(c),
                    None => Status::Signaled,
                };
            }
            Ok(None) => {}
            Err(e) => break Status::Failed(e.to_string()),
        }
        if cancel.load(Ordering::Relaxed) {
            kill_group(&mut child);
            break Status::Killed;
        }
        if start.elapsed() > timeout {
            kill_group(&mut child);
            break Status::TimedOut;
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    let (o, ot) = out.join().unwrap_or_default();
    let (e, et) = err.join().unwrap_or_default();
    Outcome {
        stdout: String::from_utf8_lossy(&o).into_owned(),
        stderr: String::from_utf8_lossy(&e).into_owned(),
        status,
        truncated: ot || et,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_survives_hostile_paths() {
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        // round-trip through a real shell
        let nasty = "x'; rm -rf / #$(id)`id`";
        let out = run(
            &format!("printf %s {}", quote(nasty)),
            &[],
            None,
            Default::default(),
            TIMEOUT,
        );
        assert_eq!(out.stdout, nasty);
    }

    #[test]
    fn percent_expansion() {
        assert!(wants_file("jq . %"));
        assert!(wants_file("cat <%"));
        assert!(wants_file("wc -c \"$(cat %)\""));
        assert!(!wants_file(r"printf '50\%'"));
        assert!(!wants_file("date +%Y-%m-%d"));
        assert!(
            !wants_file("printf 'id=%s'"),
            "% inside a word is the shell's"
        );
        assert!(!wants_file("curl https://x/a%20b"));
        assert_eq!(expand("bat % && wc -l %", "'/f'"), "bat '/f' && wc -l '/f'");
        assert_eq!(
            expand("printf '%s\\n' \"$(cat %)\"", "'/f'"),
            "printf '%s\\n' \"$(cat '/f')\""
        );
        assert_eq!(expand(r"echo 100\% %", "X"), "echo 100% X");
        assert_eq!(expand("date +%Y", "X"), "date +%Y");
    }

    #[test]
    fn the_clip_reaches_the_command_as_data_only() {
        // A clip that is itself shell: it must come out as text, never run.
        let clip = "$(touch /tmp/clipborg-should-not-exist); echo pwned";
        let f = TempClip::write(clip, "txt").unwrap();
        let cmd = expand("cat %", &quote(&f.path().display().to_string()));
        let out = run(&cmd, &[], Some(clip.into()), Default::default(), TIMEOUT);
        assert_eq!(out.stdout, clip);
        let out = run("cat", &[], Some(clip.into()), Default::default(), TIMEOUT);
        assert_eq!(out.stdout, clip, "stdin");
        let env = vec![("CLIPBORG_TITLE".to_string(), clip.to_string())];
        let out = run(
            "printf %s \"$CLIPBORG_TITLE\"",
            &env,
            None,
            Default::default(),
            TIMEOUT,
        );
        assert_eq!(out.stdout, clip, "env");
        assert!(!Path::new("/tmp/clipborg-should-not-exist").exists());
        let p = f.path().to_path_buf();
        drop(f);
        assert!(!p.exists(), "temp file removed");
    }

    #[test]
    fn temp_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let f = TempClip::write("x", "txt").unwrap();
        let mode = std::fs::metadata(f.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn status_timeout_kill_and_cap() {
        let out = run(
            "echo hi; echo oops >&2; exit 3",
            &[],
            None,
            Default::default(),
            TIMEOUT,
        );
        assert_eq!(
            (out.stdout.as_str(), out.stderr.as_str()),
            ("hi\n", "oops\n")
        );
        assert_eq!(out.status, Status::Exited(3));

        let out = run(
            "sleep 5",
            &[],
            None,
            Default::default(),
            Duration::from_millis(100),
        );
        assert_eq!(out.status, Status::TimedOut);

        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            c2.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let out = run("sleep 5", &[], None, cancel, TIMEOUT);
        assert_eq!(out.status, Status::Killed);
        assert!(started.elapsed() < Duration::from_secs(2));

        // `sleep 5; :` makes every shell fork `sleep` rather than exec it (dash does that
        // even for a lone `sleep 5`), so the work outlives `sh`. Killing only the shell
        // left `sleep` holding the output pipes and run() blocked until it exited.
        let started = Instant::now();
        let out = run(
            "sleep 5; :",
            &[],
            None,
            Default::default(),
            Duration::from_millis(100),
        );
        assert_eq!(out.status, Status::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "grandchild killed too"
        );

        let out = run(
            &format!("head -c {} /dev/zero", OUTPUT_CAP * 2),
            &[],
            None,
            Default::default(),
            TIMEOUT,
        );
        assert!(out.truncated);
        assert_eq!(out.stdout.len(), OUTPUT_CAP);
        assert_eq!(out.status, Status::Exited(0), "drained, not blocked");
    }

    #[test]
    fn env_and_extension() {
        let e = Entry {
            id: 7,
            category: "code".into(),
            filetype: Some("rust".into()),
            ..Default::default()
        };
        let env = env_for(&e, Some(Path::new("/f.rs")));
        assert!(env.contains(&("CLIPBORG_ID".into(), "7".into())));
        assert!(env.contains(&("CLIPBORG_FILETYPE".into(), "rust".into())));
        assert!(env.contains(&("CLIPBORG_FILE".into(), "/f.rs".into())));
        assert_eq!(extension(&e, "fn main() {}"), "rs");
        let md = Entry {
            category: "text".into(),
            filetype: Some("markdown".into()),
            ..Default::default()
        };
        assert_eq!(extension(&md, "# x"), "md");
    }

    #[test]
    fn interactive_guard() {
        assert_eq!(interactive_program("nvim %"), Some("nvim"));
        assert_eq!(interactive_program("/usr/bin/less %"), Some("less"));
        assert_eq!(interactive_program("FOO=1 sudo -E vim x"), Some("vim"));
        assert_eq!(interactive_program("sudo vim x"), Some("vim"));
        assert_eq!(interactive_program("jq . % | less"), Some("less"));
        assert_eq!(interactive_program("jq . %"), None);
        assert_eq!(
            interactive_program("command nvim %"),
            None,
            "the escape hatch"
        );
    }

    #[test]
    fn stuck_percent_note() {
        assert_eq!(stuck_percent("nvim %s").as_deref(), Some("%s"));
        assert_eq!(stuck_percent("cat %:p").as_deref(), Some("%:p"));
        assert_eq!(
            stuck_percent("printf '%s' x %"),
            None,
            "a standalone % is there"
        );
        assert_eq!(stuck_percent("wc -l"), None);
        assert_eq!(stuck_percent(r"echo 50\%"), None);
    }

    #[test]
    fn scripts_quote_everything_that_came_from_a_clip() {
        let env = vec![(
            "CLIPBORG_TITLE".to_string(),
            "x'; touch /tmp/p #".to_string(),
        )];
        let sc = term_script(&env, "jq . '/t/c.json'", Some(Path::new("/t/c.json")));
        assert!(
            sc.starts_with("export CLIPBORG_TITLE='x'\\''; touch /tmp/p #'\n"),
            "{sc}"
        );
        assert!(
            sc.contains("jq . '/t/c.json'\ns=$?\nrm -f '/t/c.json'\n"),
            "{sc}"
        );
        // and the export really is inert
        let out = run(
            &format!("{}printf %s \"$CLIPBORG_TITLE\"", exports(&env)),
            &[],
            None,
            Default::default(),
            TIMEOUT,
        );
        assert_eq!(out.stdout, "x'; touch /tmp/p #");
    }

    #[test]
    fn editors() {
        assert_eq!(blocking_editor("code"), "code --wait");
        assert_eq!(blocking_editor("zed --wait"), "zed --wait");
        assert_eq!(blocking_editor("/usr/bin/gvim"), "/usr/bin/gvim -f");
        assert_eq!(blocking_editor("nvim"), "nvim");
        assert_eq!(blocking_editor("idea"), "idea --wait");
        assert_eq!(
            blocking_editor("/opt/jetbrains/bin/idea.sh"),
            "/opt/jetbrains/bin/idea.sh --wait"
        );
        assert_eq!(
            blocking_editor("/opt/pycharm/bin/pycharm.sh"),
            "/opt/pycharm/bin/pycharm.sh --wait"
        );
        assert!(is_gui_editor("/usr/bin/code"));
        assert!(!is_gui_editor("emacsclient -t"));
        assert!(is_terminal_editor("nvim"));
        assert!(!is_terminal_editor("htop"));
        assert_eq!(interactive_program("htop"), Some("htop"));
        assert!(needs_terminal("nvim"));
        assert!(!needs_terminal("zed --wait"));
        let sc = edit_script(
            "code",
            Path::new("/t/a b.rs"),
            &["/bin/clipborg-gui".into(), "--store-edit".into()],
        );
        assert_eq!(
            sc,
            "code --wait '/t/a b.rs'\nexec '/bin/clipborg-gui' '--store-edit'\n"
        );
    }
}
