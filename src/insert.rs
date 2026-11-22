//! Storing text that didn't come off the clipboard: `clipborg insert` (editor hooks) and the
//! IPC `insert` op (the GUI's `:save` of a command's output). One path, so both pass the same
//! gates the capture loop applies — a token piped into history by hand is still a token.

use anyhow::{Result, bail};
use rusqlite::Connection;

use crate::categorize;
use crate::cli::unlink_images;
use crate::config::Config;
use crate::db::{self, NewEntry};

#[derive(Debug, Default)]
pub struct Meta {
    pub source: String,
    pub file_path: Option<String>,
    pub filetype: Option<String>,
    pub line_range: Option<String>,
    pub register: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Inserted {
    Stored(i64),
    /// Not stored, and why: `"empty"`, a credential rule id, or `"filtered"`.
    Skipped(&'static str),
}

pub fn insert_text(
    conn: &Connection,
    config: &Config,
    content: String,
    meta: Meta,
) -> Result<Inserted> {
    if content.trim().is_empty() {
        return Ok(Inserted::Skipped("empty"));
    }
    if content.len() > config.storage.max_text_bytes {
        bail!("content exceeds max_text_bytes");
    }
    let filters = config.compiled_filters()?;
    // Same gate as the clipboard path, and in the same order: the named reason beats the
    // silent one.
    if let Some(rule) = filters.secret_shape(&content) {
        tracing::info!(rule, "skipping: content is a credential");
        return Ok(Inserted::Skipped(rule));
    }
    if filters.blocks_content(&content) {
        return Ok(Inserted::Skipped("filtered"));
    }
    let entry = NewEntry {
        hash: blake3::hash(content.as_bytes()).to_hex().to_string(),
        kind: "text".into(),
        category: categorize::categorize_text(&content, meta.filetype.as_deref()).into(),
        preview: categorize::preview_of(&content, 120),
        content: Some(content),
        source: meta.source,
        file_path: meta.file_path,
        filetype: meta.filetype,
        line_range: meta.line_range,
        register: meta.register,
        ..Default::default()
    };
    let id = match db::insert_or_merge(conn, &entry, config.capture.dedup_window_secs)? {
        db::InsertOutcome::Inserted(id) => {
            crate::remote::metadata::on_inserted(conn, config, id);
            id
        }
        db::InsertOutcome::Merged(id) | db::InsertOutcome::Bumped(id) => id,
    };
    unlink_images(&db::prune(conn, &config.retention)?);
    crate::remote::clear_deleted(conn, config);
    Ok(Inserted::Stored(id))
}

/// The credential rule `content` matches, if any — always against the built-in patterns,
/// whatever `skip_secrets` says. Asked before *showing* or *running* something, not before
/// storing it, so the user's choice to keep secrets in history doesn't switch the warning off.
pub fn secret_rule(content: &str) -> Option<&'static str> {
    use std::sync::OnceLock;
    static FILTERS: OnceLock<Option<crate::config::CompiledFilters>> = OnceLock::new();
    FILTERS
        .get_or_init(|| Config::default().compiled_filters().ok())
        .as_ref()?
        .secret_shape(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_all(&conn);
        conn
    }

    fn meta() -> Meta {
        Meta {
            source: "test".into(),
            ..Default::default()
        }
    }

    #[test]
    fn stores_text_and_refuses_credentials() {
        let conn = mem();
        let cfg = Config::default();
        let Inserted::Stored(id) = insert_text(&conn, &cfg, "hello".into(), meta()).unwrap() else {
            panic!("not stored")
        };
        assert_eq!(db::get(&conn, id).unwrap().source, "test");
        let token = format!("glpat-{}", "x".repeat(20));
        assert_eq!(
            insert_text(&conn, &cfg, token, meta()).unwrap(),
            Inserted::Skipped("gitlab-pat")
        );
        assert_eq!(
            insert_text(&conn, &cfg, "  \n".into(), meta()).unwrap(),
            Inserted::Skipped("empty")
        );
    }

    #[test]
    fn secret_rule_ignores_skip_secrets() {
        let token = format!("glpat-{}", "x".repeat(20));
        assert_eq!(secret_rule(&token), Some("gitlab-pat"));
        assert_eq!(secret_rule("just text"), None);
    }
}
