//! LLM prompt actions: compose a prompt file with an entry's content, run a
//! configurable harness (claude CLI, opencode, ...) with the composed prompt,
//! capture stdout, and route the result to a new entry and/or the clipboard.
//!
//! Unlike `actions` (fire-and-forget spawn), this is the stdout-capture path:
//! the harness runs to completion under a timeout and its output comes back to
//! the caller. Harnesses are pure argv templates — adding one is config-only.
//! Delivery defaults to stdin (no `{prompt}` in the argv) so clipboard content
//! never shows up in `ps`; an explicit `{prompt}` placeholder opts into argv
//! delivery per-element, same injection-safe substitution as actions.
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::io::{Read, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::db::Entry;

/// How a prompt run executes. One value instead of interacting booleans, so a
/// prompt pinned to `capture` can never silently end up in a background tmux
/// session (and vice versa).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum LlmMode {
    /// Run the harness to completion, capture stdout, route the output per
    /// `copy_result` / `insert_result`.
    #[default]
    Capture,
    /// Interactive detached tmux session; no capture, routing flags ignored.
    Tmux,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    /// Harness used when a prompt doesn't name one.
    pub default_harness: String,
    /// Copy the harness output back to the clipboard (capture mode).
    pub copy_result: bool,
    /// Insert the harness output as a new entry, source = "llm" (capture mode).
    pub insert_result: bool,
    /// Default execution mode. Per-prompt `mode` pins a prompt regardless of
    /// this default.
    pub mode: LlmMode,
    pub timeout_secs: u64,
    pub harnesses: Vec<Harness>,
    pub prompts: Vec<Prompt>,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            default_harness: "claude".into(),
            copy_result: true,
            insert_result: true,
            mode: LlmMode::Capture,
            timeout_secs: 120,
            harnesses: Vec::new(),
            prompts: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Harness {
    pub id: String,
    /// Display name; accepted in config for future harness pickers even though
    /// nothing renders it yet (removing it would break configs that set it,
    /// via deny_unknown_fields).
    #[serde(default)]
    #[allow(dead_code)]
    pub label: Option<String>,
    /// argv template. An element containing `{prompt}` switches delivery from
    /// stdin to argv substitution.
    pub argv: Vec<String>,
    /// argv used for interactive tmux runs, when the capture argv is wrong for
    /// a live session (e.g. `claude -p` prints and exits — tmux mode wants
    /// plain `claude` so the session stays interactive). Unset = `argv`.
    #[serde(default)]
    pub argv_tmux: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prompt {
    pub id: String,
    pub label: String,
    /// Prompt file path: absolute, `~`-prefixed, or relative to
    /// `~/.config/clipvault/`.
    pub file: String,
    /// Entry categories this prompt applies to; empty = all (same semantics
    /// as actions).
    #[serde(default)]
    pub categories: Vec<String>,
    /// Harness override; falls back to `default_harness`.
    #[serde(default)]
    pub harness: Option<String>,
    /// Always open the composed prompt in `$EDITOR` before sending.
    #[serde(default)]
    pub edit_before_send: bool,
    /// Pin this prompt's execution mode. Unset = the `[llm]` `mode` default.
    /// A pinned mode wins over runtime toggles (a `capture` prompt never runs
    /// in a background tmux session).
    #[serde(default)]
    pub mode: Option<LlmMode>,
    /// Per-prompt override of the `[llm]` `copy_result` default.
    #[serde(default)]
    pub copy_result: Option<bool>,
    /// Per-prompt override of the `[llm]` `insert_result` default.
    #[serde(default)]
    pub insert_result: Option<bool>,
}

fn builtin_harnesses() -> Vec<Harness> {
    vec![
        Harness {
            id: "claude".into(),
            label: Some("Claude CLI".into()),
            argv: vec!["claude".into(), "-p".into()],
            // `claude "<prompt>"` opens an interactive session seeded with the
            // prompt; `claude -p` would print once and kill the tmux session.
            argv_tmux: Some(vec!["claude".into()]),
        },
        Harness {
            id: "opencode".into(),
            label: Some("opencode".into()),
            argv: vec!["opencode".into(), "run".into(), "{prompt}".into()],
            argv_tmux: None,
        },
    ]
}

impl LlmConfig {
    /// Built-in harnesses with `[[llm.harnesses]]` overrides/additions merged
    /// in by id, mirroring `actions::merged_actions`.
    pub fn all_harnesses(&self) -> Vec<Harness> {
        let mut harnesses = builtin_harnesses();
        for u in &self.harnesses {
            if let Some(existing) = harnesses.iter_mut().find(|h| h.id == u.id) {
                *existing = u.clone();
            } else {
                harnesses.push(u.clone());
            }
        }
        harnesses
    }

    pub fn harness(&self, id: &str) -> Result<Harness> {
        self.all_harnesses()
            .into_iter()
            .find(|h| h.id == id)
            .with_context(|| format!("no such llm harness: {id}"))
    }

    pub fn prompt(&self, id: &str) -> Result<&Prompt> {
        self.prompts
            .iter()
            .find(|p| p.id == id)
            .with_context(|| format!("no such llm prompt: {id}"))
    }

    /// Resolve the mode a run should use: an explicit prompt pin wins over
    /// both the runtime `requested` override and the global default; the
    /// runtime override wins over the default.
    pub fn effective_mode(&self, prompt: &Prompt, requested: Option<LlmMode>) -> LlmMode {
        prompt.mode.or(requested).unwrap_or(self.mode)
    }

    /// True when a runtime request conflicts with a prompt's pinned mode
    /// (used by UIs to explain why a toggle was ignored).
    pub fn mode_pinned_against(&self, prompt: &Prompt, requested: LlmMode) -> bool {
        prompt.mode.is_some_and(|m| m != requested)
    }

    pub fn effective_copy(&self, prompt: &Prompt) -> bool {
        prompt.copy_result.unwrap_or(self.copy_result)
    }

    pub fn effective_insert(&self, prompt: &Prompt) -> bool {
        prompt.insert_result.unwrap_or(self.insert_result)
    }

    /// Prompts whose `categories` match this entry's category, in config order.
    pub fn prompts_for(&self, entry: &Entry) -> Vec<&Prompt> {
        self.prompts
            .iter()
            .filter(|p| crate::actions::category_matches(&p.categories, &entry.category))
            .collect()
    }
}

/// Resolve a prompt's `file` to an absolute path: absolute and `~` paths as-is
/// (expanded), anything else relative to `~/.config/clipvault/`.
pub fn prompt_path(file: &str) -> Result<PathBuf> {
    if let Some(rest) = file.strip_prefix("~/") {
        return Ok(dirs::home_dir().context("no home dir")?.join(rest));
    }
    let p = PathBuf::from(file);
    if p.is_absolute() {
        return Ok(p);
    }
    Ok(dirs::config_dir()
        .context("no XDG config dir")?
        .join("clipvault")
        .join(p))
}

/// Compose the final prompt. All action placeholders ({content}, {path},
/// {url}, {id}, ...) are substituted; if the template doesn't consume
/// `{content}` itself, the entry content is appended after a separator so
/// plain prompt files need no placeholders.
pub fn compose(template: &str, entry: &Entry) -> String {
    let rendered = crate::actions::render_one(template, entry);
    if template.contains("{content}") {
        rendered
    } else {
        let content = entry.content.clone().unwrap_or_else(|| entry.preview.clone());
        format!("{}\n\n---\n\n{}", rendered.trim_end(), content)
    }
}

pub fn compose_for(prompt: &Prompt, entry: &Entry) -> Result<String> {
    let path = prompt_path(&prompt.file)?;
    let template = std::fs::read_to_string(&path)
        .with_context(|| format!("reading prompt file {}", path.display()))?;
    Ok(compose(&template, entry))
}

/// Run a harness argv with the composed prompt, capturing stdout. Blocks until
/// exit, timeout, or `cancel` is set (checked every 50ms; the child is killed
/// on both). stderr is captured separately and only surfaces in errors.
pub fn run_harness(
    argv: &[String],
    prompt: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<String> {
    let argv_delivery = argv.iter().any(|a| a.contains("{prompt}"));
    let rendered: Vec<String> = if argv_delivery {
        argv.iter().map(|a| a.replace("{prompt}", prompt)).collect()
    } else {
        argv.to_vec()
    };
    let Some((program, rest)) = rendered.split_first() else {
        bail!("llm harness has an empty argv");
    };
    let mut child = Command::new(program)
        .args(rest)
        .stdin(if argv_delivery {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("spawning llm harness {program}"))?;

    // Writer + reader threads: a big prompt can fill the stdin pipe while the
    // child simultaneously fills stdout — draining both from threads avoids
    // the classic pipe deadlock. Dropping stdin after the write closes it.
    if !argv_delivery {
        let mut stdin = child.stdin.take().context("child stdin missing")?;
        let data = prompt.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let mut stdout = child.stdout.take().context("child stdout missing")?;
    let mut stderr = child.stderr.take().context("child stderr missing")?;
    let out_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });

    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().context("waiting on llm harness")? {
            break status;
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("llm run cancelled");
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!("llm harness timed out after {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let out = out_thread.join().unwrap_or_default();
    let err = err_thread.join().unwrap_or_default();
    if !status.success() {
        bail!("llm harness exited with {status}: {}", excerpt(&err));
    }
    Ok(out)
}

/// Render a harness argv for interactive use: substitute `{prompt}` if the
/// template asks for it, otherwise append the composed prompt as the final
/// argument (an interactive session has no stdin to pipe into).
fn interactive_argv(argv: &[String], prompt: &str) -> Vec<String> {
    if argv.iter().any(|a| a.contains("{prompt}")) {
        argv.iter().map(|a| a.replace("{prompt}", prompt)).collect()
    } else {
        let mut v = argv.to_vec();
        v.push(prompt.to_string());
        v
    }
}

/// Start the harness interactively in a new detached tmux session and return
/// the session name. No output capture / routing — the conversation lives in
/// the session. Each argv element is single-quoted before tmux joins them
/// into a shell command, so clipboard content can't break out of the argv.
/// (The prompt does appear in the session's command line, unlike the
/// stdin-delivery capture path.)
pub fn run_in_tmux(harness: &Harness, prompt: &str, entry_id: i64) -> Result<String> {
    let argv = harness.argv_tmux.as_deref().unwrap_or(&harness.argv);
    let rendered = interactive_argv(argv, prompt);
    if rendered.is_empty() {
        bail!("llm harness has an empty argv");
    }
    let name = format!(
        "llm-{}-{}-{}",
        harness.id,
        entry_id,
        crate::db::now() % 86400 // disambiguate re-runs within the day
    );
    let cmdline = rendered
        .iter()
        .map(|a| crate::editing::shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ");
    let status = Command::new("tmux")
        .args(["new-session", "-d", "-s", &name, &cmdline])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("spawning tmux (is it installed?)")?;
    if !status.success() {
        bail!("tmux new-session exited with {status}");
    }
    Ok(name)
}

/// First ~200 chars of stderr for error messages, newlines flattened.
fn excerpt(s: &str) -> String {
    let flat = s.trim().replace('\n', " ");
    if flat.chars().count() <= 200 {
        flat
    } else {
        format!("{}…", flat.chars().take(200).collect::<String>())
    }
}

/// A finished run routed per `[llm]` flags.
pub struct LlmOutcome {
    /// Id of the inserted entry, if `insert_result` and the output was non-empty.
    pub entry_id: Option<i64>,
    pub copied: bool,
    /// Set when the run was handed to a detached tmux session instead of
    /// captured (entry_id/copied are then always None/false).
    pub tmux_session: Option<String>,
}

/// Route harness output on the caller's thread (DB writes stay off worker
/// threads — `rusqlite::Connection` is not `Sync`). Empty output is a no-op.
/// `insert`/`copy` are the effective flags (per-prompt override or `[llm]`
/// default) — resolved by the caller because the prompt isn't in scope here.
pub fn route_result(
    conn: &rusqlite::Connection,
    config: &crate::config::Config,
    output: &str,
    insert: bool,
    copy: bool,
) -> Result<LlmOutcome> {
    let text = output.trim();
    if text.is_empty() {
        return Ok(LlmOutcome {
            entry_id: None,
            copied: false,
            tmux_session: None,
        });
    }
    if text.len() > config.storage.max_text_bytes {
        bail!("llm output exceeds max_text_bytes");
    }
    let entry_id = if insert {
        let entry = crate::db::NewEntry {
            hash: blake3::hash(text.as_bytes()).to_hex().to_string(),
            kind: "text".into(),
            category: crate::categorize::categorize_text(text, None).into(),
            preview: crate::categorize::preview_of(text, 120),
            content: Some(text.to_string()),
            source: "llm".into(),
            ..Default::default()
        };
        let outcome = crate::db::insert_or_merge(conn, &entry, config.capture.dedup_window_secs)?;
        Some(match outcome {
            crate::db::InsertOutcome::Inserted(id)
            | crate::db::InsertOutcome::Merged(id)
            | crate::db::InsertOutcome::Bumped(id) => id,
        })
    } else {
        None
    };
    let copied = if copy {
        crate::copyback::copy_text(text)?;
        true
    } else {
        false
    };
    Ok(LlmOutcome {
        entry_id,
        copied,
        tmux_session: None,
    })
}

/// Compose + run + route in one blocking call — the CLI and IPC path. The TUI
/// splits these steps up instead so it can edit the composed prompt and keep
/// the run off the render thread.
pub fn run_prompt_blocking(
    conn: &rusqlite::Connection,
    config: &crate::config::Config,
    entry: &Entry,
    prompt_id: &str,
    harness_id: Option<&str>,
    mode: Option<LlmMode>,
) -> Result<LlmOutcome> {
    let llm = &config.llm;
    let prompt = llm.prompt(prompt_id)?;
    let harness_id = harness_id
        .or(prompt.harness.as_deref())
        .unwrap_or(&llm.default_harness);
    let harness = llm.harness(harness_id)?;
    let composed = compose_for(prompt, entry)?;
    if llm.effective_mode(prompt, mode) == LlmMode::Tmux {
        let session = run_in_tmux(&harness, &composed, entry.id)?;
        return Ok(LlmOutcome {
            entry_id: None,
            copied: false,
            tmux_session: Some(session),
        });
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let output = run_harness(
        &harness.argv,
        &composed,
        Duration::from_secs(llm.timeout_secs),
        &cancel,
    )?;
    route_result(
        conn,
        config,
        &output,
        llm.effective_insert(prompt),
        llm.effective_copy(prompt),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(category: &str, content: &str) -> Entry {
        Entry {
            id: 7,
            hash: "h".into(),
            kind: "text".into(),
            category: category.into(),
            content: Some(content.into()),
            preview: content.into(),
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
        }
    }

    #[test]
    fn compose_appends_without_placeholder() {
        let e = entry("text", "hello");
        let out = compose("Summarize this.", &e);
        assert_eq!(out, "Summarize this.\n\n---\n\nhello");
    }

    #[test]
    fn compose_substitutes_placeholder() {
        let e = entry("text", "hello");
        let out = compose("Rewrite: {content} (entry {id})", &e);
        assert_eq!(out, "Rewrite: hello (entry 7)");
    }

    #[test]
    fn stdin_harness_round_trips() {
        let cancel = AtomicBool::new(false);
        let out = run_harness(
            &["cat".into()],
            "the composed prompt",
            Duration::from_secs(5),
            &cancel,
        )
        .unwrap();
        assert_eq!(out, "the composed prompt");
    }

    #[test]
    fn argv_harness_substitutes_prompt() {
        let cancel = AtomicBool::new(false);
        let out = run_harness(
            &["echo".into(), "{prompt}".into()],
            "hi there",
            Duration::from_secs(5),
            &cancel,
        )
        .unwrap();
        assert_eq!(out.trim(), "hi there");
    }

    #[test]
    fn failing_harness_reports_stderr() {
        let cancel = AtomicBool::new(false);
        let err = run_harness(
            &["sh".into(), "-c".into(), "echo boom >&2; exit 3".into()],
            "x",
            Duration::from_secs(5),
            &cancel,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("boom"), "{msg}");
    }

    #[test]
    fn timeout_kills_harness() {
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let err = run_harness(
            &["sleep".into(), "10".into()],
            "x",
            Duration::from_millis(200),
            &cancel,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn prompts_filter_by_category() {
        let cfg = LlmConfig {
            prompts: vec![
                Prompt {
                    id: "all".into(),
                    label: "All".into(),
                    file: "p.md".into(),
                    categories: vec![],
                    harness: None,
                    edit_before_send: false,
                    mode: None,
                    copy_result: None,
                    insert_result: None,
                },
                Prompt {
                    id: "code-only".into(),
                    label: "Code".into(),
                    file: "p.md".into(),
                    categories: vec!["code".into()],
                    harness: None,
                    edit_before_send: false,
                    mode: None,
                    copy_result: None,
                    insert_result: None,
                },
            ],
            ..Default::default()
        };
        let e = entry("text", "x");
        let ids: Vec<&str> = cfg.prompts_for(&e).iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["all"]);
    }

    #[test]
    fn interactive_argv_appends_or_substitutes() {
        let appended = interactive_argv(&["claude".into()], "do the thing");
        assert_eq!(appended, vec!["claude", "do the thing"]);
        let substituted = interactive_argv(
            &["opencode".into(), "run".into(), "{prompt}".into()],
            "do the thing",
        );
        assert_eq!(substituted, vec!["opencode", "run", "do the thing"]);
    }

    #[test]
    fn mode_resolution_pin_beats_request_beats_default() {
        let mut cfg = LlmConfig::default();
        let mut p = Prompt {
            id: "x".into(),
            label: "X".into(),
            file: "p.md".into(),
            categories: vec![],
            harness: None,
            edit_before_send: false,
            mode: None,
            copy_result: None,
            insert_result: None,
        };
        // default
        assert_eq!(cfg.effective_mode(&p, None), LlmMode::Capture);
        cfg.mode = LlmMode::Tmux;
        assert_eq!(cfg.effective_mode(&p, None), LlmMode::Tmux);
        // runtime request beats default
        assert_eq!(
            cfg.effective_mode(&p, Some(LlmMode::Capture)),
            LlmMode::Capture
        );
        // prompt pin beats both — a capture-pinned prompt can't go tmux
        p.mode = Some(LlmMode::Capture);
        assert_eq!(
            cfg.effective_mode(&p, Some(LlmMode::Tmux)),
            LlmMode::Capture
        );
        assert!(cfg.mode_pinned_against(&p, LlmMode::Tmux));
        assert!(!cfg.mode_pinned_against(&p, LlmMode::Capture));
    }

    #[test]
    fn user_harness_overrides_builtin() {
        let cfg = LlmConfig {
            harnesses: vec![Harness {
                id: "claude".into(),
                label: None,
                argv: vec!["my-claude".into()],
                argv_tmux: None,
            }],
            ..Default::default()
        };
        assert_eq!(cfg.harness("claude").unwrap().argv, vec!["my-claude"]);
        assert!(cfg.harness("opencode").is_ok()); // builtin still present
        assert!(cfg.harness("nope").is_err());
    }
}
