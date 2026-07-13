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
    pub tui: TuiConfig,
    pub llm: crate::llm::LlmConfig,
}

/// Settings only the terminal front-end reads.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct TuiConfig {
    pub icons: Icons,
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
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            dedup_window_secs: 5,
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

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Filters {
    pub apps: Vec<String>,
    pub content_regex: Vec<String>,
    pub title_regex: Vec<String>,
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
        expand_env(&mut merged, "", &|name| std::env::var(name).ok())?;

        // Deserializing the *merged* value keeps `deny_unknown_fields` working, at the cost
        // of losing which file a bad key came from. `attribute` puts that back.
        let config: Config = merged
            .try_into()
            .map_err(|e: toml::de::Error| attribute(&e.to_string(), &layers))?;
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

    /// Built-in actions with `[[actions]]` overrides/additions from config merged in.
    pub fn all_actions(&self) -> Vec<Action> {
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

    pub fn compiled_filters(&self) -> Result<CompiledFilters> {
        let compile = |pats: &[String]| -> Result<Vec<Regex>> {
            pats.iter()
                .map(|p| Regex::new(p).with_context(|| format!("invalid filter regex: {p}")))
                .collect()
        };
        Ok(CompiledFilters {
            apps: self.filters.apps.clone(),
            content: compile(&self.filters.content_regex)?,
            title: compile(&self.filters.title_regex)?,
        })
    }
}

pub struct CompiledFilters {
    pub apps: Vec<String>,
    pub content: Vec<Regex>,
    pub title: Vec<Regex>,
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
}

fn data_dir() -> Result<PathBuf> {
    Ok(dirs::data_dir()
        .context("no XDG data dir")?
        .join("clipborg"))
}

/// `$CLIPBORG_CONFIG`, else the XDG default. The local layer is always `config.local.toml`
/// beside whatever this resolves to.
fn base_path() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("CLIPBORG_CONFIG") {
        return Ok(PathBuf::from(p));
    }
    Ok(dirs::config_dir()
        .context("no XDG config dir")?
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
fn expand_env(
    value: &mut toml::Value,
    at: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    match value {
        toml::Value::Table(table) => {
            for (key, child) in table.iter_mut() {
                let path = if at.is_empty() {
                    key.clone()
                } else {
                    format!("{at}.{key}")
                };
                expand_env(child, &path, lookup)?;
            }
        }
        toml::Value::Array(items) => {
            for (i, child) in items.iter_mut().enumerate() {
                expand_env(child, &format!("{at}[{i}]"), lookup)?;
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
        expand_env(&mut value, "storage.db_path", &lookup)?;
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
            tui: TuiConfig {
                icons: Icons {
                    apps: [("zed".to_string(), "z".to_string())].into_iter().collect(),
                    fallback: Some(String::new()),
                },
            },
            llm: crate::llm::LlmConfig {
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
