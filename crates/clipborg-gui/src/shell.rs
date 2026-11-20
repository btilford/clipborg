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
}

impl Drop for TempClip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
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
    let mut child = match Command::new("sh")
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
            let _ = child.kill();
            let _ = child.wait();
            break Status::Killed;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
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
}
