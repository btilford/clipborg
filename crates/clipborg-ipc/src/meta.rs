//! Entry metadata rules shared by the daemon and every front-end: which keys and tags are
//! valid, so a GUI can refuse a bad edit before it reaches the socket and the daemon applies
//! the same check again.

/// The keys a person normally edits. Any other valid key is accepted too (fetched site data
/// uses `site`, `description`, …); these are what an editor offers first.
pub const EDIT_KEYS: [&str; 3] = ["title", "note", "category"];

/// The categories `category` may be overridden to: the ones the categorizer produces.
pub const CATEGORIES: [&str; 8] = [
    "url",
    "color",
    "file-path",
    "email",
    "code",
    "text",
    "image",
    "files",
];

pub const MAX_KEY_LEN: usize = 32;
pub const MAX_VALUE_LEN: usize = 4096;
pub const MAX_TAG_LEN: usize = 64;
/// Per entry, how many values of the user's own it may hold. Fetched values are counted
/// separately: a refetch stores at most `MAX_KEYS / 2` of them, so they can never block an edit.
pub const MAX_KEYS: usize = 32;
pub const MAX_TAGS: usize = 32;

/// `title`, `og_type`, `canonical`: lowercase ASCII, starting with a letter, then letters,
/// digits and `_`. `tags` is reserved: tags are their own list, not a value.
pub fn valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some('a'..='z'))
        && key != "tags"
        && key.len() <= MAX_KEY_LEN
        && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_'))
}

/// Why `value` can't be stored under `key`, if it can't.
pub fn check_value(key: &str, value: &str) -> Result<(), String> {
    if !valid_key(key) {
        return Err(format!(
            "invalid key {key:?}: lowercase letters, digits and _, starting with a letter, at most {MAX_KEY_LEN}"
        ));
    }
    if value.chars().count() > MAX_VALUE_LEN {
        return Err(format!("{key}: longer than {MAX_VALUE_LEN} characters"));
    }
    if value.contains('\0') {
        return Err(format!("{key}: contains a NUL byte"));
    }
    if key == "category" && !value.is_empty() && !CATEGORIES.contains(&value) {
        return Err(format!("category must be one of {}", CATEGORIES.join(", ")));
    }
    Ok(())
}

/// A tag as stored: trimmed, lowercased, a leading `#` dropped. `None` when it is empty, too
/// long, or holds whitespace or a comma (the list separator in filters and the editor).
pub fn normalize_tag(tag: &str) -> Option<String> {
    let t = tag.trim();
    let t = t.strip_prefix('#').unwrap_or(t).to_lowercase();
    let ok = !t.is_empty()
        && t.chars().count() <= MAX_TAG_LEN
        && !t
            .chars()
            .any(|c| c.is_whitespace() || c == ',' || c.is_control());
    ok.then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert!(valid_key("title"));
        assert!(valid_key("og_type2"));
        for bad in [
            "",
            "tags",
            "Title",
            "1x",
            "a-b",
            "a b",
            "_x",
            &"k".repeat(33),
        ] {
            assert!(!valid_key(bad), "{bad:?}");
        }
    }

    #[test]
    fn values() {
        assert!(check_value("title", "Hello").is_ok());
        assert!(check_value("category", "code").is_ok());
        assert!(check_value("category", "").is_ok());
        assert!(check_value("category", "video").is_err());
        assert!(check_value("note", "a\0b").is_err());
        assert!(check_value("note", &"x".repeat(MAX_VALUE_LEN + 1)).is_err());
        assert!(check_value("Bad", "x").is_err());
    }

    #[test]
    fn tags() {
        assert_eq!(normalize_tag(" #Rust "), Some("rust".into()));
        assert_eq!(normalize_tag("to-read"), Some("to-read".into()));
        for bad in ["", "#", "a b", "a,b", "a\tb"] {
            assert_eq!(normalize_tag(bad), None, "{bad:?}");
        }
        assert_eq!(normalize_tag(&"t".repeat(65)), None);
    }
}
