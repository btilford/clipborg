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
    /// Which of this section's capabilities are switched on. Not a `[llm]` key — it is
    /// `[features.llm]`, copied in by `Config::load_layered` after both are deserialized.
    ///
    /// Carried *here*, rather than passed to each method, because every gate belongs at the
    /// one place that resolves the thing being gated: `backends()` must not offer a disabled
    /// backend, `effective_mode()` must not return a disabled mode. Threading a `&Features`
    /// through the TUI's `App`, the IPC handlers and the CLI would put the same decision in
    /// fifteen call sites and rely on all fifteen remembering it.
    ///
    /// Defaults to all-on, so an `LlmConfig` built directly (tests) behaves as it always did.
    #[serde(skip)]
    pub features: crate::config::LlmFeatures,
    /// The most a harness may print before the run is failed: `[storage] max_text_bytes`,
    /// copied in by `Config::load_layered` like `features`.
    #[serde(skip)]
    pub max_output_bytes: usize,
    /// Harness used when a prompt doesn't name one. Unset = the first configured harness.
    pub default_harness: Option<String>,
    /// Copy the harness output back to the clipboard (capture mode).
    pub copy_result: bool,
    /// Insert the harness output as a new entry, source = "llm" (capture mode).
    pub insert_result: bool,
    /// Default execution mode. Per-prompt `mode` pins a prompt regardless of
    /// this default.
    pub mode: LlmMode,
    /// A harness is killed after this long. An api run fails once the provider
    /// has been silent this long (connecting, or between two reads of the
    /// stream) — not after this long in total; see `api_total_timeout_secs`.
    pub timeout_secs: u64,
    /// The cap on a whole api run, however steadily it streams. Separate from
    /// `timeout_secs` so a slow local model can finish a long answer.
    pub api_total_timeout_secs: u64,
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
/// spawn. `api_key` is expected to be an `${ENV}` placeholder in config, expanded
/// at load, so a live key never has to be written into a committed file. An unset
/// variable expands to empty with a warning; `Provider::key` rejects that at use.
///
/// The key is kept out of `Debug` (shown as `***`) and never serialized, so the
/// first `debug!(?target)` or config dump can't leak it.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub kind: ProviderKind,
    /// Endpoint root. Unset = the kind's default (`https://api.anthropic.com`),
    /// which is what makes the common case three lines of config.
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(skip_serializing)]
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

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Destructured so a new field can't be added without deciding how it shows.
        let Provider {
            id,
            kind,
            base_url,
            api_key,
            models,
            discover,
            model,
            max_tokens,
        } = self;
        f.debug_struct("Provider")
            .field("id", id)
            .field("kind", kind)
            .field("base_url", base_url)
            .field("api_key", &if api_key.is_empty() { "" } else { "***" })
            .field("models", models)
            .field("discover", discover)
            .field("model", model)
            .field("max_tokens", max_tokens)
            .finish()
    }
}

fn default_max_tokens() -> u32 {
    4096
}

/// What `discover = true` providers have told us, this process. Not persisted:
/// a cache on disk would need invalidating, and the answer is one cheap GET.
static DISCOVERED: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>,
> = std::sync::OnceLock::new();

fn discovered_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, Vec<String>>> {
    DISCOVERED.get_or_init(Default::default)
}

impl Provider {
    pub fn base_url(&self) -> &str {
        self.base_url.as_deref().unwrap_or(match self.kind {
            ProviderKind::Anthropic => "https://api.anthropic.com",
            ProviderKind::Openai => "https://api.openai.com/v1",
        })
    }

    /// The key to send, or an error naming this provider when it is empty.
    ///
    /// Checked here, at the point of use, rather than at config load: an unset `${VAR}`
    /// expands to an empty string (with a warning) so that every subcommand — the daemon
    /// above all, which never calls an LLM — still starts. Only an actual request needs
    /// the key, and it must fail with the provider named, not with an anonymous 401.
    pub fn key(&self) -> Result<&str> {
        if self.api_key.is_empty() {
            bail!(
                "llm provider {} has an empty api_key (set the environment variable it \
                 references, or write the key in a local config)",
                self.id
            );
        }
        Ok(&self.api_key)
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

/// Where a backend sends the clip. Shown next to every prompt and backend so nobody sends
/// a clip somewhere without seeing where, and the input to [`send_needs_confirm`]. The
/// type is shared with the GUIs; the daemon never produces `Unknown`.
pub use clipborg_ipc::Locality;

/// An api endpoint's locality, from its URL's host. Anything that doesn't parse as a
/// loopback host is remote: a wrong "remote" costs one confirm, a wrong "local" could
/// cost a leaked credential.
pub fn locality_of_url(url: &str) -> Locality {
    if url_host_is_loopback(url) {
        Locality::Local
    } else {
        Locality::Remote
    }
}

/// True when `url`'s host is `localhost` or a loopback address (`127.0.0.0/8`, `::1`, or // ip-gate-allow
/// an IPv4-mapped loopback). A hand-rolled split rather than a URL crate: only the host is
/// needed, and every unparseable shape falls through to `false` (remote).
fn url_host_is_loopback(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    // `\` ends the authority too: WHATWG URL parsers (and so most HTTP clients) treat it
    // as `/`, so `http://evil.com\@127.0.0.1` goes to evil.com, not loopback.
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    // userinfo never contains an unescaped `@`, so the last one ends it.
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(v6) = hostport.strip_prefix('[') {
        match v6.split_once(']') {
            Some((h, _)) => h,
            None => return false,
        }
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    let host = host.trim_end_matches('.');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(a)) => a.is_loopback(),
        Ok(std::net::IpAddr::V6(a)) => {
            a.is_loopback() || a.to_ipv4_mapped().is_some_and(|m| m.is_loopback())
        }
        Err(_) => false,
    }
}

/// Whether sending a clip to a backend of `locality` needs a `y` first: the clip looks
/// like a credential (`secret` is the matched rule, from [`crate::insert::secret_rule`])
/// and the backend isn't provably local. A harness asks too — it may well forward the
/// clip to a remote API.
pub fn send_needs_confirm(locality: Locality, secret: Option<&str>) -> bool {
    secret.is_some() && locality.needs_secret_confirm()
}

/// What a picker shows about a backend: where a run goes (`provider/model`, or
/// `harness <name>`) and whether that is local.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendCue {
    pub target: String,
    pub locality: Locality,
}

impl BackendCue {
    /// `provider/model · remote`, `provider/model · local`, or `harness <name>` — a
    /// harness's marker is already the word "harness".
    pub fn text(&self) -> String {
        clipborg_ipc::cue_text(Some(&self.target), Some(self.locality.as_str()))
            .unwrap_or_else(|| self.target.clone())
    }

    /// A harness's cue: [`clipborg_ipc::harness_target`], with no locality word after it.
    fn harness(label: &str) -> Self {
        BackendCue {
            target: clipborg_ipc::harness_target(label),
            locality: Locality::Harness,
        }
    }
}

impl Backend {
    pub fn cue(&self) -> BackendCue {
        match self {
            Backend::Harness(h) => BackendCue::harness(h.label.as_deref().unwrap_or(&h.id)),
            Backend::Api(t) => BackendCue {
                target: format!("{}/{}", t.provider.id, t.model),
                locality: locality_of_url(t.provider.base_url()),
            },
        }
    }
}

impl LlmConfig {
    /// Where this prompt runs with no override, for its picker row. `None` when it can't
    /// run at all (the row is greyed with a reason instead).
    pub fn prompt_cue(&self, prompt: &Prompt) -> Option<BackendCue> {
        self.effective_backend(prompt, None, None)
            .ok()
            .map(|b| b.cue())
    }

    /// The cue for one backend-picker row. An api row whose provider has gone missing is
    /// remote: unknown is never local.
    pub fn backend_ref_cue(&self, b: &BackendRef) -> BackendCue {
        match b {
            BackendRef::Harness { label, .. } => BackendCue::harness(label),
            BackendRef::Api { provider, model } => BackendCue {
                target: format!("{provider}/{model}"),
                locality: self
                    .provider(provider)
                    .map_or(Locality::Remote, |p| locality_of_url(p.base_url())),
            },
        }
    }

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
        for provider in self.all_providers() {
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
            features: crate::config::LlmFeatures::default(),
            max_output_bytes: 1024 * 1024,
            // No vendor default. clipborg ships no harness list: which CLIs exist, and what
            // they're called, is exactly the kind of knowledge that is stale a release later.
            // `clipborg init` probes `$PATH` and *writes* the harnesses it finds into config,
            // where they are visible and deletable.
            default_harness: None,
            copy_result: true,
            // Auto-insert defaults to off: capture-mode output is shown in the
            // TUI result dialog for the user to review before it lands in the
            // db. `insert_result = true` in config remains the opt-in.
            insert_result: false,
            mode: LlmMode::Capture,
            timeout_secs: 120,
            api_total_timeout_secs: 900,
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

impl LlmConfig {
    /// The harnesses this config declares — nothing more. There is deliberately no builtin
    /// table to merge over: a harness clipborg didn't ship can't be shadowed by one it did,
    /// and deleting a `[[llm.harnesses]]` block actually removes the harness.
    ///
    /// Empty when harnesses are switched off, so no caller can offer one.
    pub fn all_harnesses(&self) -> Vec<Harness> {
        if !self.features.enabled || !self.features.harnesses {
            return Vec::new();
        }
        self.harnesses.clone()
    }

    pub fn harness(&self, id: &str) -> Result<Harness> {
        self.all_harnesses()
            .into_iter()
            .find(|h| h.id == id)
            .with_context(|| format!("no such llm harness: {id}"))
    }

    /// The providers this config declares, or none when the api backend is off.
    pub fn all_providers(&self) -> &[Provider] {
        if !self.features.enabled || !self.features.api {
            return &[];
        }
        &self.providers
    }

    pub fn prompt(&self, id: &str) -> Result<&Prompt> {
        self.prompts
            .iter()
            .find(|p| p.id == id)
            .with_context(|| format!("no such llm prompt: {id}"))
    }

    /// Whether a mode may be used at all. `Capture` is not switchable: it is what a run
    /// degrades *to*, so there has to be one mode that is always there.
    pub fn mode_enabled(&self, mode: LlmMode) -> bool {
        match mode {
            LlmMode::Capture => true,
            LlmMode::Tmux => self.features.tmux,
            LlmMode::Foreground => self.features.foreground,
        }
    }

    /// Resolve the mode a run should use: an explicit prompt pin wins over
    /// both the runtime `requested` override and the global default; the
    /// runtime override wins over the default.
    ///
    /// A mode that has been switched off degrades to `Capture` rather than failing the run —
    /// disabling is subtractive, and a base config that pins a prompt to `tmux` must still
    /// work on the machine whose local layer turned tmux off.
    pub fn effective_mode(&self, prompt: &Prompt, requested: Option<LlmMode>) -> LlmMode {
        let mode = prompt.mode.or(requested).unwrap_or(self.mode);
        if self.mode_enabled(mode) {
            mode
        } else {
            LlmMode::Capture
        }
    }

    /// Whether the composed prompt should be opened in `$EDITOR` first: the prompt asks for
    /// it *and* the feature is on.
    pub fn effective_edit_before_send(&self, prompt: &Prompt) -> bool {
        prompt.edit_before_send && self.features.edit_before_send
    }

    /// True when a runtime request conflicts with a prompt's pinned mode
    /// (used by UIs to explain why a toggle was ignored).
    pub fn mode_pinned_against(&self, prompt: &Prompt, requested: LlmMode) -> bool {
        prompt.mode.is_some_and(|m| m != requested)
    }

    /// Resolve the harness a run should use: explicit override > prompt's configured harness >
    /// `default_harness` > the first harness configured.
    ///
    /// Falling back to "the first one" rather than to a baked-in id is what lets
    /// `default_harness` go unset: with one harness configured there is nothing to choose
    /// between, and making the user name it twice buys nothing.
    pub fn effective_harness(&self, prompt: &Prompt, override_id: Option<&str>) -> Result<Harness> {
        match override_id
            .or(prompt.harness.as_deref())
            .or(self.default_harness.as_deref())
        {
            Some(id) => self.harness(id),
            None => self
                .all_harnesses()
                .into_iter()
                .next()
                .context("no llm harness is configured (run `clipborg init` to detect them)"),
        }
    }

    pub fn provider(&self, id: &str) -> Result<&Provider> {
        self.all_providers()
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
        // Before anything else, and before the discovery round trip below: with no key,
        // nothing this target could do would succeed.
        provider.key()?;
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
                        .with_context(|| {
                            format!("llm provider {id}: asking which models it has")
                        })?;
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
        for provider in self.all_providers().iter().filter(|p| p.discover) {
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

    /// Why running this prompt on its *own configured* backend would fail right now, as a
    /// user-facing sentence with the fix in it. `None` when it can run. This is the direct-run
    /// counterpart to the greying `prompts_for` does for a menu: a caller that resolves a named
    /// prompt (the CLI, IPC) gets the same explanation instead of a raw "no such provider".
    ///
    /// Only the prompt's own backend is judged — a per-run override (`--harness`/`--api`) picks
    /// a different one, so `effective_backend` skips this check when an override is present.
    pub fn prompt_run_blocker(&self, prompt: &Prompt) -> Option<String> {
        match &prompt.api {
            Some(spec) => {
                if !self.features.api {
                    return Some(
                        "the llm api backend is disabled ([features.llm] api = false)".into(),
                    );
                }
                let id = spec.split_once('/').map(|(id, _)| id).unwrap_or(spec);
                (!self.providers.iter().any(|p| p.id == id)).then(|| {
                    Unavailable::NoProvider {
                        provider: id.into(),
                    }
                    .reason()
                })
            }
            None => {
                if !self.features.harnesses {
                    return Some(
                        "the llm harness backend is disabled ([features.llm] harnesses = false)"
                            .into(),
                    );
                }
                self.harnesses
                    .is_empty()
                    .then(|| Unavailable::NoHarness.reason())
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
        // With no override the prompt runs on the backend it configures — so if that backend
        // is missing, fail with the same reason the menu would have greyed it with, rather
        // than the cryptic downstream "no such llm provider". An override skips this: the whole
        // point of `--harness`/`--api` is to run somewhere the prompt didn't configure.
        if harness_id.is_none()
            && api_spec.is_none()
            && let Some(reason) = self.prompt_run_blocker(prompt)
        {
            bail!("{reason}");
        }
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
    ///
    /// Checks are skipped for whatever is switched off. This is the "subtractive, not an
    /// error" rule at its load-bearing point: a committed base config can name providers and
    /// api prompts for every machine, and the laptop whose local layer sets
    /// `[features.llm] api = false` still loads it — the api config is ignored, not rejected.
    /// Validating it anyway would cap the shared base at the least-capable machine.
    pub fn validate(&self) -> Result<()> {
        if !self.features.enabled {
            return Ok(());
        }
        let providers = self.all_providers();
        for (i, p) in providers.iter().enumerate() {
            if providers[..i].iter().any(|q| q.id == p.id) {
                bail!("duplicate llm provider id: {}", p.id);
            }
            // An empty `api_key` is deliberately *not* checked here — see `Provider::key`.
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
            // The two checks above are about the prompt contradicting *itself*, so they hold
            // whatever is switched on. This one resolves the spec against the providers, and
            // with the api backend off there are none to resolve against — the prompt is
            // simply not offered. Checking anyway would turn "this machine has no API keys"
            // into a startup failure.
            if self.features.api {
                self.check_api_spec(spec)
                    .with_context(|| format!("llm prompt {}", prompt.id))?;
            }
        }
        Ok(())
    }

    /// The timeouts an api run streams under. `total` never drops below `idle`,
    /// so a config that only raises `timeout_secs` isn't silently capped lower.
    pub fn api_timeouts(&self) -> api::Timeouts {
        let idle = Duration::from_secs(self.timeout_secs);
        api::Timeouts {
            idle,
            total: Duration::from_secs(self.api_total_timeout_secs).max(idle),
        }
    }

    pub fn effective_copy(&self, prompt: &Prompt) -> bool {
        prompt.copy_result.unwrap_or(self.copy_result)
    }

    pub fn effective_insert(&self, prompt: &Prompt) -> bool {
        prompt.insert_result.unwrap_or(self.insert_result)
    }

    /// Prompts whose `categories` match this entry's category, in config order, each paired
    /// with why it can't run — `None` when it can.
    ///
    /// Two different states, kept apart on purpose:
    ///
    /// * A backend switched **off** (`[features.llm] api = false`) is a deliberate subtraction.
    ///   Its prompts are dropped entirely — the shared-base-config design turns capabilities
    ///   off per-machine, and a machine that disabled api should not see greyed api prompts it
    ///   never intends to run. `offer` returns `None` and they never reach this list.
    ///
    /// * A backend switched **on but not configured** (api on, no matching `[[llm.providers]]`;
    ///   or harnesses on with no `[[llm.harnesses]]`) is a *config mistake*. The prompt is
    ///   offered with an `Unavailable` reason so a front-end can grey it out and tell the user
    ///   what's missing, rather than silently hiding a prompt they wrote and expect to see.
    pub fn prompts_for(&self, entry: &Entry) -> Vec<PromptOffer<'_>> {
        if !self.features.enabled {
            return Vec::new();
        }
        self.prompts
            .iter()
            .filter(|p| crate::actions::category_matches(&p.categories, &entry.category))
            .filter_map(|p| self.offer(p))
            .collect()
    }

    /// Resolve one matched prompt to an offer, or `None` when its backend is switched off
    /// (hidden, not greyed — see `prompts_for`). Network-free: an api prompt is checked against
    /// the provider *id* it names, never a model, so a `discover` provider is never contacted.
    fn offer<'a>(&self, prompt: &'a Prompt) -> Option<PromptOffer<'a>> {
        let unavailable = match &prompt.api {
            Some(spec) => {
                // Off is hidden; on-but-absent is greyed with the id it couldn't find.
                if !self.features.api {
                    return None;
                }
                let id = spec.split_once('/').map(|(id, _)| id).unwrap_or(spec);
                (!self.providers.iter().any(|p| p.id == id)).then(|| Unavailable::NoProvider {
                    provider: id.to_string(),
                })
            }
            None => {
                if !self.features.harnesses {
                    return None;
                }
                self.harnesses.is_empty().then_some(Unavailable::NoHarness)
            }
        };
        Some(PromptOffer {
            prompt,
            unavailable,
        })
    }
}

/// Why a category-matched prompt can't run right now — the thing a front-end greys it out
/// with. Carries enough to name the fix: which provider is missing, or that no harness exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Unavailable {
    /// A harness prompt, but no `[[llm.harnesses]]` is configured.
    NoHarness,
    /// An api prompt naming a provider that has no `[[llm.providers]]` entry.
    NoProvider { provider: String },
}

impl Unavailable {
    /// A one-line, user-facing explanation with the config fix in it.
    pub fn reason(&self) -> String {
        match self {
            Unavailable::NoHarness => {
                "no llm harness configured — run `clipborg init` or add [[llm.harnesses]]".into()
            }
            Unavailable::NoProvider { provider } => {
                format!("llm provider `{provider}` is not configured — add [[llm.providers]]")
            }
        }
    }
}

/// A category-matched prompt with why it can't run, if it can't. `unavailable == None` means
/// runnable; `Some` means offered-but-greyed with a reason. Borrows the prompt; a caller that
/// needs to keep it past the config borrow (the TUI picker) clones both fields.
#[derive(Debug, Clone)]
pub struct PromptOffer<'a> {
    pub prompt: &'a Prompt,
    pub unavailable: Option<Unavailable>,
}

/// Resolve a prompt's `file` to an absolute path: absolute and `~` paths as-is
/// (expanded), anything else relative to the directory the config file is in
/// (`~/.config/clipborg/` by default, or beside `$CLIPBORG_CONFIG`).
///
/// Not `dirs::config_dir()`: on macOS that is `~/Library/Application Support` whatever
/// `XDG_CONFIG_HOME` says, so a config read from `~/.config` looked for its prompts elsewhere.
pub fn prompt_path(file: &str) -> Result<PathBuf> {
    if let Some(rest) = file.strip_prefix("~/") {
        return Ok(dirs::home_dir().context("no home dir")?.join(rest));
    }
    let p = PathBuf::from(file);
    if p.is_absolute() {
        return Ok(p);
    }
    Ok(crate::config::base_dir()?.join(p))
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

/// Read `source` to EOF on its own thread, one chunk per message; the channel
/// disconnecting is EOF (or a read error, which ends the output the same way).
/// A thread rather than a blocking read so the caller can stop waiting: a
/// helper the harness backgrounded can hold the pipe open long after the
/// harness itself has exited.
fn pump<R: Read + Send + 'static>(mut source: R) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 8192];
        loop {
            match source.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
    rx
}

/// Move whatever `rx` already holds into `buf`, keeping at most `cap` bytes
/// (the rest is read and dropped, so the writer never blocks on a full pipe);
/// false once it has disconnected.
fn drain_ready(rx: &std::sync::mpsc::Receiver<Vec<u8>>, buf: &mut Vec<u8>, cap: usize) -> bool {
    use std::sync::mpsc::TryRecvError;
    loop {
        match rx.try_recv() {
            Ok(chunk) => keep_up_to(buf, &chunk, cap),
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

fn keep_up_to(buf: &mut Vec<u8>, chunk: &[u8], cap: usize) {
    let room = cap.saturating_sub(buf.len());
    buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
}

/// stderr only ever surfaces as a 200-char excerpt in an error.
const STDERR_CAP: usize = 64 * 1024;

/// How long stdout may stay open after the harness has exited. Normally EOF is
/// immediate; past this, the writer is a backgrounded helper, not the answer.
const DRAIN_GRACE: Duration = Duration::from_millis(500);

/// Kill the harness's whole process group — the harness and anything it
/// spawned — then reap the harness. Only called while the harness has not been
/// reaped, so its pid, which is the group id, can't have been reused.
fn kill_group(child: &mut std::process::Child) {
    if let Ok(group) = libc::pid_t::try_from(child.id())
        && group > 0
    {
        // SAFETY: plain syscall on the group `run_harness` created, whose leader
        // is not yet reaped; ESRCH (everyone already gone) is fine.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Run a harness argv with the composed prompt, capturing stdout. Blocks until
/// exit, timeout, or `cancel` is set (checked every 50ms). The harness runs in
/// its own process group, and timeout and cancel kill the whole group, helpers
/// included. stderr is captured separately and only surfaces in errors.
///
/// Returns once the harness has exited and stdout reached EOF — or
/// [`DRAIN_GRACE`] after the exit, with what had arrived by then, when a
/// backgrounded helper keeps the pipe open. Such a helper is left running: it
/// outlived a harness that succeeded, so it is the harness's business.
///
/// Output is bytes, decoded lossily: one invalid UTF-8 sequence used to turn a
/// whole answer into an empty "success". More than `max_output_bytes` of it
/// (`[storage] max_text_bytes` — it could never be stored) fails the run.
pub fn run_harness(
    argv: &[String],
    prompt: &str,
    timeout: Duration,
    max_output_bytes: usize,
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
    use std::os::unix::process::CommandExt;
    let mut child = Command::new(program)
        .args(rest)
        .stdin(if argv_delivery {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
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
    let out_rx = pump(child.stdout.take().context("child stdout missing")?);
    let err_rx = pump(child.stderr.take().context("child stderr missing")?);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (mut out_open, mut err_open) = (true, true);

    let started = Instant::now();
    let mut exited: Option<(std::process::ExitStatus, Instant)> = None;
    // One byte over the limit is enough to know it was exceeded.
    let out_cap = max_output_bytes.saturating_add(1);
    let too_big = || anyhow::anyhow!("llm harness printed more than {max_output_bytes} bytes");
    let status = loop {
        if out_open {
            out_open = drain_ready(&out_rx, &mut out, out_cap);
        }
        if err_open {
            err_open = drain_ready(&err_rx, &mut err, STDERR_CAP);
        }
        if out.len() > max_output_bytes {
            if exited.is_none() {
                kill_group(&mut child);
            }
            return Err(too_big());
        }
        match exited {
            None => {
                // `try_wait` reaps; until it returns `Some` the pid is still ours, which
                // is what makes `kill_group` safe below.
                if let Some(status) = child.try_wait().context("waiting on llm harness")? {
                    exited = Some((status, Instant::now()));
                    continue;
                }
                if cancel.load(Ordering::Relaxed) {
                    kill_group(&mut child);
                    bail!("llm run cancelled");
                }
                if started.elapsed() > timeout {
                    kill_group(&mut child);
                    bail!("llm harness timed out after {}s", timeout.as_secs());
                }
            }
            // Reaped already, so there is no group left that is safe to kill; the
            // cancel still means nothing from this run may be stored or copied.
            Some(_) if cancel.load(Ordering::Relaxed) => bail!("llm run cancelled"),
            Some((status, at)) if !out_open || at.elapsed() >= DRAIN_GRACE => break status,
            Some(_) => {}
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    drain_ready(&out_rx, &mut out, out_cap);
    if out.len() > max_output_bytes {
        return Err(too_big());
    }
    // stderr can trail stdout's EOF by a moment; give it the same grace, no more.
    let deadline = Instant::now() + DRAIN_GRACE;
    while err_open {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        match err_rx.recv_timeout(left) {
            Ok(chunk) => keep_up_to(&mut err, &chunk, STDERR_CAP),
            Err(_) => err_open = false,
        }
    }

    // The stderr wait above can take another grace period.
    if cancel.load(Ordering::Relaxed) {
        bail!("llm run cancelled");
    }
    let err = String::from_utf8_lossy(&err);
    if !status.success() {
        bail!("llm harness exited with {status}: {}", excerpt(&err));
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Run a capture-mode harness on a worker thread, shaped as the same `Delta`
/// stream an api run produces. A harness has exactly one thing to say and says
/// it at the end, so this stream is one `Text` and then `Done` — the point is
/// not to fake streaming but to give the UI a single kind of thing to poll.
pub fn run_harness_streaming(
    harness: Harness,
    prompt: String,
    timeout: Duration,
    max_output_bytes: usize,
    cancel: Arc<AtomicBool>,
) -> std::sync::mpsc::Receiver<api::Delta> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = match run_harness(&harness.argv, &prompt, timeout, max_output_bytes, &cancel) {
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

/// The script `sh -c` runs as the tmux pane's process, with the prompt file as
/// `$1`. It reads the prompt into `$p`, deletes the file, runs the harness with
/// `$p` in place of `{prompt}` (or appended, like [`interactive_argv`]), and
/// then `exec`s the user's shell so the pane outlives the harness.
///
/// Built only from config: the harness argv, single-quoted for `sh` — which is
/// what parses it, never the user's interactive shell — and `"$p"`. Clipboard
/// content is not in it. The trailing `x` survives `$(…)` stripping trailing
/// newlines, so the prompt arrives byte-for-byte.
fn tmux_pane_script(argv: &[String]) -> String {
    use crate::editing::shell_quote;
    let substitute = argv.iter().any(|a| a.contains("{prompt}"));
    let mut words: Vec<String> = argv
        .iter()
        .map(|a| {
            if substitute {
                a.split("{prompt}")
                    .map(shell_quote)
                    .collect::<Vec<_>>()
                    .join("\"$p\"")
            } else {
                shell_quote(a)
            }
        })
        .collect();
    if !substitute {
        words.push("\"$p\"".into());
    }
    format!(
        "p=$(cat -- \"$1\"; printf x); rm -f -- \"$1\"; p=${{p%x}}; {}; exec \"${{SHELL:-/bin/sh}}\"",
        words.join(" ")
    )
}

/// The `tmux` arguments that start a session running the harness. More than
/// one argument after `--` makes tmux exec them directly, with no shell in
/// between — a single argument would go through `default-shell -c`, which is
/// the user's shell (fish, here) with its own quoting rules.
fn tmux_new_session_args(
    name: &str,
    argv: &[String],
    prompt_file: &std::path::Path,
) -> Vec<String> {
    vec![
        "new-session".into(),
        "-d".into(),
        "-s".into(),
        name.into(),
        "--".into(),
        "sh".into(),
        "-c".into(),
        tmux_pane_script(argv),
        "sh".into(),
        prompt_file.to_string_lossy().into_owned(),
    ]
}

/// The composed prompt on its way to a tmux pane: a fresh `0600` file,
/// exclusively created. Deleted on drop unless [`PromptFile::hand_off`] is
/// called, at which point the pane script owns it and deletes it as soon as it
/// has read it — milliseconds after the session starts. Only a pane killed in
/// that window leaves it behind, still `0600`.
struct PromptFile {
    path: PathBuf,
    armed: bool,
}

impl PromptFile {
    fn create(prompt: &str) -> Result<Self> {
        let dir = std::env::temp_dir();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or_default();
        for attempt in 0..64 {
            let path = dir.join(format!(
                "clipborg-prompt-{}-{nanos}-{attempt}.txt",
                std::process::id()
            ));
            if let Ok(mut f) = crate::secure_fs::create_new_private(&path) {
                let file = PromptFile { path, armed: true };
                f.write_all(prompt.as_bytes())
                    .with_context(|| format!("writing {}", file.path.display()))?;
                return Ok(file);
            }
        }
        bail!("could not create a prompt file in {}", dir.display())
    }

    fn hand_off(mut self) {
        self.armed = false;
    }
}

impl Drop for PromptFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Start the harness interactively in a new detached tmux session and return
/// the session name. No output capture / routing — the conversation lives in
/// the session.
///
/// The prompt never passes through tmux or a shell's parser: it goes into a
/// `0600` temp file, and tmux execs `sh -c <script> sh <file>` directly (see
/// [`tmux_pane_script`]). The script reads and deletes the file, then runs the
/// harness with the prompt as one argv element. It used to be typed into the
/// pane's interactive shell with `send-keys`, POSIX-quoted — which fish parses
/// differently, and where control bytes in the clip (`\x03`, `\r`) are keys.
/// (The prompt is still in the harness's own argv, unlike the stdin-delivery
/// capture path.)
///
/// After the harness exits the script `exec`s `$SHELL`, so the session
/// survives a harness that fails to start or exits fast; otherwise tmux
/// destroys it at once and `tmux ls` shows nothing.
pub fn run_in_tmux(harness: &Harness, prompt: &str, entry_id: i64) -> Result<String> {
    let argv = harness.argv_tmux.as_deref().unwrap_or(&harness.argv);
    if argv.is_empty() {
        bail!("llm harness has an empty argv");
    }
    let prompt_file = PromptFile::create(prompt)?;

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
            .args(tmux_new_session_args(&name, argv, &prompt_file.path))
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

    // The pane's script deletes the file once it has read it; deleting it here
    // could race that read.
    prompt_file.hand_off();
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
    /// Why the output was neither stored nor copied, when the filter refused it: a
    /// credential rule id or `"filtered"` — never the matched text.
    pub blocked: Option<&'static str>,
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
            blocked: None,
        });
    }
    if text.len() > config.storage.max_text_bytes {
        bail!("llm output exceeds max_text_bytes");
    }
    // Through the same gate as every other stored clip: a model that echoes a `.env`
    // must not put the token into history — nor onto the clipboard, where the next
    // capture would refuse it anyway and every other app could read it first.
    if let Some(why) = crate::insert::refusal(&config.compiled_filters()?, text) {
        tracing::warn!(
            rule = why,
            "llm output blocked by the filter: not stored or copied"
        );
        return Ok(LlmOutcome {
            entry_id: None,
            copied: false,
            tmux_session: None,
            output: Some(text.to_string()),
            blocked: Some(why),
        });
    }
    let entry_id = if insert {
        // (A URL the model returned is a URL clip like any other.)
        let meta = crate::insert::Meta {
            source: "llm".into(),
            ..Default::default()
        };
        match crate::insert::insert_text(conn, config, text.to_string(), meta)? {
            crate::insert::Inserted::Stored(id) => Some(id),
            crate::insert::Inserted::Skipped(_) => None,
        }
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
        blocked: None,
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
        Backend::Api(target) => drain(api::run_prompt_streaming(
            target,
            composed,
            llm.api_timeouts(),
            cancel,
        ))?,
        Backend::Harness(harness) => match llm.effective_mode(prompt, mode) {
            LlmMode::Tmux => {
                let session = run_in_tmux(&harness, &composed, entry.id)?;
                return Ok(LlmOutcome {
                    entry_id: None,
                    copied: false,
                    tmux_session: Some(session),
                    output: None,
                    blocked: None,
                });
            }
            LlmMode::Foreground => bail!("foreground mode requires a terminal"),
            LlmMode::Capture => run_harness(
                &harness.argv,
                &composed,
                timeout,
                llm.max_output_bytes,
                &cancel,
            )?,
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
            ..Default::default()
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
            1 << 20,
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
            1 << 20,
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
            1 << 20,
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
            1 << 20,
            &cancel,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn non_utf8_output_is_decoded_lossily_not_dropped() {
        let cancel = AtomicBool::new(false);
        let out = run_harness(
            &["printf".into(), "ok \\377 done".into()],
            "x",
            Duration::from_secs(5),
            1 << 20,
            &cancel,
        )
        .unwrap();
        assert_eq!(out, "ok \u{FFFD} done");
    }

    #[test]
    fn output_over_the_storage_cap_fails_the_run() {
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let err =
            run_harness(&["yes".into()], "x", Duration::from_secs(10), 4096, &cancel).unwrap_err();
        assert!(
            format!("{err:#}").contains("more than 4096 bytes"),
            "{err:#}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));

        let at_cap = run_harness(
            &[
                "head".into(),
                "-c".into(),
                "4096".into(),
                "/dev/zero".into(),
            ],
            "x",
            Duration::from_secs(5),
            4096,
            &cancel,
        )
        .unwrap();
        assert_eq!(at_cap.len(), 4096);
    }

    /// A wrapper that backgrounds a helper keeps stdout open after it exits.
    /// The run must not wait for that helper's EOF.
    #[test]
    fn a_backgrounded_helper_does_not_hold_the_run_open() {
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let out = run_harness(
            &["sh".into(), "-c".into(), "sleep 30 & echo hi".into()],
            "x",
            Duration::from_secs(2),
            1 << 20,
            &cancel,
        )
        .unwrap();
        assert_eq!(out, "hi\n");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    /// Timeout kills the whole group, so a helper can't keep the pipe — or the
    /// machine — busy after the run has failed.
    #[test]
    fn timeout_kills_the_harness_process_group() {
        let cancel = AtomicBool::new(false);
        let marker = std::env::temp_dir().join(format!("clipborg-pg-{}", std::process::id()));
        let script = format!("(sleep 1; touch '{}') & sleep 30", marker.display());
        let err = run_harness(
            &["sh".into(), "-c".into(), script],
            "x",
            Duration::from_millis(200),
            1 << 20,
            &cancel,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("timed out"));
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!marker.exists(), "the helper survived the timeout");
    }

    /// What the CLI's Ctrl-C handler relies on: setting the cancel flag kills the
    /// whole group, a backgrounded helper included, not just the harness.
    #[test]
    fn cancel_kills_the_harness_process_group() {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::Relaxed);
        });
        let marker =
            std::env::temp_dir().join(format!("clipborg-pg-cancel-{}", std::process::id()));
        let script = format!("(sleep 1; touch '{}') & sleep 30", marker.display());
        let started = Instant::now();
        let err = run_harness(
            &["sh".into(), "-c".into(), script],
            "x",
            Duration::from_secs(30),
            1 << 20,
            &cancel,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("cancelled"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!marker.exists(), "the helper survived the cancel");
    }

    /// Ctrl-C right as a harness ends: it has exited, a backgrounded helper holds stdout
    /// open, and the flag is set during the drain grace. The run is cancelled, not a
    /// success that goes on to be stored and copied.
    #[test]
    fn cancel_during_the_drain_grace_cancels_the_run() {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::Relaxed);
        });
        let err = run_harness(
            &["sh".into(), "-c".into(), "(sleep 1) & echo answer".into()],
            "x",
            Duration::from_secs(30),
            1 << 20,
            &cancel,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("cancelled"), "{err:#}");
    }

    /// A harness to run on. Every test that resolves a backend needs one now: clipborg ships
    /// no harnesses, so a config that declares none can't run a non-api prompt at all.
    fn harness(id: &str) -> Harness {
        Harness {
            id: id.into(),
            label: Some(id.into()),
            argv: vec![id.into()],
            argv_tmux: None,
        }
    }

    #[test]
    fn prompts_filter_by_category() {
        let cfg = LlmConfig {
            harnesses: vec![harness("claude")],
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
        let ids: Vec<&str> = cfg
            .prompts_for(&e)
            .iter()
            .map(|o| o.prompt.id.as_str())
            .collect();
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

    /// Clip content that broke out of the old `send-keys` path: fish-style
    /// quote escape, command substitution, a newline, and Ctrl-C + CR.
    const HOSTILE: &str =
        "\\'; echo INJECTED; #\n$(echo INJECTED)`echo INJECTED`\x03echo INJECTED\r\n\n";

    #[test]
    fn tmux_launch_args_never_carry_the_clip() {
        for argv in [
            vec!["claude".to_string()],
            vec!["harness".into(), "--prompt={prompt}".into(), "-x".into()],
        ] {
            let args = tmux_new_session_args("llm-x-1-2", &argv, std::path::Path::new("/t/p.txt"));
            for a in &args {
                assert!(!a.contains("INJECTED"), "clip content in tmux arg {a:?}");
                assert!(
                    !a.contains('\x03') && !a.contains('\r'),
                    "control byte in {a:?}"
                );
            }
            // Multiple args after `--`: tmux execs them, no default-shell in between.
            let dashdash = args.iter().position(|a| a == "--").unwrap();
            assert_eq!(&args[dashdash + 1..dashdash + 3], ["sh", "-c"]);
            assert_eq!(args.last().unwrap(), "/t/p.txt");
        }
    }

    /// Run the pane script the way tmux would, with `$SHELL` stubbed to exit,
    /// and check the harness received the clip as one literal argument.
    fn run_pane_script(argv: &[String], prompt: &str) -> (String, bool) {
        let file = PromptFile::create(prompt).unwrap();
        let out = Command::new("sh")
            .args(["-c", &tmux_pane_script(argv), "sh"])
            .arg(&file.path)
            .env("SHELL", "true")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        (String::from_utf8(out.stdout).unwrap(), file.path.exists())
    }

    #[test]
    fn tmux_pane_script_passes_the_clip_literally_and_deletes_the_file() {
        let appended = vec!["printf".to_string(), "%s".into()];
        let (out, exists) = run_pane_script(&appended, HOSTILE);
        assert_eq!(out, HOSTILE);
        assert!(!exists, "pane script should delete the prompt file");

        let substituted = vec![
            "printf".to_string(),
            "%s".into(),
            "<{prompt}|{prompt}>".into(),
        ];
        let (out, _) = run_pane_script(&substituted, HOSTILE);
        assert_eq!(out, format!("<{HOSTILE}|{HOSTILE}>"));
    }

    #[test]
    fn a_prompt_file_is_private_and_removed_on_drop() {
        use std::os::unix::fs::PermissionsExt;
        let file = PromptFile::create("secret").unwrap();
        let path = file.path.clone();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        drop(file);
        assert!(!path.exists());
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
        // Let the pane script run (it reads and deletes the prompt file) before
        // killing the session; killing it first would leave the file behind.
        let started = Instant::now();
        let mut pane = String::new();
        while started.elapsed() < Duration::from_secs(5) {
            let out = Command::new("tmux")
                .args(["capture-pane", "-p", "-t", &name])
                .output()
                .unwrap();
            pane = String::from_utf8_lossy(&out.stdout).into_owned();
            if pane.contains("definitely-missing-cmd-xyz") {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let has = Command::new("tmux")
            .args(["has-session", "-t", &name])
            .status()
            .unwrap();
        let _ = Command::new("tmux")
            .args(["kill-session", "-t", &name])
            .status();
        assert!(pane.contains("definitely-missing-cmd-xyz"), "{pane}");
        assert!(has.success(), "session should outlive the failed harness");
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
        let cfg = LlmConfig {
            harnesses: vec![harness("claude"), harness("opencode")],
            default_harness: Some("claude".into()),
            ..Default::default()
        };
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

    /// With one harness configured there is nothing to choose between, so naming it in
    /// `default_harness` as well would be pure ceremony.
    #[test]
    fn an_unset_default_harness_falls_back_to_the_first_configured() {
        let cfg = LlmConfig {
            harnesses: vec![harness("opencode"), harness("claude")],
            default_harness: None,
            ..Default::default()
        };
        assert_eq!(
            cfg.effective_harness(&prompt_with(None), None).unwrap().id,
            "opencode"
        );
    }

    /// The point of the whole exercise: clipborg knows no harness it wasn't told about. A
    /// config that lists none has none — there is no builtin `claude` waiting behind it.
    #[test]
    fn no_harness_is_builtin() {
        let cfg = LlmConfig::default();
        assert!(cfg.all_harnesses().is_empty());
        assert!(cfg.harness("claude").is_err());
        assert!(cfg.effective_harness(&prompt_with(None), None).is_err());
    }

    /// Deleting a harness from config actually removes it, rather than unmasking a builtin of
    /// the same id.
    #[test]
    fn harnesses_are_exactly_what_config_lists() {
        let cfg = LlmConfig {
            harnesses: vec![Harness {
                argv: vec!["my-claude".into()],
                ..harness("claude")
            }],
            ..Default::default()
        };
        assert_eq!(cfg.harness("claude").unwrap().argv, vec!["my-claude"]);
        assert_eq!(cfg.all_harnesses().len(), 1);
        assert!(cfg.harness("opencode").is_err());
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

    /// The key is the one field a stray `debug!(?target)` or a serialized config
    /// must never carry.
    #[test]
    fn an_api_key_is_redacted_from_debug_and_serialize() {
        let mut p = provider("anthropic");
        p.api_key = "sk-FAKE-not-a-real-key".into();
        let target = ApiTarget {
            provider: p.clone(),
            model: "m".into(),
        };
        for shown in [
            format!("{p:?}"),
            format!("{target:?}"),
            format!("{target:#?}"),
        ] {
            assert!(!shown.contains("sk-FAKE"), "{shown}");
            assert!(shown.contains("api_key: \"***\""), "{shown}");
            assert!(shown.contains("anthropic"), "{shown}");
        }
        let json = serde_json::to_string(&p).unwrap();
        assert!(
            !json.contains("sk-FAKE") && !json.contains("api_key"),
            "{json}"
        );

        p.api_key.clear();
        assert!(format!("{p:?}").contains("api_key: \"\""));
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
            harnesses: vec![harness("claude")],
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

    /// An empty key is a load-time non-event — the daemon must start without it — and a
    /// use-time error that names the provider, before any request goes out.
    #[test]
    fn an_empty_api_key_validates_but_fails_at_use_naming_the_provider() {
        let mut p = provider("anthropic");
        p.api_key = String::new();
        let cfg = LlmConfig {
            providers: vec![p.clone()],
            ..Default::default()
        };
        assert!(cfg.validate().is_ok());

        let err = cfg.api_target("anthropic").unwrap_err().to_string();
        assert!(
            err.contains("llm provider anthropic has an empty api_key"),
            "{err}"
        );
        // Discovery is a request too; it must not go out keyless. Unroutable base_url so a
        // regression fails fast rather than reaching the real endpoint.
        p.base_url = Some("http://127.0.0.1:1".into());
        let err = api::fetch_models(&p, Duration::from_millis(50))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("llm provider anthropic has an empty api_key"),
            "{err}"
        );
    }

    #[test]
    fn a_config_without_providers_still_validates() {
        assert!(LlmConfig::default().validate().is_ok());
    }

    // --- features ------------------------------------------------------------------------
    //
    // The rule under test throughout: disabling is *subtractive*. A config that names a
    // disabled thing still loads; the thing is simply not offered.

    fn featured(features: crate::config::LlmFeatures) -> LlmConfig {
        LlmConfig {
            features,
            harnesses: vec![harness("claude")],
            providers: vec![provider("anthropic")],
            prompts: vec![
                Prompt {
                    id: "harness-prompt".into(),
                    ..prompt_with(None)
                },
                Prompt {
                    id: "api-prompt".into(),
                    ..api_prompt("anthropic")
                },
            ],
            ..Default::default()
        }
    }

    /// Every prompt on offer — runnable or greyed — by id. Feature-toggled-off prompts are
    /// not on offer at all, so they never appear here.
    fn offered(cfg: &LlmConfig) -> Vec<String> {
        cfg.prompts_for(&entry("text", "x"))
            .iter()
            .map(|o| o.prompt.id.clone())
            .collect()
    }

    /// Only the runnable prompts (`unavailable == None`), by id.
    fn runnable(cfg: &LlmConfig) -> Vec<String> {
        cfg.prompts_for(&entry("text", "x"))
            .iter()
            .filter(|o| o.unavailable.is_none())
            .map(|o| o.prompt.id.clone())
            .collect()
    }

    /// The greyed prompts, as (id, reason).
    fn greyed(cfg: &LlmConfig) -> Vec<(String, Unavailable)> {
        cfg.prompts_for(&entry("text", "x"))
            .iter()
            .filter_map(|o| o.unavailable.clone().map(|u| (o.prompt.id.clone(), u)))
            .collect()
    }

    /// A backend switched *off* is a deliberate subtraction, so its prompts are dropped
    /// entirely — not greyed. A machine that disabled api should not see api prompts at all.
    #[test]
    fn disabling_a_backend_hides_its_prompts_but_still_loads() {
        let no_api = featured(crate::config::LlmFeatures {
            api: false,
            ..Default::default()
        });
        // The `[[llm.providers]]` and the api prompt are still *in* the config...
        no_api.validate().unwrap();
        // ...they are just not on offer at all — hidden, not greyed — and no api backend can
        // be picked.
        assert_eq!(offered(&no_api), vec!["harness-prompt"]);
        assert!(greyed(&no_api).is_empty());
        assert!(no_api.provider("anthropic").is_err());
        assert!(
            !no_api
                .backends()
                .iter()
                .any(|b| matches!(b, BackendRef::Api { .. }))
        );

        let no_harness = featured(crate::config::LlmFeatures {
            harnesses: false,
            ..Default::default()
        });
        no_harness.validate().unwrap();
        assert_eq!(offered(&no_harness), vec!["api-prompt"]);
        assert!(greyed(&no_harness).is_empty());
        assert!(no_harness.all_harnesses().is_empty());
    }

    /// The api feature being *on* with no provider configured is a config mistake, not a
    /// deliberate subtraction: the prompt is offered but greyed, with a reason naming the fix.
    /// This is the "bad config" case — default `api = true`, empty `[[llm.providers]]` — that
    /// a user should see rather than have silently disappear.
    #[test]
    fn an_api_prompt_is_greyed_when_no_provider_is_configured() {
        let cfg = LlmConfig {
            // api feature on (default), but providers is empty.
            harnesses: vec![harness("claude")],
            prompts: vec![
                Prompt {
                    id: "harness-prompt".into(),
                    ..prompt_with(None)
                },
                Prompt {
                    id: "api-prompt".into(),
                    ..api_prompt("anthropic")
                },
            ],
            ..Default::default()
        };
        assert!(cfg.features.api);
        // Both are on offer; only the harness one is runnable.
        assert_eq!(offered(&cfg), vec!["harness-prompt", "api-prompt"]);
        assert_eq!(runnable(&cfg), vec!["harness-prompt"]);
        assert_eq!(
            greyed(&cfg),
            vec![(
                "api-prompt".to_string(),
                Unavailable::NoProvider {
                    provider: "anthropic".into()
                }
            )]
        );
    }

    /// A harness prompt with the harness feature on but no `[[llm.harnesses]]` is the mirror
    /// case: greyed with `NoHarness`, not hidden.
    #[test]
    fn a_harness_prompt_is_greyed_when_no_harness_is_configured() {
        let cfg = LlmConfig {
            prompts: vec![Prompt {
                id: "harness-prompt".into(),
                ..prompt_with(None)
            }],
            ..Default::default()
        };
        assert!(cfg.features.harnesses && cfg.harnesses.is_empty());
        assert!(runnable(&cfg).is_empty());
        assert_eq!(
            greyed(&cfg),
            vec![("harness-prompt".to_string(), Unavailable::NoHarness)]
        );
    }

    /// An api prompt naming a provider that isn't configured is greyed, even when *other*
    /// providers exist — the check is per-prompt against the provider it actually names, and
    /// the reason names that provider.
    #[test]
    fn an_api_prompt_naming_an_absent_provider_is_greyed() {
        let cfg = LlmConfig {
            providers: vec![provider("anthropic")],
            prompts: vec![
                Prompt {
                    id: "known".into(),
                    ..api_prompt("anthropic/claude-haiku-4-5")
                },
                Prompt {
                    id: "unknown".into(),
                    ..api_prompt("local/qwen")
                },
            ],
            ..Default::default()
        };
        assert_eq!(runnable(&cfg), vec!["known"]);
        assert_eq!(
            greyed(&cfg),
            vec![(
                "unknown".to_string(),
                Unavailable::NoProvider {
                    provider: "local".into()
                }
            )]
        );
    }

    /// A direct run of a greyed prompt fails with the greying reason, not the cryptic
    /// downstream error — and a per-run override skips the check so `h`-picking a real backend
    /// still runs.
    #[test]
    fn resolving_a_greyed_prompts_own_backend_fails_with_its_reason() {
        // api prompt, api on, no provider configured.
        let cfg = LlmConfig {
            harnesses: vec![harness("claude")],
            prompts: vec![api_prompt("anthropic")],
            ..Default::default()
        };
        let p = &cfg.prompts[0];
        let err = cfg
            .effective_backend(p, None, None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("anthropic") && err.contains("[[llm.providers]]"),
            "{err}"
        );
        // Overriding to a configured harness runs — the block is only on the prompt's own
        // backend.
        assert!(matches!(
            cfg.effective_backend(p, Some("claude"), None).unwrap(),
            Backend::Harness(_)
        ));

        // harness prompt, harnesses on, none configured.
        let no_harness = LlmConfig {
            prompts: vec![prompt_with(None)],
            ..Default::default()
        };
        let err = no_harness
            .effective_backend(&no_harness.prompts[0], None, None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("clipborg init") || err.contains("[[llm.harnesses]]"),
            "{err}"
        );
    }

    /// A disabled backend blocks a direct run with a message that names the toggle.
    #[test]
    fn a_disabled_backend_blocks_a_direct_run_by_name() {
        let cfg = LlmConfig {
            features: crate::config::LlmFeatures {
                api: false,
                ..Default::default()
            },
            providers: vec![provider("anthropic")],
            prompts: vec![api_prompt("anthropic")],
            ..Default::default()
        };
        let err = cfg
            .effective_backend(&cfg.prompts[0], None, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("api = false"), "{err}");
    }

    /// The master switch outranks the sub-flags: nothing is offered, whatever they say.
    #[test]
    fn disabling_llm_entirely_offers_nothing() {
        let off = featured(crate::config::LlmFeatures {
            enabled: false,
            ..Default::default()
        });
        off.validate().unwrap();
        assert!(offered(&off).is_empty());
        assert!(off.backends().is_empty());
    }

    /// A base config that pins a prompt to tmux must still run on the machine whose local
    /// layer switched tmux off — it degrades to capture rather than failing the run.
    #[test]
    fn a_disabled_mode_degrades_to_capture() {
        let cfg = LlmConfig {
            features: crate::config::LlmFeatures {
                tmux: false,
                ..Default::default()
            },
            harnesses: vec![harness("claude")],
            ..Default::default()
        };
        let pinned = Prompt {
            mode: Some(LlmMode::Tmux),
            ..prompt_with(None)
        };
        assert_eq!(cfg.effective_mode(&pinned, None), LlmMode::Capture);
        assert_eq!(
            cfg.effective_mode(&prompt_with(None), Some(LlmMode::Tmux)),
            LlmMode::Capture
        );
        assert!(!cfg.mode_enabled(LlmMode::Tmux));
        // Capture is not switchable — a run has to degrade *to* something.
        assert!(cfg.mode_enabled(LlmMode::Capture));
    }

    #[test]
    fn edit_before_send_needs_both_the_prompt_and_the_feature() {
        let prompt = Prompt {
            edit_before_send: true,
            ..prompt_with(None)
        };
        let on = LlmConfig::default();
        assert!(on.effective_edit_before_send(&prompt));

        let off = LlmConfig {
            features: crate::config::LlmFeatures {
                edit_before_send: false,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(!off.effective_edit_before_send(&prompt));
        assert!(!on.effective_edit_before_send(&prompt_with(None)));
    }

    #[test]
    fn locality_is_local_only_for_a_loopback_host() {
        for url in [
            "http://localhost:11434/v1",
            "http://LOCALHOST/v1",
            "http://localhost./v1",
            "http://127.0.0.1:8080/v1",
            "http://127.3.4.5/v1", // ip-gate-allow
            "http://[::1]:11434/v1",
            "http://[::ffff:127.0.0.1]/v1", // ip-gate-allow
            "http://user@localhost:1234/v1",
            "localhost:11434",
        ] {
            assert_eq!(locality_of_url(url), Locality::Local, "{url}");
        }
        for url in [
            "https://api.anthropic.com",
            "https://api.openai.com/v1",
            "http://192.168.1.1:11434/v1", // ip-gate-allow
            "http://10.0.0.1/v1",          // ip-gate-allow
            "http://[::2]/v1",
            "http://localhost.example.com/v1",
            "http://localhost@example.com/v1",
            "http://evil.com\\@127.0.0.1/v1",
            "http://example.com/127.0.0.1",
            "http://[::1/v1",
            "",
        ] {
            assert_eq!(locality_of_url(url), Locality::Remote, "{url}");
        }
    }

    #[test]
    fn cues_name_the_target_and_its_locality() {
        let local = Provider {
            base_url: Some("http://127.0.0.1:11434/v1".into()),
            kind: ProviderKind::Openai,
            ..provider("ollama")
        };
        let cfg = LlmConfig {
            harnesses: vec![harness("claude")],
            providers: vec![provider("anthropic"), local],
            prompts: vec![
                api_prompt("anthropic"),
                api_prompt("ollama/claude-haiku-4-5"),
            ],
            ..Default::default()
        };
        let remote = cfg.prompt_cue(&cfg.prompts[0]).unwrap();
        assert_eq!(remote.locality, Locality::Remote);
        assert_eq!(remote.text(), "anthropic/claude-opus-4-8 · remote");
        let local = cfg.prompt_cue(&cfg.prompts[1]).unwrap();
        assert_eq!(local.text(), "ollama/claude-haiku-4-5 · local");
        let h = cfg.prompt_cue(&prompt_with(None)).unwrap();
        assert_eq!(h.locality, Locality::Harness);
        assert_eq!(h.text(), "harness claude");
        // Every picker row agrees with what the run would resolve to.
        for b in cfg.backends() {
            let via_ref = cfg.backend_ref_cue(&b);
            let via_backend = match &b {
                BackendRef::Harness { id, .. } => {
                    cfg.effective_backend(&cfg.prompts[0], Some(id), None)
                }
                BackendRef::Api { .. } => {
                    cfg.effective_backend(&cfg.prompts[0], None, Some(&b.key()))
                }
            }
            .unwrap()
            .cue();
            assert_eq!(via_ref, via_backend);
        }
        // A provider that has gone missing is never local.
        let gone = BackendRef::Api {
            provider: "nope".into(),
            model: "m".into(),
        };
        assert_eq!(cfg.backend_ref_cue(&gone).locality, Locality::Remote);
    }

    #[test]
    fn only_a_secret_sent_off_machine_needs_a_confirm() {
        let rule = Some("gitlab-pat");
        assert!(send_needs_confirm(Locality::Remote, rule));
        assert!(send_needs_confirm(Locality::Harness, rule));
        assert!(!send_needs_confirm(Locality::Local, rule));
        assert!(!send_needs_confirm(Locality::Remote, None));
        assert!(!send_needs_confirm(Locality::Harness, None));
    }

    /// Harness output stored as a clip passes the capture gate: a model that echoes a
    /// `.env` must not put the token into history.
    #[test]
    fn llm_output_is_filtered_before_it_is_stored() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::create_all(&conn);
        let mut config = crate::config::Config::default();
        // storing prunes, and pruning sweeps `<image_dir>/remote`: never the real one
        let scratch = std::env::temp_dir().join(format!("clipborg-llm-{}", std::process::id()));
        config.storage.image_dir = Some(scratch.join("images"));
        let token = format!("GITLAB_TOKEN=glpat-{}", "x".repeat(20));
        let out = route_result(&conn, &config, &token, true, false).unwrap();
        assert_eq!(out.entry_id, None);
        let rows = crate::db::list(&conn, &crate::db::ListFilter::default()).unwrap();
        assert!(rows.is_empty(), "{rows:?}");

        let out = route_result(&conn, &config, "a harmless answer", true, false).unwrap();
        let id = out.entry_id.expect("stored");
        assert_eq!(crate::db::get(&conn, id).unwrap().source, "llm");
        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// Output the filter refuses is neither stored nor copied, and the outcome says which
    /// rule refused it — the rule name only, so a caller can tell the user without
    /// repeating the secret.
    #[test]
    fn blocked_llm_output_is_never_copied() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::create_all(&conn);
        let config = crate::config::Config::default();
        let token = format!("GITLAB_TOKEN=glpat-{}", "x".repeat(20));
        // copy requested, insert not: the gate used to sit on the insert path only
        let out = route_result(&conn, &config, &token, false, true).unwrap();
        assert!(!out.copied);
        assert_eq!(out.entry_id, None);
        assert_eq!(out.blocked, Some("gitlab-pat"));

        let mut config = crate::config::Config::default();
        config.filters.content_regex = vec!["^forbidden".into()];
        let out = route_result(&conn, &config, "forbidden fruit", false, true).unwrap();
        assert!(!out.copied);
        assert_eq!(out.blocked, Some("filtered"));
    }
}
