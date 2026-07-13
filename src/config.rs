use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::actions::Action;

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
    pub fn load() -> Result<Self> {
        let path = dirs::config_dir()
            .context("no XDG config dir")?
            .join("clipvault/config.toml");
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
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
        .join("clipvault"))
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
        toml::from_str::<Config>(EXAMPLE)
            .expect("examples/config.toml must parse into Config");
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
            "examples/config.toml is missing keys that clipvault reads: {missing:?}"
        );
    }

    /// Recurse the expected key tree, recording paths absent from the example.
    /// For arrays of tables ([[actions]] etc.) the first entry is representative —
    /// the example only needs to show each field once.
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
                if let (Some(e), Some(a)) = (exp.first(), act.first()) {
                    walk(e, a, path, missing);
                } else if !exp.is_empty() && act.is_empty() {
                    missing.push(format!("{path}[0]"));
                }
            }
            // A leaf present in both: the example documents it. Values may differ freely.
            _ => {}
        }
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
