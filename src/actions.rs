//! Per-entry actions beyond the default copy-back: open in browser, edit in
//! `$EDITOR`, tmux session in a file's directory, curl commands, etc.
//!
//! Built-ins and user-defined actions (from config.toml) share the same
//! `Action` shape and are matched purely by `categories` (empty = universal) —
//! every entry kind sets a 1:1 category (text/url/color/email/file-path/code,
//! or "files"/"image"), so category alone is enough to scope an action.
//!
//! Template placeholders are substituted per-argv-element, never concatenated
//! into a shell string: `Exec`/`Terminal` actions pass the rendered Vec<String>
//! straight to `Command`, so clipboard content containing shell metacharacters
//! can't break out of the intended argv. `Copy` actions never execute
//! anything — the rendered text just becomes the new clipboard content. That text
//! may still be a command line the user pastes into a shell (`curl-cmd`), so such a
//! template uses `{content_shq}`, never `'{content}'`.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::copyback;
use crate::db::Entry;
use crate::platform;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionMode {
    /// Render the template, join with spaces, copy the result as clipboard text.
    Copy,
    /// Render the template, spawn it detached (no TTY needed).
    Exec,
    /// Render the template, run it inside the configured terminal
    /// (`terminal` in config, else `$TERMINAL`, else `ghostty`) with `-e`.
    ///
    /// The argv guarantee holds only for an emulator whose `-e` takes the rest of the argv
    /// as the command (ghostty, kitty, alacritty, foot, xterm, ...). One whose `-e` takes a
    /// single string (xfce4-terminal) re-splits it; the README says to wrap such a terminal.
    Terminal,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub categories: Vec<String>,
    pub template: Vec<String>,
    pub mode: ActionMode,
    #[serde(default)]
    pub cwd: Option<String>,
}

/// Empty `categories` = universal; shared by actions and llm prompts.
pub(crate) fn category_matches(categories: &[String], category: &str) -> bool {
    categories.is_empty() || categories.iter().any(|c| c == category)
}

impl Action {
    fn matches(&self, category: &str) -> bool {
        category_matches(&self.categories, category)
    }
}

pub fn builtin_actions() -> Vec<Action> {
    use ActionMode::*;
    vec![
        // -- url --
        Action {
            id: "open-browser".into(),
            label: "Open in browser".into(),
            categories: vec!["url".into()],
            template: vec![platform::open_command().into(), "{content}".into()],
            mode: Exec,
            cwd: None,
        },
        Action {
            id: "curl-cmd".into(),
            label: "Copy as curl command".into(),
            categories: vec!["url".into()],
            template: vec!["curl -sL {content_shq}".into()],
            mode: Copy,
            cwd: None,
        },
        Action {
            id: "curl-view".into(),
            label: "Run curl in terminal".into(),
            categories: vec!["url".into()],
            template: vec![
                "sh".into(),
                "-c".into(),
                "exec curl -sL \"$1\"".into(),
                "curl-view".into(),
                "{content}".into(),
            ],
            mode: Terminal,
            cwd: None,
        },
        Action {
            id: "download".into(),
            label: "Download to ~/Downloads".into(),
            categories: vec!["url".into()],
            template: vec!["curl".into(), "-LO".into(), "{content}".into()],
            mode: Terminal,
            cwd: Some("~/Downloads".into()),
        },
        Action {
            id: "markdown-link".into(),
            label: "Copy as markdown link".into(),
            categories: vec!["url".into()],
            template: vec!["[{content}]({content})".into()],
            mode: Copy,
            cwd: None,
        },
        // -- email --
        Action {
            id: "mailto".into(),
            label: "Open in mail client".into(),
            categories: vec!["email".into()],
            template: vec![platform::open_command().into(), "mailto:{content}".into()],
            mode: Exec,
            cwd: None,
        },
        // -- file-path (and image-path: a path that points at an image) --
        Action {
            id: "open-file".into(),
            label: "Open file".into(),
            categories: vec!["file-path".into(), "image-path".into()],
            template: vec![platform::open_command().into(), "{path}".into()],
            mode: Exec,
            cwd: None,
        },
        Action {
            id: "edit-file".into(),
            label: "Edit in $EDITOR".into(),
            categories: vec!["file-path".into()],
            template: vec![
                "sh".into(),
                "-c".into(),
                "exec \"${EDITOR:-vi}\" \"$1\"".into(),
                "edit-file".into(),
                "{path}".into(),
            ],
            mode: Terminal,
            cwd: None,
        },
        Action {
            id: "reveal-file".into(),
            label: "Reveal in file manager".into(),
            categories: vec!["file-path".into(), "image-path".into()],
            template: platform::reveal_template(),
            mode: Exec,
            cwd: None,
        },
        Action {
            id: "tmux-file-dir".into(),
            label: "tmux session here".into(),
            categories: vec!["file-path".into(), "image-path".into()],
            template: vec![
                "sh".into(),
                "-c".into(),
                "exec tmux new-session -A -s \"$1\" -c \"$2\"".into(),
                "tmux-file-dir".into(),
                "{basename}".into(),
                "{dir}".into(),
            ],
            mode: Terminal,
            cwd: None,
        },
        Action {
            id: "copy-file-uri".into(),
            label: "Copy as file:// URI".into(),
            categories: vec!["file-path".into(), "image-path".into()],
            template: vec!["{file_uri}".into()],
            mode: Copy,
            cwd: None,
        },
        // -- files (uri-list) --
        Action {
            id: "open-first-file".into(),
            label: "Open first file".into(),
            categories: vec!["files".into()],
            template: vec![platform::open_command().into(), "{path}".into()],
            mode: Exec,
            cwd: None,
        },
        Action {
            id: "reveal-files-dir".into(),
            label: "Reveal in file manager".into(),
            categories: vec!["files".into()],
            template: platform::reveal_template(),
            mode: Exec,
            cwd: None,
        },
        Action {
            id: "tmux-files-dir".into(),
            label: "tmux session here".into(),
            categories: vec!["files".into()],
            template: vec![
                "sh".into(),
                "-c".into(),
                "exec tmux new-session -A -s \"$1\" -c \"$2\"".into(),
                "tmux-files-dir".into(),
                "{basename}".into(),
                "{dir}".into(),
            ],
            mode: Terminal,
            cwd: None,
        },
        // -- text (and code, where noted) --
        Action {
            id: "web-search".into(),
            label: "Web search".into(),
            categories: vec!["text".into()],
            template: vec![
                platform::open_command().into(),
                "https://duckduckgo.com/?q={content_urlenc}".into(),
            ],
            mode: Exec,
            cwd: None,
        },
        Action {
            id: "save-file".into(),
            label: "Save to ~/Downloads".into(),
            categories: vec!["text".into(), "code".into()],
            template: vec![
                "sh".into(),
                "-c".into(),
                "printf '%s' \"$1\" > \"$HOME/Downloads/clipborg-$(date +%Y%m%d-%H%M%S).txt\""
                    .into(),
                "save-file".into(),
                "{content}".into(),
            ],
            mode: Exec,
            cwd: None,
        },
        Action {
            id: "copy-codeblock".into(),
            label: "Copy as markdown code block".into(),
            categories: vec!["text".into(), "code".into()],
            template: vec!["```\n{content}\n```".into()],
            mode: Copy,
            cwd: None,
        },
        // -- image --
        Action {
            id: "open-image".into(),
            label: "Open in viewer".into(),
            categories: vec!["image".into()],
            template: vec![platform::open_command().into(), "{path}".into()],
            mode: Exec,
            cwd: None,
        },
        Action {
            id: "reveal-image".into(),
            label: "Reveal in file manager".into(),
            categories: vec!["image".into()],
            template: platform::reveal_template(),
            mode: Exec,
            cwd: None,
        },
    ]
}

/// Built-ins with user config actions merged in (by id: override if present,
/// otherwise appended), preserving built-in order for stable menu ordering.
pub fn merged_actions(user: &[Action]) -> Vec<Action> {
    let mut actions = builtin_actions();
    for u in user {
        if let Some(existing) = actions.iter_mut().find(|a| a.id == u.id) {
            *existing = u.clone();
        } else {
            actions.push(u.clone());
        }
    }
    actions
}

/// Actions whose `categories` match this entry's category, in menu order.
pub fn applicable<'a>(actions: &'a [Action], entry: &Entry) -> Vec<&'a Action> {
    actions
        .iter()
        .filter(|a| a.matches(&entry.category))
        .collect()
}

fn expand_tilde(s: &str) -> String {
    if let Some(rest) = s.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest).to_string_lossy().into_owned();
    }
    s.to_string()
}

/// Best-effort filesystem path for an entry: the image file, the first
/// uri-list entry, the file-path content itself, or nvim-hook metadata.
pub(crate) fn entry_path(e: &Entry) -> Option<String> {
    match e.category.as_str() {
        "image" => e.image_path.clone(),
        "files" => e
            .content
            .as_deref()?
            .lines()
            .find(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .map(|l| crate::uri::file_uri_path(l.trim())),
        "file-path" | "image-path" => e
            .content
            .as_deref()
            .map(|c| expand_tilde(&crate::uri::file_uri_path(c.trim()))),
        _ => e.file_path.clone(),
    }
}

fn entry_dir(e: &Entry) -> String {
    entry_path(e)
        .and_then(|p| {
            Path::new(&p)
                .parent()
                .map(|d| d.to_string_lossy().into_owned())
        })
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| ".".into())
}

fn entry_basename(dir: &str) -> String {
    Path::new(dir)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".into())
}

/// Percent-encode for safe embedding in a URL query value (RFC 3986
/// unreserved characters pass through, everything else becomes %XX bytes).
fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// One POSIX shell word: `s` in single quotes, each `'` written as `'\''`. Nothing inside
/// single quotes is special to `sh`, so the word is always exactly `s`.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

pub(crate) fn render_one(template: &str, e: &Entry) -> String {
    let content = e.content.clone().unwrap_or_default();
    // A url or email clip was recognised from its trimmed text, so surrounding whitespace
    // is never part of it: `echo URL | wl-copy` stores a trailing newline, which ended up
    // inside the quoted URL of "Copy as curl command" (and in the browser's and curl's
    // argument).
    let content = match e.category.as_str() {
        "url" | "email" => content.trim().to_string(),
        _ => content,
    };
    let path = entry_path(e).unwrap_or_default();
    let dir = entry_dir(e);
    let basename = entry_basename(&dir);
    let id = e.id.to_string();
    let urlenc = urlencode(&content);
    let shq = shell_quote(&content);
    // `{path}` is a decoded path; a URI of it escapes everything but the separators.
    let file_uri = format!("file://{}", urlencode(&path).replace("%2F", "/"));
    let values: [(&str, &str); 10] = [
        ("{content_urlenc}", &urlenc),
        ("{content_shq}", &shq),
        ("{file_uri}", &file_uri),
        ("{content}", &content),
        ("{url}", &content),
        ("{path}", &path),
        ("{dir}", &dir),
        ("{basename}", &basename),
        ("{id}", &id),
        ("{first_line}", &e.preview),
    ];
    substitute_once(template, &values)
}

/// Replace each placeholder token found in `template` with its value, in one
/// left-to-right pass. Substituted text is never scanned again: chained
/// `.replace()` calls re-expanded placeholders that arrived *inside* the
/// content, so a clip of `{url}` repeated grew quadratically and `{path}`/`{id}`
/// pulled entry metadata into whatever the template fed.
fn substitute_once(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        match values.iter().find(|(token, _)| rest.starts_with(token)) {
            Some((token, value)) => {
                out.push_str(value);
                rest = &rest[token.len()..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn render(template: &[String], e: &Entry) -> Vec<String> {
    template.iter().map(|t| render_one(t, e)).collect()
}

/// `terminal` is the configured emulator for `Terminal`-mode actions; `None`
/// falls back to `$TERMINAL`, then `ghostty`.
pub fn run(action: &Action, entry: &Entry, terminal: Option<&str>) -> Result<()> {
    let args = render(&action.template, entry);
    match action.mode {
        ActionMode::Copy => {
            let text = args.join(" ");
            copyback::copy_text(&text)
        }
        ActionMode::Exec => spawn_detached(&args, action.cwd.as_deref(), entry).map(drop),
        ActionMode::Terminal => {
            let terminal = terminal
                .map(str::to_owned)
                .unwrap_or_else(|| std::env::var("TERMINAL").unwrap_or_else(|_| "ghostty".into()));
            let mut full = vec![terminal, "-e".into()];
            full.extend(args);
            spawn_detached(&full, action.cwd.as_deref(), entry).map(drop)
        }
    }
}

/// Spawn `args` in its own session and return its pid once it has survived a short grace
/// window (or exited cleanly within it).
fn spawn_detached(args: &[String], cwd: Option<&str>, entry: &Entry) -> Result<u32> {
    let Some((program, rest)) = args.split_first() else {
        bail!("action has an empty template");
    };
    let mut cmd = Command::new(program);
    cmd.args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // setsid: drop the controlling terminal, not just the stdio fds. Without it
    // an xdg-open handler that is a terminal app (helix, nvim, ...) re-opens
    // /dev/tty and fights the TUI for the screen — inside a tmux popup it also
    // holds the popup pty so the popup can never close. Detached, such a
    // handler fails fast instead, and the grace check below surfaces that.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    if let Some(cwd) = cwd {
        cmd.current_dir(expand_tilde(&render_one(cwd, entry)));
    }
    let mut child = cmd.spawn().with_context(|| format!("spawning {program}"))?;
    let pid = child.id();
    // Fire-and-forget, but give it a ~300ms grace window: a handler that dies
    // immediately (bad path, terminal-only app with no terminal) gets reported
    // instead of silently doing nothing. Anything still running is fine.
    for _ in 0..6 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                bail!("{program} exited immediately with {status}");
            }
            return Ok(pid);
        }
    }
    // Still running, and still our child: someone has to wait for it, or every launch
    // that outlives the grace window (an editor, a viewer) stays a zombie in the daemon.
    std::thread::spawn(move || child.wait());
    Ok(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(category: &str, content: Option<&str>) -> Entry {
        Entry {
            id: 1,
            hash: "h".into(),
            kind: "text".into(),
            category: category.into(),
            content: content.map(String::from),
            preview: content.unwrap_or_default().into(),
            image_path: None,
            image_mime: None,
            app_class: "".into(),
            window_title: "".into(),
            source: "clipboard".into(),
            file_path: None,
            filetype: None,
            line_range: None,
            register: None,
            pin_mode: "none".into(),
            expires_at: None,
            created_at: 0,
            modified_at: 0,
            last_used_at: 0,
            use_count: 0,
            ..Default::default()
        }
    }

    #[test]
    fn category_filters() {
        let actions = builtin_actions();
        let url_entry = entry("url", Some("https://example.com"));
        let apps: Vec<&str> = applicable(&actions, &url_entry)
            .iter()
            .map(|a| a.id.as_str())
            .collect();
        assert!(apps.contains(&"open-browser"));
        assert!(!apps.contains(&"open-file"));
    }

    #[test]
    fn placeholder_rendering() {
        let e = entry("file-path", Some("/tmp/sub/file.txt"));
        let rendered = render_one("{path} in {dir} ({basename})", &e);
        assert_eq!(rendered, "/tmp/sub/file.txt in /tmp/sub (sub)");
    }

    /// Placeholders are a property of the template: text substituted into it is
    /// never scanned again, so a clip can't pull in metadata or grow itself.
    #[test]
    fn substituted_content_is_not_re_expanded() {
        let e = entry("text", Some("{url}{path}{id}{dir}{first_line}"));
        assert_eq!(
            render_one("<{content}>", &e),
            "<{url}{path}{id}{dir}{first_line}>"
        );

        let bomb = "{url}".repeat(1000);
        let e = entry("text", Some(&bomb));
        assert_eq!(render_one("{content}", &e), bomb);
        assert_eq!(render_one("{url}", &e), bomb);
    }

    #[test]
    fn unknown_and_partial_placeholders_pass_through() {
        let e = entry("text", Some("x"));
        assert_eq!(
            render_one("{{content}} {nope} {content", &e),
            "{x} {nope} {content"
        );
    }

    #[test]
    fn tilde_expansion() {
        let e = entry("file-path", Some("~/notes.md"));
        let path = entry_path(&e).unwrap();
        assert!(path.starts_with('/'));
        assert!(path.ends_with("/notes.md"));
    }

    #[test]
    fn files_uses_first_uri() {
        let e = entry("files", Some("file:///tmp/a.txt\nfile:///tmp/b.txt"));
        assert_eq!(entry_path(&e).unwrap(), "/tmp/a.txt");
        assert_eq!(entry_dir(&e), "/tmp");
    }

    /// A path that points at an image is a path: it resolves like `file-path` and gets the
    /// file actions, except opening it in a text editor.
    #[test]
    fn image_paths_are_file_paths() {
        let e = entry("image-path", Some("file:///tmp/shots/a%20b.png"));
        assert_eq!(entry_path(&e).unwrap(), "/tmp/shots/a b.png");
        assert_eq!(entry_dir(&e), "/tmp/shots");
        let e = entry("image-path", Some("~/shots/grab.PNG"));
        assert!(entry_path(&e).unwrap().ends_with("/shots/grab.PNG"));
        assert!(entry_path(&e).unwrap().starts_with('/'));

        let actions = builtin_actions();
        let ids: Vec<&str> = applicable(&actions, &e)
            .iter()
            .map(|a| a.id.as_str())
            .collect();
        for id in ["open-file", "reveal-file", "tmux-file-dir", "copy-file-uri"] {
            assert!(ids.contains(&id), "{id}: {ids:?}");
        }
        assert!(!ids.contains(&"edit-file"), "{ids:?}");
    }

    /// `{path}` is decoded, so the URI built from it has to be encoded again.
    #[test]
    fn copy_file_uri_round_trips_escapes() {
        let copy = builtin_actions()
            .into_iter()
            .find(|a| a.id == "copy-file-uri")
            .unwrap();
        for (clip, uri) in [
            ("file:///tmp/a%20b.txt", "file:///tmp/a%20b.txt"),
            ("/tmp/€ #1.txt", "file:///tmp/%E2%82%AC%20%231.txt"),
            ("/tmp/plain-file_1.txt", "file:///tmp/plain-file_1.txt"),
        ] {
            let e = entry("file-path", Some(clip));
            assert_eq!(render(&copy.template, &e).join(" "), uri, "{clip}");
        }
    }

    /// A file manager's uri-list escapes spaces and non-ASCII; the path must not keep them.
    #[test]
    fn file_uris_are_percent_decoded() {
        let e = entry("files", Some("file:///tmp/a%20b.txt\nfile:///tmp/c.txt"));
        assert_eq!(entry_path(&e).unwrap(), "/tmp/a b.txt");
        let e = entry("file-path", Some("file:///tmp/%E2%82%AC%20x.txt"));
        assert_eq!(entry_path(&e).unwrap(), "/tmp/€ x.txt");
        // a plain path is already a path: its `%` is part of the name
        let e = entry("file-path", Some("/tmp/100%25.txt"));
        assert_eq!(entry_path(&e).unwrap(), "/tmp/100%25.txt");
    }

    #[test]
    fn exec_action_reports_immediate_failure() {
        let a = Action {
            id: "boom".into(),
            label: "Boom".into(),
            categories: vec![],
            template: vec!["sh".into(), "-c".into(), "exit 3".into()],
            mode: ActionMode::Exec,
            cwd: None,
        };
        let e = entry("text", Some("x"));
        let err = run(&a, &e, None).unwrap_err();
        assert!(format!("{err:#}").contains("exited immediately"), "{err:#}");
    }

    #[test]
    fn exec_action_long_running_is_fire_and_forget() {
        let a = Action {
            id: "slowok".into(),
            label: "Slow".into(),
            categories: vec![],
            template: vec!["sleep".into(), "2".into()],
            mode: ActionMode::Exec,
            cwd: None,
        };
        let e = entry("text", Some("x"));
        let t = std::time::Instant::now();
        run(&a, &e, None).unwrap();
        assert!(t.elapsed() < std::time::Duration::from_secs(1));
    }

    /// A launch that outlives the grace window is still reaped when it exits.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_long_running_launch_is_reaped() {
        let args: Vec<String> = ["sleep", "0.5"].map(String::from).into();
        let pid = spawn_detached(&args, None, &entry("text", Some("x"))).unwrap();
        let stat = format!("/proc/{pid}/stat");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // gone from /proc entirely once reaped; a zombie would stay, in state Z
        while std::path::Path::new(&stat).exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "pid {pid} not reaped: {}",
                std::fs::read_to_string(&stat).unwrap_or_default()
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[test]
    fn text_entries_have_actions() {
        let actions = builtin_actions();
        let e = entry("text", Some("some plain prose"));
        let ids: Vec<&str> = applicable(&actions, &e)
            .iter()
            .map(|a| a.id.as_str())
            .collect();
        assert!(ids.contains(&"web-search"));
        assert!(ids.contains(&"save-file"));
        assert!(ids.contains(&"copy-codeblock"));
    }

    #[test]
    fn urlencode_query() {
        let e = entry("text", Some("rust ratatui & 100% jazz?"));
        let rendered = render_one("https://duckduckgo.com/?q={content_urlenc}", &e);
        assert_eq!(
            rendered,
            "https://duckduckgo.com/?q=rust%20ratatui%20%26%20100%25%20jazz%3F"
        );
    }

    /// `curl-cmd` builds a shell string for the user to paste. A URL may contain `'`
    /// (`\S+` matches it), so the content must be quoted, not wrapped in bare quotes.
    #[test]
    fn curl_cmd_quotes_content_for_the_shell() {
        let url = "https://x/'$(touch pwned)'";
        let e = entry("url", Some(url));
        let curl = builtin_actions()
            .into_iter()
            .find(|a| a.id == "curl-cmd")
            .unwrap();
        let cmd = render(&curl.template, &e).join(" ");
        assert_eq!(cmd, r#"curl -sL 'https://x/'\''$(touch pwned)'\'''"#);
        // and a POSIX shell hands curl exactly the URL back, running nothing
        let out = Command::new("sh")
            .args(["-c", &cmd.replacen("curl -sL", "printf %s", 1)])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), url);
    }

    /// `echo URL | wl-copy` stores a trailing newline; it is not part of the URL.
    #[test]
    fn url_actions_drop_the_clips_surrounding_whitespace() {
        let e = entry("url", Some("https://example.com/?q=it's\n"));
        let by_id = |id: &str| {
            let a = builtin_actions().into_iter().find(|a| a.id == id).unwrap();
            render(&a.template, &e)
        };
        assert_eq!(
            by_id("curl-cmd"),
            [r"curl -sL 'https://example.com/?q=it'\''s'"]
        );
        assert_eq!(
            by_id("download"),
            ["curl", "-LO", "https://example.com/?q=it's"]
        );
        // other kinds keep their content as copied
        let text = entry("text", Some("line\n"));
        assert_eq!(render_one("{content}", &text), "line\n");
    }

    #[test]
    fn shell_quote_edge_cases() {
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("'"), r#"''\'''"#);
    }

    #[test]
    fn user_override_replaces_builtin() {
        let user = vec![Action {
            id: "open-browser".into(),
            label: "Open (custom)".into(),
            categories: vec!["url".into()],
            template: vec!["custom-opener".into(), "{content}".into()],
            mode: ActionMode::Exec,
            cwd: None,
        }];
        let merged = merged_actions(&user);
        let a = merged.iter().find(|a| a.id == "open-browser").unwrap();
        assert_eq!(a.label, "Open (custom)");
        // built-in count unchanged (override, not append)
        assert_eq!(merged.len(), builtin_actions().len());
    }

    #[test]
    fn user_new_action_appended() {
        let user = vec![Action {
            id: "my-thing".into(),
            label: "Custom".into(),
            categories: vec![],
            template: vec!["true".into()],
            mode: ActionMode::Exec,
            cwd: None,
        }];
        let merged = merged_actions(&user);
        assert_eq!(merged.len(), builtin_actions().len() + 1);
    }
}
