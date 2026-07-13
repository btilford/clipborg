use anyhow::{Context, Result};
use regex::Regex;
use serde::Deserialize;
use std::path::PathBuf;

use crate::actions::Action;

#[derive(Debug, Clone, Deserialize, Default)]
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
    pub llm: crate::llm::LlmConfig,
}

#[derive(Debug, Clone, Deserialize)]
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

#[derive(Debug, Clone, Deserialize)]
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

#[derive(Debug, Clone, Deserialize)]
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

#[derive(Debug, Clone, Deserialize)]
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

#[derive(Debug, Clone, Deserialize, Default)]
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
