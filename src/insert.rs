//! Storing text that didn't come off the clipboard: `clipborg insert` (editor hooks) and the
//! IPC `insert` op (the GUI's `:save` of a command's output). One path, so both pass the same
//! gates the capture loop applies — a token piped into history by hand is still a token.

use anyhow::{Result, bail};
use rusqlite::Connection;

use crate::categorize;
use crate::cli::unlink_images;
use crate::config::{CompiledFilters, Config};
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
    if let Some(why) = refusal(&config.compiled_filters()?, &content) {
        return Ok(Inserted::Skipped(why));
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
    let id = match crate::remote::insert_or_merge(conn, config, &entry)? {
        db::InsertOutcome::Inserted(id)
        | db::InsertOutcome::Merged(id)
        | db::InsertOutcome::Bumped(id) => id,
    };
    unlink_images(&crate::remote::prune(conn, config)?);
    Ok(Inserted::Stored(id))
}

/// Why `content` must not be stored, if it must not: a built-in credential rule id, or
/// `"filtered"` for the user's own `content_regex`. Same gate as the clipboard path, and in
/// the same order: the named reason beats the silent one. Only the rule id is logged.
///
/// Every write of text that didn't come off the clipboard goes through this: `insert`, the
/// LLM's output, and an edit ([`crate::remote::edit_content`]).
pub fn refusal(filters: &CompiledFilters, content: &str) -> Option<&'static str> {
    if let Some(rule) = filters.secret_shape(content) {
        tracing::info!(rule, "skipping: content is a credential");
        return Some(rule);
    }
    filters.blocks_content(content).then_some("filtered")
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
        let mut cfg = Config::default();
        // insert_text prunes, and pruning sweeps `<image_dir>/remote`: never the real one
        let scratch = std::env::temp_dir().join(format!("clipborg-store-{}", std::process::id()));
        cfg.storage.image_dir = Some(scratch.join("images"));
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
        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// An edit is a write of new content and passes the same gate as a capture. It is
    /// refused with an error — the entry keeps its old content — not silently dropped.
    #[test]
    fn an_edit_that_would_be_filtered_is_refused() {
        let conn = mem();
        let mut cfg = Config::default();
        // insert_text prunes, and pruning sweeps `<image_dir>/remote`: never the real one
        let scratch = std::env::temp_dir().join(format!("clipborg-edit-{}", std::process::id()));
        cfg.storage.image_dir = Some(scratch.join("images"));
        cfg.filters.content_regex = vec!["^forbidden".into()];
        let Inserted::Stored(id) = insert_text(&conn, &cfg, "hello".into(), meta()).unwrap() else {
            panic!("not stored")
        };
        let token = format!("glpat-{}", "x".repeat(20));
        for (content, why) in [
            (token.as_str(), "gitlab-pat"),
            ("forbidden fruit", "filter"),
        ] {
            let err = crate::remote::edit_content(&conn, &cfg, id, content)
                .unwrap_err()
                .to_string();
            assert!(err.contains(why), "{err}");
            assert!(
                !err.contains(content),
                "the error must not echo the content: {err}"
            );
            assert_eq!(
                db::get(&conn, id).unwrap().content.as_deref(),
                Some("hello")
            );
        }
        crate::remote::edit_content(&conn, &cfg, id, "goodbye").unwrap();
        assert_eq!(
            db::get(&conn, id).unwrap().content.as_deref(),
            Some("goodbye")
        );
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn secret_rule_ignores_skip_secrets() {
        let token = format!("glpat-{}", "x".repeat(20));
        assert_eq!(secret_rule(&token), Some("gitlab-pat"));
        assert_eq!(secret_rule("just text"), None);
    }
}
