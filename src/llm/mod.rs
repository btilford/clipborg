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
pub mod api;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum LlmMode {
    /// Run the harness to completion, capture stdout, route the output per
    /// `copy_result` / `insert_result`.
    #[default]
    Capture,
    /// Interactive detached tmux session; no capture, routing flags ignored.
    Tmux,
    /// Exec-replace: the current process becomes the harness (no capture, no
    /// routing). Requires an actual terminal — CLI execs directly; TUI hands
    /// the terminal over after teardown; IPC/`run_prompt_blocking` refuse it.
    Foreground,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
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
    pub providers: Vec<Provider>,
    pub prompts: Vec<Prompt>,
}

/// Which wire protocol a provider speaks. Two kinds cover essentially every
/// endpoint a user will point at: `openai` is the shape Ollama, llama.cpp,
/// vLLM, OpenRouter and Groq already serve, so one kind buys local models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// `POST /v1/messages`, `x-api-key` + `anthropic-version`.
    Anthropic,
    /// `POST /v1/chat/completions`, `Authorization: Bearer`.
    Openai,
}

/// An HTTPS endpoint a prompt can run against, as opposed to a subprocess to
/// spawn. `api_key` is expected to be an `${ENV}` placeholder in config — it is
/// expanded at load, and an unset variable is a hard error there, so a live key
/// never has to be written into a committed file.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub kind: ProviderKind,
    /// Endpoint root. Unset = the kind's default (`https://api.anthropic.com`),
    /// which is what makes the common case three lines of config.
    #[serde(default)]
    pub base_url: Option<String>,
    pub api_key: String,
    /// Model ids the user maintains. clipborg ships no model table of its own: a
    /// baked-in table would be stale within a release, and a wrong id is a clear
    /// 404 from the provider rather than a silent misroute.
    ///
    /// Mutually exclusive with `discover` — a provider either lists its models
    /// or asks the provider for them, and a config that does both is ambiguous
    /// about which one is the truth. Rejected at load, like `api` with `harness`.
    #[serde(default)]
    pub models: Vec<String>,
    /// Ask the provider what it can run (`GET .../models`) instead of listing it
    /// here. The answer is cached per process and refreshed in the background at
    /// startup, so it never sits on the render path — a picker draws from the
    /// cache or, before the first refresh lands, from `model` alone.
    ///
    /// The honest tradeoff: a discovered model can't be checked at load, so a
    /// typo'd `api = "local/qwen"` surfaces as the provider's 404 at run time
    /// rather than as a startup error.
    #[serde(default)]
    pub discover: bool,
    /// Default model for this provider. Unset = the first model it lists, or the
    /// first it discovers.
    #[serde(default)]
    pub model: Option<String>,
    /// Output cap. Required by both wire formats; also the only backstop on a
    /// runaway completion, since an api run has no process to kill.
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
}

fn default_max_tokens() -> u32 {
    4096
}

/// What `discover = true` providers have told us, this process. Not persisted:
/// a cache on disk would need invalidating, and the answer is one cheap GET.
static DISCOVERED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>> =
    std::sync::OnceLock::new();

fn discovered_cache()
-> &'static std::sync::Mutex<std::collections::HashMap<String, Vec<String>>> {
    DISCOVERED.get_or_init(Default::default)
}

impl Provider {
    pub fn base_url(&self) -> &str {
        self.base_url.as_deref().unwrap_or(match self.kind {
            ProviderKind::Anthropic => "https://api.anthropic.com",
            ProviderKind::Openai => "https://api.openai.com/v1",
        })
    }

    /// The models this provider offers *right now*, without going to the network:
    /// the configured list, or whatever a discovery refresh has already cached.
    /// Empty is a real answer — a discover provider nobody has asked yet.
    pub fn known_models(&self) -> Vec<String> {
        if !self.discover {
            return self.models.clone();
        }
        discovered_cache()
            .lock()
            .ok()
            .and_then(|c| c.get(&self.id).cloned())
            .unwrap_or_default()
    }

    /// Ask the provider what it can run and cache the answer. Best-effort by
    /// design: a provider that is down or unreachable must not stop clipborg from
    /// starting, so the caller logs and moves on.
    pub fn refresh_models(&self, timeout: Duration) -> Result<Vec<String>> {
        let models = api::fetch_models(self, timeout)?;
        if let Ok(mut cache) = discovered_cache().lock() {
            cache.insert(self.id.clone(), models.clone());
        }
        Ok(models)
    }

    /// The model a run uses when the prompt named a provider but not a model.
    /// Network-free: a discover provider that has never been refreshed and has no
    /// `model` pinned has no answer to give yet.
    pub fn default_model(&self) -> Result<String> {
        if let Some(m) = &self.model {
            return Ok(m.clone());
        }
        self.known_models().first().cloned().with_context(|| {
            if self.discover {
                format!(
                    "llm provider {} has discovered no models yet and pins no `model`",
                    self.id
                )
            } else {
                format!("llm provider {} has neither `model` nor `models`", self.id)
            }
        })
    }
}

/// A resolved `api = "provider/model"` — the pair a run actually needs, with
/// the provider cloned so the worker thread doesn't borrow the config.
#[derive(Debug, Clone)]
pub struct ApiTarget {
    pub provider: Provider,
    pub model: String,
}

/// Which backend a prompt runs on. Mutually exclusive by construction rather
/// than by convention: a prompt can't be ambiguous about where it runs.
#[derive(Debug, Clone)]
pub enum Backend {
    Harness(Harness),
    Api(ApiTarget),
}

/// One *selectable* backend, for a picker: a harness, or one provider/model
/// pair. Flat rather than a two-level provider/model tree, because every leaf is
/// runnable — the extra level would only add a step to reach the same set. Lives
/// here rather than in the TUI so the terminal and a GUI over IPC offer the same
/// menu from the same source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendRef {
    Harness { id: String, label: String },
    Api { provider: String, model: String },
}

impl BackendRef {
    /// What names this backend to `effective_backend` — a harness id, or the
    /// `provider/model` spec an `api =` would have carried.
    pub fn key(&self) -> String {
        match self {
            BackendRef::Harness { id, .. } => id.clone(),
            BackendRef::Api { provider, model } => format!("{provider}/{model}"),
        }
    }
}

impl LlmConfig {
    /// Every backend a run could be sent to: the harnesses, then each provider's
    /// models. A provider with no `models` list still contributes its default
    /// model — the one thing it is guaranteed to be able to run.
    pub fn backends(&self) -> Vec<BackendRef> {
        let mut out: Vec<BackendRef> = self
            .all_harnesses()
            .into_iter()
            .map(|h| BackendRef::Harness {
                label: h.label.clone().unwrap_or_else(|| h.id.clone()),
                id: h.id,
            })
            .collect();
        for provider in &self.providers {
            // Network-free: whatever the provider lists in config, or whatever a
            // discovery refresh has already cached. A discover provider nobody has
            // reached yet contributes only its pinned `model`, if it has one —
            // which is the honest answer, not an excuse to block the picker on a
            // GET while the user waits for it to open.
            let mut models = provider.known_models();
            if models.is_empty() {
                models.extend(provider.default_model().ok());
            }
            out.extend(models.into_iter().map(|model| BackendRef::Api {
                provider: provider.id.clone(),
                model,
            }));
        }
        out
    }

    /// The key of the backend this prompt would use on its own — what a picker
    /// marks as the default before the user overrides it.
    pub fn default_backend_key(&self, prompt: &Prompt) -> String {
        match self.effective_backend(prompt, None, None) {
            Ok(Backend::Harness(h)) => h.id,
            Ok(Backend::Api(t)) => format!("{}/{}", t.provider.id, t.model),
            Err(_) => String::new(),
        }
    }
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            default_harness: "claude".into(),
            copy_result: true,
            // Auto-insert defaults to off: capture-mode output is shown in the
            // TUI result dialog for the user to review before it lands in the
            // db. `insert_result = true` in config remains the opt-in.
            insert_result: false,
            mode: LlmMode::Capture,
            timeout_secs: 120,
            harnesses: Vec::new(),
            providers: Vec::new(),
            prompts: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Harness {
    pub id: String,
    /// Display name shown in the harness picker; falls back to `id` when unset.
    #[serde(default)]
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

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Prompt {
    pub id: String,
    pub label: String,
    /// Prompt file path: absolute, `~`-prefixed, or relative to
    /// `~/.config/clipborg/`.
    pub file: String,
    /// Entry categories this prompt applies to; empty = all (same semantics
    /// as actions).
    #[serde(default)]
    pub categories: Vec<String>,
    /// Harness override; falls back to `default_harness`.
    #[serde(default)]
    pub harness: Option<String>,
    /// Run this prompt against a provider instead of a harness: `"anthropic"`
    /// (that provider's default model) or `"anthropic/claude-haiku-4-5"`.
    /// Mutually exclusive with `harness` and with `mode` — `capture`/`tmux`/
    /// `foreground` are all statements about a subprocess, and an api prompt
    /// has none. Both are rejected at load rather than at run.
    #[serde(default)]
    pub api: Option<String>,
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

    /// Resolve the harness a run should use: explicit override > prompt's
    /// configured harness > `default_harness`.
    pub fn effective_harness(&self, prompt: &Prompt, override_id: Option<&str>) -> Result<Harness> {
        let id = override_id
            .or(prompt.harness.as_deref())
            .unwrap_or(&self.default_harness);
        self.harness(id)
    }

    pub fn provider(&self, id: &str) -> Result<&Provider> {
        self.providers
            .iter()
            .find(|p| p.id == id)
            .with_context(|| format!("no such llm provider: {id}"))
    }

    /// Resolve an `api` spec — `"provider"` or `"provider/model"` — to the
    /// provider and the model to send.
    ///
    /// May go to the network, but only in the one case that has no other answer:
    /// a `discover` provider naming no model, on a run before any refresh has
    /// landed. Everything else resolves from config or the cache.
    pub fn api_target(&self, spec: &str) -> Result<ApiTarget> {
        let (id, model) = match spec.split_once('/') {
            Some((id, model)) => (id, Some(model)),
            None => (spec, None),
        };
        let provider = self.provider(id)?;
        let model = match model {
            Some(m) => {
                // A configured list is a closed set — a model that isn't in it is
                // a typo, and saying so beats a 404. A discovered list is not: it
                // can be stale or not yet fetched, so let the provider be the one
                // to reject an id it doesn't have.
                let known = provider.known_models();
                if !provider.discover && !known.is_empty() && !known.iter().any(|k| k == m) {
                    bail!("llm provider {id} does not list model {m}");
                }
                m.to_string()
            }
            None => match provider.default_model() {
                Ok(m) => m,
                Err(e) if provider.discover => {
                    // Nothing cached and no pin: this is the run that has to ask.
                    provider
                        .refresh_models(Duration::from_secs(self.timeout_secs))
                        .with_context(|| format!("llm provider {id}: asking which models it has"))?;
                    provider.default_model().map_err(|_| e)?
                }
                Err(e) => return Err(e),
            },
        };
        Ok(ApiTarget {
            provider: provider.clone(),
            model,
        })
    }

    /// What `validate` can say about an `api` spec without a network round trip:
    /// the provider exists, and — for a provider that lists its own models — the
    /// spec names one it has. A discovered model can't be checked here, which is
    /// the price of `discover = true`: that typo waits for the run.
    fn check_api_spec(&self, spec: &str) -> Result<()> {
        let (id, model) = match spec.split_once('/') {
            Some((id, model)) => (id, Some(model)),
            None => (spec, None),
        };
        let provider = self.provider(id)?;
        if provider.discover {
            return Ok(());
        }
        match model {
            Some(m) if !provider.models.iter().any(|k| k == m) => {
                bail!("llm provider {id} does not list model {m}")
            }
            Some(_) => Ok(()),
            None => provider.default_model().map(|_| ()),
        }
    }

    /// Ask every `discover` provider what it can run. Best-effort and off the
    /// hot path: called on a background thread at startup, so a provider that is
    /// down delays nothing and fails nothing — it just contributes no rows to the
    /// picker until it answers.
    pub fn refresh_discovered(&self) {
        let timeout = Duration::from_secs(self.timeout_secs);
        for provider in self.providers.iter().filter(|p| p.discover) {
            match provider.refresh_models(timeout) {
                // The provider id and the count, never a key and never a model
                // list the user didn't ask to see.
                Ok(models) => tracing::debug!(
                    provider = provider.id,
                    models = models.len(),
                    "llm: discovered models"
                ),
                Err(e) => tracing::warn!(
                    provider = provider.id,
                    error = format!("{e:#}"),
                    "llm: model discovery failed"
                ),
            }
        }
    }

    /// Resolve the backend a run should use. An explicit runtime override wins
    /// over the prompt's own choice, which wins over `default_harness`.
    pub fn effective_backend(
        &self,
        prompt: &Prompt,
        harness_id: Option<&str>,
        api_spec: Option<&str>,
    ) -> Result<Backend> {
        if let Some(spec) = api_spec {
            return Ok(Backend::Api(self.api_target(spec)?));
        }
        if let Some(id) = harness_id {
            return Ok(Backend::Harness(self.harness(id)?));
        }
        if let Some(spec) = &prompt.api {
            return Ok(Backend::Api(self.api_target(spec)?));
        }
        Ok(Backend::Harness(self.effective_harness(prompt, None)?))
    }

    /// Everything about `[llm]` that serde can't express, checked once at load
    /// so a broken reference surfaces on startup rather than on the keypress
    /// that would have used it.
    pub fn validate(&self) -> Result<()> {
        for (i, p) in self.providers.iter().enumerate() {
            if self.providers[..i].iter().any(|q| q.id == p.id) {
                bail!("duplicate llm provider id: {}", p.id);
            }
            if p.api_key.is_empty() {
                bail!("llm provider {} has an empty api_key", p.id);
            }
            if p.discover && !p.models.is_empty() {
                bail!(
                    "llm provider {} sets both `models` and `discover`; it either lists its \
                     models or asks the provider for them",
                    p.id
                );
            }
            // A discover provider legitimately knows nothing yet — its models
            // arrive from the network, and config load must not go there.
            if !p.discover {
                p.default_model()?;
            }
        }
        for prompt in &self.prompts {
            let Some(spec) = &prompt.api else { continue };
            if prompt.harness.is_some() {
                bail!(
                    "llm prompt {} sets both `api` and `harness`; a prompt runs on one backend",
                    prompt.id
                );
            }
            if prompt.mode.is_some() {
                bail!(
                    "llm prompt {} sets both `api` and `mode`; mode is harness-only",
                    prompt.id
                );
            }
            self.check_api_spec(spec)
                .with_context(|| format!("llm prompt {}", prompt.id))?;
        }
        Ok(())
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
/// (expanded), anything else relative to `~/.config/clipborg/`.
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
        .join("clipborg")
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
        let content = entry
            .content
            .clone()
            .unwrap_or_else(|| entry.preview.clone());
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

/// Run a capture-mode harness on a worker thread, shaped as the same `Delta`
/// stream an api run produces. A harness has exactly one thing to say and says
/// it at the end, so this stream is one `Text` and then `Done` — the point is
/// not to fake streaming but to give the UI a single kind of thing to poll.
pub fn run_harness_streaming(
    harness: Harness,
    prompt: String,
    timeout: Duration,
    cancel: Arc<AtomicBool>,
) -> std::sync::mpsc::Receiver<api::Delta> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = match run_harness(&harness.argv, &prompt, timeout, &cancel) {
            Ok(output) => tx
                .send(api::Delta::Text(output))
                .and_then(|()| tx.send(api::Delta::Done)),
            Err(e) => tx.send(api::Delta::Error(format!("{e:#}"))),
        };
    });
    rx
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

/// Render the argv for a foreground (exec-replace) run: same interactive
/// rendering as tmux mode, since both hand a live terminal to the harness.
pub fn foreground_argv(harness: &Harness, prompt: &str) -> Vec<String> {
    let argv = harness.argv_tmux.as_deref().unwrap_or(&harness.argv);
    interactive_argv(argv, prompt)
}

/// Sanitize a string for use in a tmux session name: tmux forbids `.` and
/// `:`, and a user-supplied harness id shouldn't be trusted to avoid them.
fn sanitize_session_part(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Start the harness interactively in a new detached tmux session and return
/// the session name. No output capture / routing — the conversation lives in
/// the session. Each argv element is single-quoted before tmux joins them
/// into a shell command, so clipboard content can't break out of the argv.
/// (The prompt does appear in the session's command line, unlike the
/// stdin-delivery capture path.)
///
/// Launch is two-step: `new-session` with the default shell (survives the
/// harness failing to start), then `send-keys` to actually run the harness.
/// A one-shot `new-session -d -s name <cmd>` returns 0 and destroys the
/// session immediately if `<cmd>` fails to spawn (e.g. not on PATH) or exits
/// fast — `tmux ls` then shows nothing and the failure is invisible.
pub fn run_in_tmux(harness: &Harness, prompt: &str, entry_id: i64) -> Result<String> {
    let argv = harness.argv_tmux.as_deref().unwrap_or(&harness.argv);
    let rendered = interactive_argv(argv, prompt);
    if rendered.is_empty() {
        bail!("llm harness has an empty argv");
    }
    let cmdline = rendered
        .iter()
        .map(|a| crate::editing::shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ");

    let base_name = format!(
        "llm-{}-{}-{}",
        sanitize_session_part(&harness.id),
        entry_id,
        crate::db::now()
    );
    let mut name = base_name.clone();
    let mut attempt = 1;
    loop {
        let new_session = Command::new("tmux")
            .args(["new-session", "-d", "-s", &name])
            .env_remove("TMUX")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .context("spawning tmux (is it installed?)")?;
        if new_session.status.success() {
            break;
        }
        let stderr = String::from_utf8_lossy(&new_session.stderr);
        if stderr.contains("duplicate session") && attempt < 5 {
            attempt += 1;
            name = format!("{base_name}-{attempt}");
            continue;
        }
        bail!(
            "tmux new-session exited with {}: {}",
            new_session.status,
            excerpt(&stderr)
        );
    }

    let send_keys = Command::new("tmux")
        .args(["send-keys", "-t", &name, &cmdline, "Enter"])
        .env_remove("TMUX")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .context("spawning tmux send-keys")?;
    if !send_keys.status.success() {
        bail!(
            "tmux send-keys exited with {}: {}",
            send_keys.status,
            excerpt(&String::from_utf8_lossy(&send_keys.stderr))
        );
    }

    let has_session = Command::new("tmux")
        .args(["has-session", "-t", &name])
        .env_remove("TMUX")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("checking tmux session")?;
    if !has_session.success() {
        bail!("tmux session {name} disappeared right after creation");
    }

    Ok(name)
}

/// First ~200 chars of stderr (or an api error body) for error messages,
/// newlines flattened.
pub(crate) fn excerpt(s: &str) -> String {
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
    /// The trimmed harness output for capture runs. Carried on the outcome so a
    /// client can display it without a db round-trip — `insert_result` defaults
    /// to false, so there is usually no entry to fetch.
    pub output: Option<String>,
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
            output: None,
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
        output: Some(text.to_string()),
    })
}

/// Collect a streamed completion into the one string a non-streaming caller
/// wants. An `Error` delta fails the run rather than returning a half answer.
fn drain(rx: std::sync::mpsc::Receiver<api::Delta>) -> Result<String> {
    let mut buf = String::new();
    for delta in rx {
        match delta {
            api::Delta::Text(text) => buf.push_str(&text),
            api::Delta::Done => break,
            api::Delta::Error(msg) => bail!("llm api error: {msg}"),
        }
    }
    Ok(buf)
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
    let composed = compose_for(prompt, entry)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let timeout = Duration::from_secs(llm.timeout_secs);

    let output = match llm.effective_backend(prompt, harness_id, None)? {
        // An api run is a stream even when the caller can't show one: the
        // blocking path just collects it. Routing below is then identical to a
        // capture-mode harness, which is what keeps `copy_result` /
        // `insert_result` and the "nothing reaches the db unless you ask for
        // it" rule true for both backends without new code.
        Backend::Api(target) => {
            drain(api::run_prompt_streaming(target, composed, timeout, cancel))?
        }
        Backend::Harness(harness) => match llm.effective_mode(prompt, mode) {
            LlmMode::Tmux => {
                let session = run_in_tmux(&harness, &composed, entry.id)?;
                return Ok(LlmOutcome {
                    entry_id: None,
                    copied: false,
                    tmux_session: Some(session),
                    output: None,
                });
            }
            LlmMode::Foreground => bail!("foreground mode requires a terminal"),
            LlmMode::Capture => run_harness(&harness.argv, &composed, timeout, &cancel)?,
        },
    };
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
                    api: None,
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
                    api: None,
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
            api: None,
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
    fn sanitize_session_part_strips_forbidden_chars() {
        assert_eq!(sanitize_session_part("my.harness:id"), "my-harness-id");
        assert_eq!(sanitize_session_part("claude"), "claude");
    }

    #[test]
    fn tmux_session_survives_failing_harness() {
        if Command::new("tmux").arg("-V").output().is_err() {
            return; // tmux not installed; skip like the other process tests
        }
        let harness = Harness {
            id: "test-fail".into(),
            label: None,
            argv: vec!["definitely-missing-cmd-xyz".into()],
            argv_tmux: None,
        };
        let name = run_in_tmux(&harness, "prompt", 999999).unwrap();
        let has = Command::new("tmux")
            .args(["has-session", "-t", &name])
            .status()
            .unwrap();
        assert!(has.success(), "session should survive a failing harness");
        let _ = Command::new("tmux")
            .args(["kill-session", "-t", &name])
            .status();
    }

    fn prompt_with(harness: Option<&str>) -> Prompt {
        Prompt {
            id: "x".into(),
            label: "X".into(),
            file: "p.md".into(),
            categories: vec![],
            harness: harness.map(String::from),
            api: None,
            edit_before_send: false,
            mode: None,
            copy_result: None,
            insert_result: None,
        }
    }

    #[test]
    fn effective_harness_precedence() {
        let cfg = LlmConfig::default();
        // no override, no prompt harness -> default_harness
        let p = prompt_with(None);
        assert_eq!(cfg.effective_harness(&p, None).unwrap().id, "claude");
        // prompt harness beats default
        let p = prompt_with(Some("opencode"));
        assert_eq!(cfg.effective_harness(&p, None).unwrap().id, "opencode");
        // explicit override beats prompt harness
        assert_eq!(
            cfg.effective_harness(&p, Some("claude")).unwrap().id,
            "claude"
        );
        // unknown id errors
        assert!(cfg.effective_harness(&p, Some("nope")).is_err());
    }

    #[test]
    fn effective_copy_insert_prompt_override_beats_default() {
        let cfg = LlmConfig::default(); // copy_result: true, insert_result: false
        let mut p = prompt_with(None);
        assert!(cfg.effective_copy(&p));
        assert!(!cfg.effective_insert(&p));
        p.copy_result = Some(false);
        p.insert_result = Some(true);
        assert!(!cfg.effective_copy(&p));
        assert!(cfg.effective_insert(&p));
    }

    #[test]
    fn insert_result_defaults_to_false() {
        assert!(!LlmConfig::default().insert_result);
    }

    fn provider(id: &str) -> Provider {
        Provider {
            id: id.into(),
            kind: ProviderKind::Anthropic,
            base_url: None,
            api_key: "sk-test".into(),
            discover: false,
            models: vec!["claude-opus-4-8".into(), "claude-haiku-4-5".into()],
            model: None,
            max_tokens: 4096,
        }
    }

    fn api_prompt(spec: &str) -> Prompt {
        Prompt {
            api: Some(spec.into()),
            ..prompt_with(None)
        }
    }

    #[test]
    fn api_target_defaults_to_the_providers_first_model() {
        let cfg = LlmConfig {
            providers: vec![provider("anthropic")],
            ..Default::default()
        };
        let t = cfg.api_target("anthropic").unwrap();
        assert_eq!(t.model, "claude-opus-4-8");
        // An explicit model wins, and must be one the provider lists.
        let t = cfg.api_target("anthropic/claude-haiku-4-5").unwrap();
        assert_eq!(t.model, "claude-haiku-4-5");
        assert!(cfg.api_target("anthropic/gpt-4").is_err());
        assert!(cfg.api_target("nope").is_err());
    }

    #[test]
    fn api_prompt_resolves_to_the_api_backend() {
        let cfg = LlmConfig {
            providers: vec![provider("anthropic")],
            prompts: vec![api_prompt("anthropic")],
            ..Default::default()
        };
        let p = &cfg.prompts[0];
        assert!(matches!(
            cfg.effective_backend(p, None, None).unwrap(),
            Backend::Api(_)
        ));
        // A runtime override picks the backend for one run without touching config.
        assert!(matches!(
            cfg.effective_backend(p, Some("claude"), None).unwrap(),
            Backend::Harness(_)
        ));
        // A harness prompt still resolves to a harness.
        assert!(matches!(
            cfg.effective_backend(&prompt_with(None), None, None)
                .unwrap(),
            Backend::Harness(_)
        ));
    }

    #[test]
    fn validate_rejects_an_ambiguous_prompt() {
        let both = LlmConfig {
            providers: vec![provider("anthropic")],
            prompts: vec![Prompt {
                harness: Some("claude".into()),
                ..api_prompt("anthropic")
            }],
            ..Default::default()
        };
        assert!(both.validate().unwrap_err().to_string().contains("harness"));

        let moded = LlmConfig {
            providers: vec![provider("anthropic")],
            prompts: vec![Prompt {
                mode: Some(LlmMode::Tmux),
                ..api_prompt("anthropic")
            }],
            ..Default::default()
        };
        assert!(moded.validate().unwrap_err().to_string().contains("mode"));
    }

    #[test]
    fn validate_rejects_a_dangling_provider_reference() {
        let cfg = LlmConfig {
            providers: vec![provider("anthropic")],
            prompts: vec![api_prompt("local")],
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn validate_rejects_a_provider_that_both_lists_and_discovers() {
        let cfg = LlmConfig {
            providers: vec![Provider {
                discover: true,
                ..provider("local")
            }],
            ..Default::default()
        };
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("discover"), "{err}");
    }

    /// A discover provider knows nothing at load — its models come from the
    /// network, and config load must not go there. So it validates with no
    /// models, and an unverifiable model in a spec is accepted rather than
    /// guessed at.
    #[test]
    fn a_discover_provider_validates_before_it_has_asked() {
        let cfg = LlmConfig {
            providers: vec![Provider {
                discover: true,
                models: vec![],
                model: None,
                ..provider("local")
            }],
            prompts: vec![api_prompt("local/whatever-it-turns-out-to-have")],
            ..Default::default()
        };
        cfg.validate().unwrap();
    }

    /// The flip side: a provider that lists its own models has a closed set, so a
    /// model outside it is a typo and load is where to say so.
    #[test]
    fn a_listed_provider_still_rejects_an_unlisted_model() {
        let cfg = LlmConfig {
            providers: vec![provider("anthropic")],
            prompts: vec![api_prompt("anthropic/gpt-4")],
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
    }

    /// Before a refresh lands, a discover provider contributes only what it can
    /// answer for: a pinned `model`, or nothing at all. It never blocks the
    /// picker on a network call.
    #[test]
    fn backends_of_an_unrefreshed_discover_provider() {
        let pinned = LlmConfig {
            providers: vec![Provider {
                discover: true,
                models: vec![],
                model: Some("qwen2.5-coder".into()),
                ..provider("local")
            }],
            ..Default::default()
        };
        let api: Vec<String> = pinned
            .backends()
            .iter()
            .filter(|b| matches!(b, BackendRef::Api { .. }))
            .map(|b| b.key())
            .collect();
        assert_eq!(api, vec!["local/qwen2.5-coder"]);

        let bare = LlmConfig {
            providers: vec![Provider {
                discover: true,
                models: vec![],
                model: None,
                ..provider("local")
            }],
            ..Default::default()
        };
        assert!(
            !bare
                .backends()
                .iter()
                .any(|b| matches!(b, BackendRef::Api { .. }))
        );
    }

    #[test]
    fn validate_rejects_duplicate_provider_ids() {
        let cfg = LlmConfig {
            providers: vec![provider("anthropic"), provider("anthropic")],
            ..Default::default()
        };
        assert!(
            cfg.validate()
                .unwrap_err()
                .to_string()
                .contains("duplicate")
        );
    }

    #[test]
    fn a_config_without_providers_still_validates() {
        assert!(LlmConfig::default().validate().is_ok());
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
