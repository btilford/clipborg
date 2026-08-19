use anyhow::{Context, Result, anyhow};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::actions::Action;

/// The override layer, always alongside the base file. One well-known name rather than a
/// `conf.d/` directory: there is exactly one override layer, so there is no ordering
/// question a directory would answer.
const LOCAL_FILE: &str = "config.local.toml";

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Terminal emulator for `terminal`-mode actions. Falls back to `$TERMINAL`,
    /// then `ghostty`. Does not affect `open`-mode actions — those go through
    /// xdg-open, which picks a terminal from the mimeapps/xdg-terminals config.
    pub terminal: Option<String>,
    pub storage: Storage,
    pub retention: Retention,
    pub capture: Capture,
    pub filters: Filters,
    pub actions: Vec<Action>,
    pub theme: ThemeConfig,
    pub features: Features,
    pub tui: TuiConfig,
    pub llm: crate::llm::LlmConfig,
}

/// What's switched on. **Global by construction** — every one of these is a capability a user
/// would name, so every one has to be visible to both front-ends. The terminal-only knobs live
/// in `[tui]`; nothing here belongs there.
///
/// Defaults are all-on: an empty config behaves exactly as clipborg did before this section
/// existed.
///
/// Turning a feature off is **subtractive, not an error**. The config that mentions a disabled
/// feature still loads, and `validate` skips the checks that only matter when it's on. That is
/// what lets one committed base config describe every machine while the local layer switches
/// off whatever *this* machine lacks — see `PLAN-config-features.md`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Features {
    /// Vim/nvim register ingest. The capability, not the presentation: the terminal surfaces
    /// it as the `R` popup and the quickshell dialog as a tab, and each decides that for
    /// itself. Off means neither offers it.
    pub registers: bool,
    pub pinning: bool,
    /// The action menu. Off means `[[actions]]` is ignored entirely.
    pub actions: bool,
    /// App/content/title blocklists. Off means the user's own lists are ignored.
    ///
    /// It does NOT disable the two protections clipborg applies on its own behalf: a
    /// password manager's offer is never read, and `filters.skip_secrets` still drops a
    /// clip that is literally a forge token. Both have their own switch — the second is
    /// `skip_secrets = false` — so turning either off stays an explicit act rather than a
    /// side effect of disabling a feature.
    pub filters: bool,
    pub llm: LlmFeatures,
}

impl Default for Features {
    fn default() -> Self {
        Self {
            registers: true,
            pinning: true,
            actions: true,
            filters: true,
            llm: LlmFeatures::default(),
        }
    }
}

/// The LLM cluster. Its own table rather than five `llm_*` keys — it is the one group big
/// enough that a flat namespace would just be a prefix repeated five times.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmFeatures {
    /// Master switch. Off hides every LLM affordance in both front-ends, whatever the
    /// sub-flags say.
    pub enabled: bool,
    /// Subprocess backends (`[[llm.harnesses]]`).
    pub harnesses: bool,
    /// HTTPS providers (`[[llm.providers]]`).
    pub api: bool,
    pub tmux: bool,
    pub foreground: bool,
    /// Open the composed prompt in `$EDITOR` before sending.
    pub edit_before_send: bool,
    /// The runtime backend override. Off means a prompt always runs on the backend it
    /// configures, and no picker is offered.
    pub backend_picker: bool,
}

impl Default for LlmFeatures {
    fn default() -> Self {
        Self {
            enabled: true,
            harnesses: true,
            api: true,
            tmux: true,
            foreground: true,
            edit_before_send: true,
            backend_picker: true,
        }
    }
}

/// A content-type tab in the TUI's tab bar, as config spells it. Every field but `id` is
/// optional, so changing one thing about a builtin tab doesn't mean restating the whole tab:
///
/// ```toml
/// [[tui.tabs]]
/// id = "colors"
/// enabled = false     # drop the tab
///
/// [[tui.tabs]]
/// id = "urls"
/// label = "links"     # keep its categories and by_host, rename it
/// ```
///
/// An unrecognized `id` appends a new tab, which then needs `label` and `categories` — there
/// is no builtin to inherit them from.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Tab {
    pub id: String,
    pub label: Option<String>,
    /// Comma-list of entry categories; `""` means all of them. Some tabs span several —
    /// "images" is a pasted bitmap *and* a path to an image file, which are different
    /// categories but the same thing to a user.
    pub categories: Option<String>,
    /// Group this tab's entries by hostname (the urls tab).
    pub by_host: Option<bool>,
    /// Unset = on. `false` removes the tab.
    pub enabled: Option<bool>,
}

/// A tab with every field settled: what the list pane actually draws. Separate from `Tab`
/// because config's job is to say what *changes*, and a renderer's job needs it all resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedTab {
    pub id: String,
    pub label: String,
    pub categories: String,
    pub by_host: bool,
}

/// The TUI's tab bar, before config has its say. Was a `const TABS` in `src/tui/`; it lives
/// here now only so that config can override it, not because anything outside the terminal
/// reads it.
///
/// There is no registers tab: the terminal reaches live nvim registers through the `R` popup,
/// which is a different thing from clipboard history and renders nothing like it. The
/// quickshell dialog does surface them as a tab — that is its own UX call, made in its own
/// QML. What the two front-ends must agree on is `[features] registers`, the capability.
fn builtin_tabs() -> Vec<ResolvedTab> {
    let tab = |id: &str, label: &str, categories: &str| ResolvedTab {
        id: id.into(),
        label: label.into(),
        categories: categories.into(),
        by_host: false,
    };
    vec![
        tab("all", "all", ""),
        tab("text", "📝 text", "text"),
        tab("code", "💻 code", "code"),
        ResolvedTab {
            by_host: true,
            ..tab("urls", "🔗 urls", "url")
        },
        tab("images", "🖼 images", "image,image-path"),
        tab("files", "🗂 files", "files,file-path"),
        tab("colors", "🎨 colors", "color"),
        tab("emails", "✉ emails", "email"),
    ]
}

/// Settings only the terminal front-end reads.
///
/// The line between this and the global sections is **capability vs. presentation**. A global
/// section says what clipborg *can do* — what it captures, what backends exist, what features
/// are on — and both front-ends honour it (the quickshell dialog gets it over IPC, since it
/// never reads this file). `[tui]` says what the terminal *draws*, and nothing outside the
/// terminal has any business reading it.
///
/// The tab bar is presentation, so it lives here. The quickshell dialog has its own tab bar in
/// its own QML — that is *its* UX, not a copy of this one. What the two genuinely share is
/// `[features]`: whether register ingest is on at all is a capability, and both must agree on
/// it. Whether registers are reached by a tab or by a keypress is each front-end's own call.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct TuiConfig {
    pub icons: Icons,
    /// Overrides and additions to the builtin content-type tabs.
    pub tabs: Vec<Tab>,
}

/// App glyphs for the TUI list. **Terminal-only, by design.** A glyph is a workaround for
/// a terminal not being able to draw a real icon — the quickshell dialog (and any future
/// GUI) resolves the actual app icon from the platform and must not read this. Hence
/// `[tui.icons]` rather than a top-level section.
///
/// The builtin table (`tui/appicon.rs`) covers common apps; this extends and overrides it,
/// since no builtin table will ever know every app.
///
/// ```toml
/// [tui.icons]
/// fallback = ""          # glyph for apps with no match; "" renders nothing
///
/// [tui.icons.apps]
/// zed = ""          # bare app_id
/// "com.example.Thing" = "🦀"  # reverse-DNS id: matched on its most specific segment,
///                             # so `thing = "🦀"` is equivalent
/// ```
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Icons {
    /// app id -> glyph. Keys are normalized the same way app_class is, so a bare id and
    /// its reverse-DNS form are the same key.
    pub apps: std::collections::HashMap<String, String>,
    /// Glyph for an app with no builtin and no override. `None` keeps the builtin
    /// generic-window glyph; `Some("")` renders nothing at all.
    pub fallback: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Storage {
    pub db_path: Option<PathBuf>,
    pub image_dir: Option<PathBuf>,
    pub max_text_bytes: usize,
}

impl Default for Storage {
    fn default() -> Self {
        Self {
            db_path: None,
            image_dir: None,
            max_text_bytes: 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Retention {
    pub max_text_entries: u64,
    pub max_image_entries: u64,
    pub max_file_entries: u64,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            max_text_entries: 5000,
            max_image_entries: 10,
            max_file_entries: 10,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Capture {
    pub dedup_window_secs: i64,
    /// Which kinds the daemon ingests. These live here rather than in `[features]` so that
    /// every statement about capture is in the one section — a `[features] capture_images`
    /// would split the subject across two tables to satisfy a naming scheme.
    pub text: bool,
    pub images: bool,
    pub files: bool,
    /// **macOS only, and it really is a poll.** `NSPasteboard` has no change notification —
    /// none, not a private one — so the daemon asks `changeCount` on a timer. Wayland gets a
    /// real selection event and ignores this value entirely.
    ///
    /// Lower means a clip is noticed sooner and is less likely to be missed if an app replaces
    /// the clipboard twice in quick succession; higher means fewer wakeups. `changeCount` is an
    /// integer read, not a content read, so the cost is small either way.
    pub poll_interval_ms: u64,
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            dedup_window_secs: 5,
            text: true,
            images: true,
            files: true,
            poll_interval_ms: 400,
        }
    }
}

impl Capture {
    /// Whether an offer of this mime may be ingested. Applied to the offered mime *list*
    /// before one is chosen, not to the choice afterwards: a clipboard that offers both
    /// `image/png` and `text/plain` with images switched off should still capture the text,
    /// and filtering after the fact would drop the whole offer instead.
    pub fn allows_mime(&self, mime: &str) -> bool {
        if mime.starts_with("image/") {
            self.images
        } else if mime == "text/uri-list" {
            self.files
        } else {
            self.text
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeConfig {
    /// Keep the warm ghostty bg/surface regardless of wallpaper (mirrors Theme.qml's warmBase).
    pub warm_base: bool,
    /// Pin the brand orange accent regardless of palette (mirrors Theme.qml's pinAccent).
    pub pin_accent: bool,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            warm_base: true,
            pin_accent: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filters {
    pub apps: Vec<String>,
    pub content_regex: Vec<String>,
    pub title_regex: Vec<String>,
    /// Drop clips matching a known credential shape (GitHub and GitLab token formats —
    /// see [`crate::secrets`]). On by default.
    ///
    /// Separate from `content_regex` rather than seeded into it, because that array
    /// replaces wholesale when a local config restates it: anyone adding one pattern of
    /// their own would silently delete every built-in. This is a switch, not a list.
    pub skip_secrets: bool,
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            apps: Vec::new(),
            content_regex: Vec::new(),
            title_regex: Vec::new(),
            skip_secrets: true,
        }
    }
}

impl Config {
    /// Base config plus the machine-local override next to it. Both optional; neither
    /// present is `Config::default()`.
    pub fn load() -> Result<Self> {
        let base = base_path()?;
        let local = base.with_file_name(LOCAL_FILE);
        Self::load_layered(&[base, local])
    }

    /// Split out so tests can drive it with temp paths — the merge rules are the thing
    /// worth testing, and they shouldn't need a home directory to exercise.
    ///
    /// Layers apply in order: later files override earlier ones. Missing files are skipped.
    pub fn load_layered(paths: &[PathBuf]) -> Result<Self> {
        let mut layers: Vec<(&Path, toml::Value)> = Vec::new();
        for path in paths {
            if !path.exists() {
                continue;
            }
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            let value =
                toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
            layers.push((path.as_path(), value));
        }
        if layers.is_empty() {
            return Ok(Self::default());
        }

        let mut merged = toml::Value::Table(toml::Table::new());
        for (_, value) in &layers {
            merged = merge(merged, value.clone());
        }

        // Features are read *before* expansion, and drive it. They have to be: expansion
        // treats an unset `${VAR}` as a hard error, so without this a base config naming
        // `${ANTHROPIC_API_KEY}` could not be loaded on a machine that has no such key —
        // even by a local layer that switches the api backend off. That is precisely the
        // machine the layering exists to serve, so "off" has to mean "not even expanded".
        //
        // They are plain bools, so they need no expansion themselves.
        let features: Features = merged
            .get("features")
            .cloned()
            .map(toml::Value::try_into)
            .transpose()
            .map_err(|e: toml::de::Error| attribute(&e.to_string(), &layers))?
            .unwrap_or_default();

        let skip = disabled_paths(&features);
        expand_env(&mut merged, "", &skip, &|name| std::env::var(name).ok())?;

        // Deserializing the *merged* value keeps `deny_unknown_fields` working, at the cost
        // of losing which file a bad key came from. `attribute` puts that back.
        let mut config: Config = merged
            .try_into()
            .map_err(|e: toml::de::Error| attribute(&e.to_string(), &layers))?;
        // `[features.llm]` is a different section from `[llm]`, but every gate it controls is
        // resolved inside `LlmConfig`. Hand it over once, here, so no caller has to remember
        // to consult both.
        config.llm.features = config.features.llm.clone();
        config.llm.validate()?;
        Ok(config)
    }

    pub fn db_path(&self) -> Result<PathBuf> {
        if let Some(p) = &self.storage.db_path {
            return Ok(p.clone());
        }
        Ok(data_dir()?.join("db.sqlite3"))
    }

    pub fn image_dir(&self) -> Result<PathBuf> {
        if let Some(p) = &self.storage.image_dir {
            return Ok(p.clone());
        }
        Ok(data_dir()?.join("images"))
    }

    /// The TUI's tab bar: builtins with `[[tui.tabs]]` merged in by id, minus the ones
    /// switched off. Always at least one tab — emptying the bar entirely is taken as a
    /// mistake rather than a request, since there would be nothing left to draw.
    ///
    /// Field-wise merge rather than the whole-element replace `merged_actions` does, because a
    /// tab override is nearly always about *one* thing — rename this, drop that — and an
    /// `Action` override has to restate the action anyway to be a legal `Action`.
    pub fn tabs(&self) -> Vec<ResolvedTab> {
        let mut tabs = builtin_tabs();
        let mut disabled: Vec<&str> = Vec::new();

        for user in &self.tui.tabs {
            if user.enabled == Some(false) {
                disabled.push(&user.id);
                continue;
            }
            match tabs.iter_mut().find(|t| t.id == user.id) {
                Some(tab) => {
                    if let Some(label) = &user.label {
                        tab.label = label.clone();
                    }
                    if let Some(categories) = &user.categories {
                        tab.categories = categories.clone();
                    }
                    if let Some(by_host) = user.by_host {
                        tab.by_host = by_host;
                    }
                }
                // A new id has no builtin to inherit from, so it stands on what it states.
                None => tabs.push(ResolvedTab {
                    id: user.id.clone(),
                    label: user.label.clone().unwrap_or_else(|| user.id.clone()),
                    categories: user.categories.clone().unwrap_or_default(),
                    by_host: user.by_host.unwrap_or(false),
                }),
            }
        }

        tabs.retain(|t| !disabled.contains(&t.id.as_str()));
        if tabs.is_empty() {
            tabs.push(ResolvedTab {
                id: "all".into(),
                label: "all".into(),
                categories: String::new(),
                by_host: false,
            });
        }
        tabs
    }

    /// Built-in actions with `[[actions]]` overrides/additions from config merged in.
    /// Empty when the feature is off — the config is ignored, not rejected.
    pub fn all_actions(&self) -> Vec<Action> {
        if !self.features.actions {
            return Vec::new();
        }
        crate::actions::merged_actions(&self.actions)
    }

    /// Actions applicable to a specific entry (filtered by category).
    pub fn actions_for(&self, entry: &crate::db::Entry) -> Vec<Action> {
        let all = self.all_actions();
        crate::actions::applicable(&all, entry)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Compiled blocklists, or nothing at all when the feature is off. Still compiles the
    /// regexes when it's on, so a bad pattern is a load error either way it's used.
    pub fn compiled_filters(&self) -> Result<CompiledFilters> {
        // The built-in credential shapes are not part of the `filters` feature: that flag
        // governs the user's own blocklists, and a token is not something anyone meant to
        // keep. `skip_secrets = false` is the way to turn this off.
        let secrets = if self.filters.skip_secrets {
            crate::secrets::PATTERNS.iter().map(LazySecret::new).collect()
        } else {
            Vec::new()
        };
        if !self.features.filters {
            return Ok(CompiledFilters {
                secrets,
                ..CompiledFilters::default()
            });
        }
        let compile = |pats: &[String]| -> Result<Vec<Regex>> {
            pats.iter()
                .map(|p| Regex::new(p).with_context(|| format!("invalid filter regex: {p}")))
                .collect()
        };
        Ok(CompiledFilters {
            apps: self.filters.apps.clone(),
            content: compile(&self.filters.content_regex)?,
            title: compile(&self.filters.title_regex)?,
            secrets,
        })
    }
}

#[derive(Default)]
pub struct CompiledFilters {
    pub apps: Vec<String>,
    pub content: Vec<Regex>,
    pub title: Vec<Regex>,
    /// Built-in credential shapes. Compiled on demand — see [`LazySecret`].
    pub secrets: Vec<LazySecret>,
}

impl CompiledFilters {
    pub fn blocks_app(&self, app: &str) -> bool {
        self.apps.iter().any(|a| a.eq_ignore_ascii_case(app))
    }
    pub fn blocks_title(&self, title: &str) -> bool {
        self.title.iter().any(|r| r.is_match(title))
    }
    pub fn blocks_content(&self, content: &str) -> bool {
        self.content.iter().any(|r| r.is_match(content))
    }
    /// The id of the first built-in credential shape `content` matches, if any.
    ///
    /// Returns the id rather than a bool so the caller can say *which* shape it was
    /// without ever touching the content — a log line naming the clip would recreate the
    /// leak the filter exists to prevent.
    ///
    /// The lowercase copy is made once here rather than once per pattern, and only when
    /// there is a case-insensitive pattern to serve.
    pub fn secret_shape(&self, content: &str) -> Option<&'static str> {
        if self.secrets.is_empty() {
            return None;
        }
        let lowered = if self.secrets.iter().any(|s| s.pattern.fold_case) {
            content.to_lowercase()
        } else {
            String::new()
        };
        self.secrets
            .iter()
            .find(|s| s.matches(content, &lowered))
            .map(|s| s.pattern.id)
    }
}

/// A built-in credential pattern whose regex is compiled the first time a clip could
/// plausibly match it.
///
/// Compiling all ~110 patterns eagerly measured 150 ms, which is unnoticeable once in a
/// daemon and unacceptable in `clipborg insert` — the nvim yank hook runs it on every `y`.
/// The literal prefilter answers "could this match" without touching a regex engine, so
/// ordinary text compiles nothing; a clip that does carry a token pays for exactly the one
/// pattern it tripped.
///
/// A pattern that fails to compile is treated as non-matching and reported once, rather
/// than failing the capture: `secrets::tests::every_pattern_compiles` is what actually
/// guarantees the table is valid, and losing a whole clip at runtime over a bad regex
/// would be a worse trade than losing one rule.
#[derive(Debug)]
pub struct LazySecret {
    pattern: &'static crate::secrets::SecretPattern,
    compiled: std::sync::OnceLock<Option<Regex>>,
}

impl LazySecret {
    fn new(pattern: &'static crate::secrets::SecretPattern) -> Self {
        Self {
            pattern,
            compiled: std::sync::OnceLock::new(),
        }
    }

    fn matches(&self, content: &str, lowered: &str) -> bool {
        if !self.pattern.could_match(content, lowered) {
            return false;
        }
        self.compiled
            .get_or_init(|| match Regex::new(self.pattern.regex) {
                Ok(re) => Some(re),
                Err(e) => {
                    tracing::warn!(rule = self.pattern.id, "built-in secret pattern is invalid: {e}");
                    None
                }
            })
            .as_ref()
            .is_some_and(|re| re.is_match(content))
    }
}

fn data_dir() -> Result<PathBuf> {
    Ok(crate::platform::data_dir()
        .context("no data dir")?
        .join("clipborg"))
}

/// `$CLIPBORG_CONFIG`, else the platform default (which honors `XDG_CONFIG_HOME` even on macOS —
/// see `platform::config_dir`). The local layer is always `config.local.toml` beside whatever
/// this resolves to.
fn base_path() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("CLIPBORG_CONFIG") {
        return Ok(PathBuf::from(p));
    }
    Ok(crate::platform::config_dir()
        .context("no config dir")?
        .join("clipborg/config.toml"))
}

/// Deep-merge `over` onto `under`. Three rules, in full:
///
/// 1. Tables merge recursively — setting one key leaves its siblings alone.
/// 2. Arrays of tables that all carry a string `id` merge **by that id**: a matching element
///    is merged field-wise, a new id is appended. This is the rule that makes a local file
///    worth having — changing one prompt's model should not mean restating every prompt.
/// 3. Every other array replaces. There is no id to key on and no way to guess between
///    "add" and "instead of", so take the predictable answer.
///
/// An explicitly empty array always replaces, which is how you clear a base array.
fn merge(under: toml::Value, over: toml::Value) -> toml::Value {
    use toml::Value::{Array, Table};
    match (under, over) {
        (Table(mut under), Table(over)) => {
            for (key, over_val) in over {
                let merged = match under.remove(&key) {
                    Some(under_val) => merge(under_val, over_val),
                    None => over_val,
                };
                under.insert(key, merged);
            }
            Table(under)
        }
        (Array(under), Array(over)) => {
            if !over.is_empty() && keyed_by_id(&under) && keyed_by_id(&over) {
                Array(merge_by_id(under, over))
            } else {
                Array(over)
            }
        }
        (_, over) => over,
    }
}

fn keyed_by_id(items: &[toml::Value]) -> bool {
    items
        .iter()
        .all(|v| v.get("id").and_then(toml::Value::as_str).is_some())
}

fn merge_by_id(under: Vec<toml::Value>, over: Vec<toml::Value>) -> Vec<toml::Value> {
    let id_of = |v: &toml::Value| {
        v.get("id")
            .and_then(toml::Value::as_str)
            .map(str::to_string)
    };
    let mut out = under;
    for over_val in over {
        let id = id_of(&over_val);
        match out.iter_mut().find(|u| id_of(u) == id) {
            Some(slot) => *slot = merge(slot.clone(), over_val),
            None => out.push(over_val),
        }
    }
    out
}

/// Expand `${VAR}` in every string of the merged value. Strings-everywhere rather than a
/// list of secret-ish fields: `db_path = "${XDG_DATA_HOME}/clipborg"` is a legitimate want,
/// and "strings expand, `$$` escapes" is one sentence where a field list goes stale.
///
/// `at` is the key path, used only for error messages. `lookup` is injected so tests don't
/// have to mutate the process environment.
/// Config subtrees belonging to a switched-off feature. Their strings are left exactly as
/// written — an unexpanded `${VAR}` in one is inert, because nothing reads it.
///
/// This is a short, closed list rather than a general rule because the alternative is worse:
/// the only other way to let a base config name a key this machine hasn't got is to stop
/// treating an unset variable as an error, and that trades a loud failure at startup for a
/// silent empty `Authorization` header and a 401 three layers down.
fn disabled_paths(features: &Features) -> Vec<&'static str> {
    let mut skip = Vec::new();
    if !features.actions {
        skip.push("actions");
    }
    if !features.filters {
        skip.push("filters");
    }
    if !features.llm.enabled {
        skip.push("llm");
        return skip; // the master switch subsumes the rest
    }
    if !features.llm.api {
        skip.push("llm.providers");
    }
    if !features.llm.harnesses {
        skip.push("llm.harnesses");
    }
    skip
}

/// Whether `at` names a key inside one of the disabled subtrees. Prefix match on a key path,
/// so `llm.providers` covers `llm.providers[0].api_key`.
fn is_skipped(at: &str, skip: &[&str]) -> bool {
    skip.iter().any(|prefix| {
        at == *prefix
            || at
                .strip_prefix(*prefix)
                .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
    })
}

fn expand_env(
    value: &mut toml::Value,
    at: &str,
    skip: &[&str],
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    if is_skipped(at, skip) {
        return Ok(());
    }
    match value {
        toml::Value::Table(table) => {
            for (key, child) in table.iter_mut() {
                let path = if at.is_empty() {
                    key.clone()
                } else {
                    format!("{at}.{key}")
                };
                expand_env(child, &path, skip, lookup)?;
            }
        }
        toml::Value::Array(items) => {
            for (i, child) in items.iter_mut().enumerate() {
                expand_env(child, &format!("{at}[{i}]"), skip, lookup)?;
            }
        }
        toml::Value::String(s) => *s = expand_str(s, at, lookup)?,
        _ => {}
    }
    Ok(())
}

/// `${VAR}` → its value; `$${` → a literal `${` (action templates and filter regexes are
/// strings too, so they need a way out).
///
/// An unset variable is a hard error. That is the whole reason to expand at load: a missing
/// `ANTHROPIC_API_KEY` must fail here, not become an empty `Authorization` header and a 401
/// three layers down.
fn expand_str(s: &str, at: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Result<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(dollar) = rest.find('$') {
        out.push_str(&rest[..dollar]);
        let tail = &rest[dollar..];
        if let Some(after) = tail.strip_prefix("$${") {
            out.push_str("${");
            rest = after;
        } else if let Some(after) = tail.strip_prefix("${") {
            let end = after
                .find('}')
                .with_context(|| format!("`{at}`: unterminated `${{` in {s:?}"))?;
            let name = &after[..end];
            let value = lookup(name).ok_or_else(|| anyhow!("`{at}` references unset `{name}`"))?;
            out.push_str(&value);
            rest = &after[end + 1..];
        } else {
            out.push('$');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// Name the file a bad key came from. The common failure is a typo in the local file, and
/// "unknown field `icon`" with no path is a bad way to learn that.
fn attribute(msg: &str, layers: &[(&Path, toml::Value)]) -> anyhow::Error {
    let Some(field) = msg
        .split_once("unknown field `")
        .and_then(|(_, rest)| rest.split_once('`'))
        .map(|(name, _)| name)
    else {
        return anyhow!("{msg}");
    };

    let mut hits = Vec::new();
    for (path, value) in layers {
        let mut paths = Vec::new();
        find_key(value, field, "", &mut paths);
        hits.extend(
            paths
                .into_iter()
                .map(|key_path| format!("{} ({key_path})", path.display())),
        );
    }
    if hits.is_empty() {
        anyhow!("{msg}")
    } else {
        anyhow!("{msg}\n  in: {}", hits.join(", "))
    }
}

/// Every key path in `value` whose final segment is `field`.
fn find_key(value: &toml::Value, field: &str, at: &str, out: &mut Vec<String>) {
    let child_path = |key: &str| {
        if at.is_empty() {
            key.to_string()
        } else {
            format!("{at}.{key}")
        }
    };
    match value {
        toml::Value::Table(table) => {
            for (key, child) in table {
                let path = child_path(key);
                if key == field {
                    out.push(path.clone());
                }
                find_key(child, field, &path, out);
            }
        }
        toml::Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                find_key(child, field, &format!("{at}[{i}]"), out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../examples/config.toml");

    /// The shipped example must still parse. `deny_unknown_fields` makes this catch the
    /// example going stale: a renamed or deleted key fails here rather than silently
    /// doing nothing in a user's config.
    #[test]
    fn example_config_parses() {
        let config: Config =
            toml::from_str(EXAMPLE).expect("examples/config.toml must parse into Config");
        // And must be a config the loader would actually accept — an example that
        // documents an illegal combination is worse than no example.
        config
            .llm
            .validate()
            .expect("examples/config.toml must validate");
    }

    /// The example must document *every* key the code reads — the other direction of
    /// drift, where a new key is added and the example never learns about it.
    ///
    /// Serializing `Config::default()` wouldn't be enough: the toml serializer omits
    /// `None`, so every `Option` key would vanish from the expectation. Hence a
    /// fully-populated value — its serialization is exactly the set of key paths a
    /// config file can contain.
    #[test]
    fn example_config_documents_every_key() {
        let expected = toml::Value::try_from(fully_populated()).unwrap();
        let actual: toml::Value = toml::from_str(EXAMPLE).unwrap();

        let mut missing = Vec::new();
        walk(&expected, &actual, "", &mut missing);
        assert!(
            missing.is_empty(),
            "examples/config.toml is missing keys that clipborg reads: {missing:?}"
        );
    }

    /// Recurse the expected key tree, recording paths absent from the example.
    /// For arrays of tables ([[actions]] etc.) the entries are checked as a union:
    /// each field need only appear on *some* entry. It can't be "the first entry
    /// shows everything" — mutually exclusive keys (a prompt's `harness` and `api`)
    /// can never appear on the same one.
    fn walk(expected: &toml::Value, actual: &toml::Value, path: &str, missing: &mut Vec<String>) {
        match (expected, actual) {
            (toml::Value::Table(exp), toml::Value::Table(act)) => {
                for (k, v) in exp {
                    let child = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    match act.get(k) {
                        Some(a) => walk(v, a, &child, missing),
                        None => missing.push(child),
                    }
                }
            }
            (toml::Value::Array(exp), toml::Value::Array(act)) => {
                let Some(e) = exp.first() else { return };
                if act.is_empty() {
                    missing.push(format!("{path}[0]"));
                    return;
                }
                let union = act
                    .iter()
                    .fold(toml::Value::Table(toml::Table::new()), |acc, entry| {
                        merge(acc, entry.clone())
                    });
                walk(e, &union, path, missing);
            }
            // A leaf present in both: the example documents it. Values may differ freely.
            _ => {}
        }
    }

    // --- layering ---------------------------------------------------------------------

    /// Write the given layers to a scratch dir and load them. `files` are (name, contents);
    /// a `None` body means "this layer doesn't exist", which is a case the loader must
    /// tolerate on either side.
    fn load_files(files: &[(&str, Option<&str>)]) -> Result<Config> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);

        let dir = std::env::temp_dir().join(format!(
            "clipborg-cfg-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let paths: Vec<PathBuf> = files
            .iter()
            .map(|(name, body)| {
                let path = dir.join(name);
                if let Some(body) = body {
                    std::fs::write(&path, body).unwrap();
                }
                path
            })
            .collect();

        let loaded = Config::load_layered(&paths);
        std::fs::remove_dir_all(&dir).ok();
        loaded
    }

    fn layered(base: &str, local: &str) -> Result<Config> {
        load_files(&[
            ("config.toml", Some(base)),
            ("config.local.toml", Some(local)),
        ])
    }

    #[test]
    fn tables_merge_key_by_key() {
        let cfg = layered(
            r#"
            terminal = "ghostty"
            [storage]
            db_path = "/base/db.sqlite3"
            max_text_bytes = 1000
            "#,
            r#"
            [storage]
            max_text_bytes = 2000000
            "#,
        )
        .unwrap();

        assert_eq!(cfg.storage.max_text_bytes, 2_000_000);
        // Siblings of the overridden key, and sections the local file never mentions, survive.
        assert_eq!(
            cfg.storage.db_path.unwrap().to_str().unwrap(),
            "/base/db.sqlite3"
        );
        assert_eq!(cfg.terminal.as_deref(), Some("ghostty"));
    }

    #[test]
    fn arrays_of_tables_merge_by_id() {
        let cfg = layered(
            r#"
            [[actions]]
            id = "open"
            label = "Open"
            mode = "exec"
            template = ["xdg-open", "{content}"]

            [[actions]]
            id = "edit"
            label = "Edit"
            mode = "terminal"
            template = ["nvim", "{file}"]
            "#,
            r#"
            # Change one field of one element...
            [[actions]]
            id = "edit"
            template = ["hx", "{file}"]

            # ...and add a new one.
            [[actions]]
            id = "mine"
            label = "Mine"
            mode = "exec"
            template = ["true"]
            "#,
        )
        .unwrap();

        let by_id = |id: &str| cfg.actions.iter().find(|a| a.id == id).unwrap();

        // Matching id: named fields override, unnamed ones survive.
        assert_eq!(by_id("edit").template, vec!["hx", "{file}"]);
        assert_eq!(by_id("edit").label, "Edit");
        // New id appends; base-only elements are untouched.
        assert_eq!(by_id("mine").label, "Mine");
        assert_eq!(by_id("open").template, vec!["xdg-open", "{content}"]);
        assert_eq!(cfg.actions.len(), 3);
    }

    #[test]
    fn plain_arrays_replace() {
        let cfg = layered(
            r#"
            [filters]
            apps = ["keepassxc", "1password"]
            "#,
            r#"
            [filters]
            apps = ["bitwarden"]
            "#,
        )
        .unwrap();

        assert_eq!(cfg.filters.apps, vec!["bitwarden"]);
    }

    /// The escape hatch from merge-by-id: an explicitly empty array clears the base's.
    #[test]
    fn empty_array_clears() {
        let cfg = layered(
            r#"
            [[actions]]
            id = "open"
            label = "Open"
            mode = "exec"
            template = ["xdg-open", "{content}"]
            "#,
            "actions = []",
        )
        .unwrap();

        assert!(cfg.actions.is_empty());
    }

    #[test]
    fn either_layer_alone_is_enough() {
        let base_only = load_files(&[
            ("config.toml", Some("terminal = \"kitty\"")),
            ("config.local.toml", None),
        ])
        .unwrap();
        assert_eq!(base_only.terminal.as_deref(), Some("kitty"));

        let local_only = load_files(&[
            ("config.toml", None),
            ("config.local.toml", Some("terminal = \"wezterm\"")),
        ])
        .unwrap();
        assert_eq!(local_only.terminal.as_deref(), Some("wezterm"));

        let neither = load_files(&[("config.toml", None), ("config.local.toml", None)]).unwrap();
        assert_eq!(neither.terminal, None);
    }

    // --- tabs -------------------------------------------------------------------------

    fn tabs_of(toml: &str) -> Vec<String> {
        let cfg: Config = toml::from_str(toml).unwrap();
        cfg.tabs().into_iter().map(|t| t.id).collect()
    }

    #[test]
    fn tabs_default_to_the_builtin_bar() {
        assert_eq!(
            tabs_of(""),
            [
                "all", "text", "code", "urls", "images", "files", "colors", "emails"
            ]
        );
    }

    /// The point of the optional fields: change one thing about a tab without restating it.
    #[test]
    fn a_tab_override_merges_field_wise() {
        let cfg: Config = toml::from_str(
            r#"
            [[tui.tabs]]
            id = "urls"
            label = "links"
            "#,
        )
        .unwrap();
        let urls = cfg.tabs().into_iter().find(|t| t.id == "urls").unwrap();
        assert_eq!(urls.label, "links");
        // Untouched fields survive — this is what a whole-element replace would have lost.
        assert_eq!(urls.categories, "url");
        assert!(urls.by_host);
    }

    #[test]
    fn a_tab_can_be_switched_off_and_a_new_one_appended() {
        let ids = tabs_of(
            r#"
            [[tui.tabs]]
            id = "colors"
            enabled = false

            [[tui.tabs]]
            id = "notes"
            label = "📓 notes"
            categories = "text,code"
            "#,
        );
        assert!(!ids.contains(&"colors".to_string()));
        assert_eq!(ids.last().unwrap(), "notes");
    }

    /// Emptying the bar entirely leaves nothing to draw, so it's read as a mistake rather
    /// than a request.
    #[test]
    fn the_tab_bar_is_never_empty() {
        let every_builtin = builtin_tabs()
            .iter()
            .map(|t| format!("[[tui.tabs]]\nid = \"{}\"\nenabled = false\n", t.id))
            .collect::<String>();
        assert_eq!(tabs_of(&every_builtin), ["all"]);
    }

    // --- features ---------------------------------------------------------------------

    #[test]
    fn features_default_to_all_on() {
        let cfg = Config::default();
        assert!(cfg.features.registers && cfg.features.pinning);
        assert!(cfg.features.actions && cfg.features.filters);
        assert!(cfg.features.llm.enabled && cfg.features.llm.api);
        assert!(cfg.capture.text && cfg.capture.images && cfg.capture.files);
    }

    /// Off means "ignored", not "rejected" — and not "hidden but still applied".
    #[test]
    fn disabling_actions_and_filters_empties_them() {
        let cfg: Config = toml::from_str(
            r#"
            [features]
            actions = false
            filters = false

            [filters]
            apps = ["keepassxc"]

            [[actions]]
            id = "mine"
            label = "Mine"
            mode = "exec"
            template = ["true"]
            "#,
        )
        .unwrap();

        assert!(cfg.all_actions().is_empty());
        // The blocklist is still *in* the config; it just stops blocking anything.
        assert_eq!(cfg.filters.apps, ["keepassxc"]);
        assert!(!cfg.compiled_filters().unwrap().blocks_app("keepassxc"));
    }

    #[test]
    fn secret_shapes_are_filtered_by_default() {
        let cfg = Config::default();
        let f = cfg.compiled_filters().unwrap();
        let token = format!("glpat-{}", "x".repeat(20));
        assert_eq!(f.secret_shape(&token), Some("gitlab-pat"));
        assert_eq!(f.secret_shape("GITLAB_TOKEN"), None);
    }

    #[test]
    fn disabling_the_filters_feature_does_not_disable_the_secret_shapes() {
        // `features.filters` governs the user's own blocklists. A token is not something
        // anyone meant to keep, so it survives that switch — see Features::filters.
        let cfg = load_files(&[(
            "config.toml",
            Some("[features]\nfilters = false\n[filters]\napps = [\"ghostty\"]\n"),
        )])
        .unwrap();
        let f = cfg.compiled_filters().unwrap();
        assert!(!f.blocks_app("ghostty"), "user list should be off");
        assert_eq!(
            f.secret_shape(&format!("ghp_{}", "a".repeat(36))),
            Some("github-pat")
        );
    }

    #[test]
    fn skip_secrets_false_is_the_way_to_turn_it_off() {
        let cfg =
            load_files(&[("config.toml", Some("[filters]\nskip_secrets = false\n"))]).unwrap();
        let f = cfg.compiled_filters().unwrap();
        assert_eq!(f.secret_shape(&format!("ghp_{}", "a".repeat(36))), None);
    }

    #[test]
    fn a_local_content_regex_does_not_wipe_the_built_in_shapes() {
        // The reason skip_secrets is a switch and not seeded entries in content_regex:
        // arrays replace wholesale, so this local file would have deleted every built-in.
        let cfg = load_files(&[
            (
                "config.toml",
                Some("[filters]\ncontent_regex = [\"^base$\"]\n"),
            ),
            (
                "config.local.toml",
                Some("[filters]\ncontent_regex = [\"^local$\"]\n"),
            ),
        ])
        .unwrap();
        let f = cfg.compiled_filters().unwrap();
        assert!(f.blocks_content("local"));
        assert!(!f.blocks_content("base"), "arrays replace wholesale");
        assert_eq!(
            f.secret_shape(&format!("glpat-{}", "x".repeat(20))),
            Some("gitlab-pat"),
            "built-ins must survive a local content_regex"
        );
    }

    /// A disabled kind's bytes must never be read, so the check happens on the offered mime
    /// list — and an offer carrying both an image and a text fallback still yields the text.
    #[test]
    fn capture_kinds_gate_by_mime() {
        let cfg: Config = toml::from_str("[capture]\nimages = false\n").unwrap();
        assert!(!cfg.capture.allows_mime("image/png"));
        assert!(cfg.capture.allows_mime("text/plain"));
        assert!(cfg.capture.allows_mime("text/uri-list"));

        let no_files: Config = toml::from_str("[capture]\nfiles = false\n").unwrap();
        assert!(!no_files.capture.allows_mime("text/uri-list"));
        assert!(no_files.capture.allows_mime("text/plain"));
    }

    /// The case the whole "subtractive" rule exists for, and the one that `validate` being
    /// feature-aware does *not* cover on its own: `${ENV}` expansion runs over the merged toml
    /// before anything is deserialized, and an unset variable is a hard error there.
    ///
    /// So a committed base config naming `${ANTHROPIC_API_KEY}` has to load on the laptop that
    /// has no such key — the local layer switches the api backend off, and the placeholder is
    /// then never expanded at all. Without this, that laptop simply could not load the shared
    /// config, which is the exact machine the layering was built to serve.
    #[test]
    fn a_disabled_features_env_placeholders_are_not_expanded() {
        let base = r#"
            [[llm.providers]]
            id = "anthropic"
            kind = "anthropic"
            api_key = "${NOPE_NOT_SET_ANYWHERE}"
            models = ["claude-opus-4-8"]
        "#;

        // Off: loads, and the unexpanded placeholder is inert because nothing reads it.
        let cfg = layered(base, "[features.llm]\napi = false\n").unwrap();
        assert!(cfg.llm.all_providers().is_empty());

        // On: the unset key is still a hard failure, exactly as before. Disabling a feature
        // must not become a way to smuggle a broken reference past the loader.
        let err = layered(base, "[features.llm]\napi = true\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("NOPE_NOT_SET_ANYWHERE"), "{err}");
    }

    /// The skip is a key-path prefix, so it has to cover the array elements under it without
    /// also swallowing a sibling that merely starts with the same letters.
    #[test]
    fn skipping_matches_whole_path_segments() {
        let skip = ["llm.providers"];
        assert!(is_skipped("llm.providers", &skip));
        assert!(is_skipped("llm.providers[0].api_key", &skip));
        assert!(!is_skipped("llm.prompts[0].file", &skip));
        assert!(!is_skipped("llm.providers_extra", &skip));
    }

    /// `[features.llm]` is a different section from `[llm]`, and the gates all resolve inside
    /// `LlmConfig` — so the loader has to hand it over, or every flag silently reads as on.
    #[test]
    fn load_hands_llm_features_to_the_llm_config() {
        let cfg = load_files(&[(
            "config.toml",
            Some("[features.llm]\napi = false\ntmux = false\n"),
        )])
        .unwrap();
        assert!(!cfg.llm.features.api);
        assert!(!cfg.llm.features.tmux);
        assert!(cfg.llm.features.enabled); // untouched flags keep their default
    }

    // --- ${ENV} expansion -------------------------------------------------------------
    //
    // Driven through `expand_env`'s injected lookup rather than the real environment: these
    // tests run in parallel in one process, and mutating the environment out from under the
    // other threads is exactly the kind of flake that isn't worth the fidelity.

    fn expand(s: &str, env: &[(&str, &str)]) -> Result<String> {
        let mut value = toml::Value::String(s.to_string());
        let lookup = |name: &str| {
            env.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        };
        expand_env(&mut value, "storage.db_path", &[], &lookup)?;
        Ok(value.as_str().unwrap().to_string())
    }

    #[test]
    fn env_placeholders_expand() {
        assert_eq!(
            expand("${HOME}/clipborg", &[("HOME", "/home/me")]).unwrap(),
            "/home/me/clipborg"
        );
        assert_eq!(
            expand("${A}-${B}", &[("A", "1"), ("B", "2")]).unwrap(),
            "1-2"
        );
        // A bare `$` is not a placeholder — regexes are full of them.
        assert_eq!(expand("^secret$", &[]).unwrap(), "^secret$");
    }

    #[test]
    fn double_dollar_is_a_literal_placeholder() {
        // What an action template needs to say "{content}"-style `${...}` through to a shell.
        assert_eq!(
            expand("$${NOT_ENV}", &[("NOT_ENV", "x")]).unwrap(),
            "${NOT_ENV}"
        );
    }

    #[test]
    fn unset_env_is_an_error_naming_the_key_path() {
        let err = expand("${NOPE_UNSET}", &[]).unwrap_err().to_string();
        assert!(
            err.contains("storage.db_path") && err.contains("NOPE_UNSET"),
            "error should name both the key path and the variable: {err}"
        );
    }

    /// Merged-value deserialization loses the file a bad key came from; the error must put
    /// it back, or a typo in the local file reads as a mystery.
    #[test]
    fn unknown_field_names_the_file_it_came_from() {
        let err = layered("terminal = \"ghostty\"", "[tui]\nicon = \"x\"\n")
            .unwrap_err()
            .to_string();

        assert!(err.contains("unknown field `icon`"), "{err}");
        assert!(err.contains("config.local.toml"), "{err}");
        assert!(
            !err.contains("in: ") || !err.contains("/config.toml ("),
            "{err}"
        );
    }

    /// A Config with every `Option` set and every collection non-empty, so serializing it
    /// yields the complete key surface. Values are irrelevant — only the shape is checked.
    fn fully_populated() -> Config {
        Config {
            terminal: Some("ghostty".into()),
            storage: Storage {
                db_path: Some("/tmp/db.sqlite3".into()),
                image_dir: Some("/tmp/images".into()),
                max_text_bytes: 1,
            },
            retention: Retention::default(),
            capture: Capture::default(),
            filters: Filters::default(),
            actions: vec![crate::actions::Action {
                id: "a".into(),
                label: "A".into(),
                categories: vec!["url".into()],
                template: vec!["true".into()],
                mode: crate::actions::ActionMode::Exec,
                cwd: Some("~".into()),
            }],
            theme: ThemeConfig::default(),
            features: Features::default(),
            tui: TuiConfig {
                icons: Icons {
                    apps: [("zed".to_string(), "z".to_string())].into_iter().collect(),
                    fallback: Some(String::new()),
                },
                tabs: vec![Tab {
                    id: "urls".into(),
                    label: Some("🔗 urls".into()),
                    categories: Some("url".into()),
                    by_host: Some(true),
                    enabled: Some(true),
                }],
            },
            llm: crate::llm::LlmConfig {
                default_harness: Some("h".into()),
                harnesses: vec![crate::llm::Harness {
                    id: "h".into(),
                    label: Some("H".into()),
                    argv: vec!["true".into()],
                    argv_tmux: Some(vec!["true".into()]),
                }],
                prompts: vec![crate::llm::Prompt {
                    id: "p".into(),
                    label: "P".into(),
                    file: "p.md".into(),
                    categories: vec!["text".into()],
                    harness: Some("h".into()),
                    api: None,
                    edit_before_send: false,
                    mode: Some(crate::llm::LlmMode::Capture),
                    copy_result: Some(true),
                    insert_result: Some(false),
                }],
                ..Default::default()
            },
        }
    }
}
