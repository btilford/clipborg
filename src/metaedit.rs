//! The `$EDITOR` form for an entry's metadata, shared by `clipborg meta edit` and the TUI.
//!
//! The buffer is TOML: the user's own values as `key = "value"`, `tags = [...]`, and the
//! fetched values as comments, so they are visible but not written back as the user's. The
//! saved buffer is compared with what was shown and turned into a [`MetaEditReq`] holding only
//! the changes, which keeps an unchanged save from turning fetched data into user data.

use anyhow::{Context, Result, bail};
use clipborg_ipc::meta as rules;
use clipborg_ipc::{MetaEditReq, MetaResp, MetaSource};
use std::collections::BTreeMap;

/// A one-line TOML basic string. Not `toml`'s own formatter: that picks a multi-line string
/// for a value with newlines, which breaks a fetched value shown as a `# ` comment.
fn quote(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 2);
    out.push('"');
    for c in v.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The form for `meta`, with `detected` as the categorizer's category (shown when not
/// overridden).
pub fn buffer(id: i64, meta: &MetaResp, detected: &str) -> String {
    let user: BTreeMap<&str, &str> = meta
        .rows
        .iter()
        .filter(|r| r.source == MetaSource::User)
        .map(|r| (r.key.as_str(), r.value.as_str()))
        .collect();
    let mut out = format!(
        "# clipborg entry {id}: metadata. Save and quit to apply; delete a line to unset it.\n\
         # Commented lines are fetched or detected values: uncomment one to override it.\n\
         # category: {}\n\n",
        rules::CATEGORIES.join(" | ")
    );
    for key in rules::EDIT_KEYS {
        match user.get(key) {
            Some(v) => out.push_str(&format!("{key} = {}\n", quote(v))),
            None if key == "category" => {
                out.push_str(&format!("# category = {}\n", quote(detected)))
            }
            None => out.push_str(&format!("# {key} = \"\"\n")),
        }
    }
    for (k, v) in &user {
        if !rules::EDIT_KEYS.contains(k) {
            out.push_str(&format!("{k} = {}\n", quote(v)));
        }
    }
    let tags: Vec<String> = meta.tags.iter().map(|t| quote(t)).collect();
    out.push_str(&format!("tags = [{}]\n", tags.join(", ")));
    let fetched: Vec<_> = meta
        .rows
        .iter()
        .filter(|r| r.source == MetaSource::Fetched)
        .collect();
    if !fetched.is_empty() {
        out.push_str("\n# fetched:\n");
        for r in fetched {
            // One line per value: a fetched description with newlines stays one comment.
            out.push_str(&format!("# {} = {}\n", r.key, quote(&r.value)));
        }
    }
    out
}

/// What changed between `before` and the saved `text`.
pub fn diff(before: &MetaResp, text: &str) -> Result<MetaEditReq> {
    let table: toml::Table = text.parse().context("metadata is not valid TOML")?;
    let mut after: BTreeMap<String, String> = BTreeMap::new();
    let mut tags_after: Vec<String> = Vec::new();
    for (k, v) in table {
        if k == "tags" {
            let Some(list) = v.as_array() else {
                bail!("tags must be a list of strings");
            };
            for t in list {
                let t = t.as_str().context("tags must be a list of strings")?;
                let norm = rules::normalize_tag(t)
                    .with_context(|| format!("invalid tag {t:?}: no spaces or commas"))?;
                if !tags_after.contains(&norm) {
                    tags_after.push(norm);
                }
            }
            continue;
        }
        let Some(s) = v.as_str() else {
            bail!("{k}: value must be a string");
        };
        rules::check_value(&k, s).map_err(anyhow::Error::msg)?;
        after.insert(k, s.to_string());
    }
    let user_before: BTreeMap<&str, &str> = before
        .rows
        .iter()
        .filter(|r| r.source == MetaSource::User)
        .map(|r| (r.key.as_str(), r.value.as_str()))
        .collect();
    let mut edit = MetaEditReq::default();
    for (k, v) in &after {
        if user_before.get(k.as_str()) != Some(&v.as_str()) {
            edit.set.insert(k.clone(), v.clone());
        }
    }
    for k in user_before.keys() {
        if !after.contains_key(*k) {
            edit.unset.push(k.to_string());
        }
    }
    edit.tag_add = tags_after
        .iter()
        .filter(|t| !before.tags.contains(t))
        .cloned()
        .collect();
    edit.tag_remove = before
        .tags
        .iter()
        .filter(|t| !tags_after.contains(t))
        .cloned()
        .collect();
    Ok(edit)
}

/// `key=value` arguments for `clipborg meta set`.
pub fn parse_pairs(pairs: &[String]) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for p in pairs {
        let (k, v) = p
            .split_once('=')
            .with_context(|| format!("expected key=value, got {p:?}"))?;
        let k = k.trim();
        rules::check_value(k, v).map_err(anyhow::Error::msg)?;
        out.insert(k.to_string(), v.to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipborg_ipc::MetaRow;

    fn row(key: &str, value: &str, source: MetaSource) -> MetaRow {
        MetaRow {
            key: key.into(),
            value: value.into(),
            source,
            updated_at: 0,
        }
    }

    fn sample() -> MetaResp {
        MetaResp {
            rows: vec![
                row("title", "Mine", MetaSource::User),
                row("title", "Page \"title\"", MetaSource::Fetched),
                row("description", "line one\nline two", MetaSource::Fetched),
            ],
            tags: vec!["rust".into()],
        }
    }

    #[test]
    fn unchanged_save_is_empty() {
        let m = sample();
        let edit = diff(&m, &buffer(7, &m, "url")).unwrap();
        assert!(edit.is_empty(), "{edit:?}");
    }

    #[test]
    fn fetched_values_are_comments() {
        let b = buffer(7, &sample(), "url");
        assert!(b.contains("# title = \"Page \\\"title\\\"\""), "{b}");
        assert!(b.contains("# description = \"line one\\nline two\""), "{b}");
        assert!(b.contains("# category = \"url\""), "{b}");
    }

    #[test]
    fn changes_become_an_edit() {
        let m = sample();
        let text = "note = \"read later\"\ncategory = \"code\"\ntags = [\"#Video\"]\n";
        let edit = diff(&m, text).unwrap();
        assert_eq!(edit.set.get("note").map(String::as_str), Some("read later"));
        assert_eq!(edit.set.get("category").map(String::as_str), Some("code"));
        assert_eq!(edit.unset, vec!["title".to_string()]);
        assert_eq!(edit.tag_add, vec!["video".to_string()]);
        assert_eq!(edit.tag_remove, vec!["rust".to_string()]);
    }

    #[test]
    fn bad_input_is_refused() {
        let m = sample();
        assert!(diff(&m, "title = 3").is_err());
        assert!(diff(&m, "category = \"video\"").is_err());
        assert!(diff(&m, "tags = [\"a b\"]").is_err());
        assert!(diff(&m, "Title = \"x\"").is_err());
        assert!(diff(&m, "not toml").is_err());
    }

    #[test]
    fn pairs() {
        let p = parse_pairs(&["title=A = B".into(), "note=".into()]).unwrap();
        assert_eq!(p["title"], "A = B");
        assert_eq!(p["note"], "");
        assert!(parse_pairs(&["title".into()]).is_err());
    }
}
