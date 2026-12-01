//! `file://` URIs and their `%XX` escapes, shared by everything that turns a clip into a path
//! (the TUI's previews, the actions' `{path}`).

/// Decodes `%XX` escapes on bytes, never on `&str` slices: a `%` followed by a multi-byte
/// char must not slice through it. Only two ASCII hex digits make an escape (`%+1` stays
/// literal), and a decoded sequence that is not UTF-8 comes back lossy.
pub fn percent_decode(s: &str) -> String {
    fn hex(b: u8) -> Option<u8> {
        (b as char).to_digit(16).map(|d| d as u8)
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(&h), Some(&l)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(h), Some(l)) = (hex(h), hex(l))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The path a `file://` URI names, escapes decoded (`file:///tmp/a%20b` is `/tmp/a b`).
/// Anything else is already a path and comes back as it is: a `%` in a plain path is a
/// literal character of the file name.
pub fn file_uri_path(s: &str) -> String {
    match s.strip_prefix("file://") {
        Some(rest) => percent_decode(rest),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `%` followed by a multi-byte char used to byte-slice through it and panic, which
    /// (the newest entry being selected at start) crashed every launch.
    #[test]
    fn percent_decode_never_slices_through_a_multibyte_char() {
        assert_eq!(percent_decode("/tmp/%aé"), "/tmp/%aé");
        assert_eq!(percent_decode("%é1"), "%é1");
        assert_eq!(percent_decode("é%"), "é%");
    }

    #[test]
    fn percent_decode_takes_only_two_ascii_hex_digits() {
        // `from_str_radix` accepts a sign, so `%+1` used to decode to `\x01`.
        assert_eq!(percent_decode("%+1"), "%+1");
        assert_eq!(percent_decode("%-1"), "%-1");
        assert_eq!(percent_decode("a%2"), "a%2");
        assert_eq!(percent_decode("a%"), "a%");
        assert_eq!(percent_decode("%20x%2F"), " x/");
    }

    #[test]
    fn percent_decode_reassembles_utf8_and_is_lossy_on_garbage() {
        assert_eq!(percent_decode("%e2%82%ac"), "€");
        assert_eq!(percent_decode("/tmp/%E2%82%AC.txt"), "/tmp/€.txt");
        assert_eq!(percent_decode("a%ffb"), "a\u{fffd}b");
    }

    #[test]
    fn only_a_file_uri_is_decoded() {
        assert_eq!(file_uri_path("file:///tmp/a%20b.txt"), "/tmp/a b.txt");
        assert_eq!(file_uri_path("/tmp/100%25.txt"), "/tmp/100%25.txt");
    }
}
