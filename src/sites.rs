//! Site classification for URL entries: `video/youtube`, `video/rumble`, … from the URL alone.
//! No network, so it runs on every URL clip whatever `[remote] metadata` says; the answer is
//! stored as the entry's fetched `subcategory` (and `video_id` where it is cheap to read),
//! which the list filters on (`sub:video`).
//!
//! User rules (`[[remote.sites]]`) are checked first, so a PeerTube instance or an internal
//! video host can be added without a release.

use ureq::http::Uri;

use crate::config::SiteRule;

/// What the URL says about its site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub subcategory: String,
    pub video_id: Option<String>,
}

/// (domain, subcategory). A domain matches itself and its subdomains.
const BUILT_IN: &[(&str, &str)] = &[
    ("youtube.com", "video/youtube"),
    ("youtube-nocookie.com", "video/youtube"),
    ("youtu.be", "video/youtube"),
    ("rumble.com", "video/rumble"),
    ("vimeo.com", "video/vimeo"),
    ("odysee.com", "video/odysee"),
    ("twitch.tv", "video/twitch"),
    ("dailymotion.com", "video/dailymotion"),
    ("dai.ly", "video/dailymotion"),
    ("bitchute.com", "video/bitchute"),
    ("kick.com", "video/kick"),
];

/// `video`, `video/youtube`, `docs/rust-lang.org`: lowercase ASCII letters, digits, `-` and
/// `.`, with at most one `/` between two non-empty parts.
pub fn valid_subcategory(s: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.len() <= 48
            && p.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.'))
    };
    match s.split_once('/') {
        Some((a, b)) => part(a) && part(b),
        None => part(s),
    }
}

fn host_is(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|rest| rest.ends_with('.'))
}

/// The site `url` is on, if a rule knows it.
pub fn classify(url: &str, rules: &[SiteRule]) -> Option<Site> {
    let uri: Uri = url.trim().parse().ok()?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        return None;
    }
    let host = uri.host()?.trim_end_matches('.').to_ascii_lowercase();
    let path = uri.path();
    let user = rules.iter().find(|r| {
        host_is(&host, &r.host.to_ascii_lowercase())
            && r.path.as_deref().is_none_or(|p| path.starts_with(p))
    });
    let subcategory = match user {
        Some(r) => r.subcategory.clone(),
        None => BUILT_IN
            .iter()
            .find(|(d, _)| host_is(&host, d))
            .map(|(_, s)| s.to_string())?,
    };
    let video_id = match subcategory.as_str() {
        "video/youtube" => youtube_id(&uri, &host),
        "video/rumble" => rumble_id(path),
        _ => None,
    };
    Some(Site {
        subcategory,
        video_id,
    })
}

/// `watch?v=ID`, `youtu.be/ID`, `/shorts/ID`, `/live/ID`, `/embed/ID`.
fn youtube_id(uri: &Uri, host: &str) -> Option<String> {
    let ok = |id: &str| {
        (id.len() == 11
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
        .then(|| id.to_string())
    };
    let path = uri.path();
    if host == "youtu.be" {
        return ok(path.trim_start_matches('/').split('/').next()?);
    }
    if path == "/watch" {
        return uri
            .query()?
            .split('&')
            .find_map(|kv| kv.strip_prefix("v="))
            .and_then(ok);
    }
    let mut parts = path.trim_start_matches('/').split('/');
    match parts.next()? {
        "shorts" | "live" | "embed" | "v" => ok(parts.next()?),
        _ => None,
    }
}

/// Rumble's video pages are `/v4abcd-some-title.html` (the id is the part before the first
/// `-`) and its player `/embed/v4abcd/`. An id is `v` plus letters and digits, with at least
/// one digit, so Rumble's own pages (`/videos`, `/vod`) are not taken for one.
fn rumble_id(path: &str) -> Option<String> {
    let mut parts = path.trim_start_matches('/').split('/');
    let first = parts.next()?;
    let id = if first == "embed" {
        parts.next()?
    } else {
        // a video page always carries its title after the id
        first.split_once('-')?.0
    };
    (id.len() > 1
        && id.starts_with('v')
        && id.chars().any(|c| c.is_ascii_digit())
        && id.chars().all(|c| c.is_ascii_alphanumeric()))
    .then(|| id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(url: &str) -> Option<String> {
        classify(url, &[]).map(|s| s.subcategory)
    }

    fn id(url: &str) -> Option<String> {
        classify(url, &[]).and_then(|s| s.video_id)
    }

    #[test]
    fn video_hosts() {
        for (url, want) in [
            (
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "video/youtube",
            ),
            ("https://m.youtube.com/watch?v=dQw4w9WgXcQ", "video/youtube"),
            ("https://youtu.be/dQw4w9WgXcQ?si=x", "video/youtube"),
            ("https://www.youtube.com/@channel", "video/youtube"),
            ("https://rumble.com/v4abcd-a-title.html", "video/rumble"),
            ("https://vimeo.com/123", "video/vimeo"),
            ("https://player.vimeo.com/video/123", "video/vimeo"),
            ("https://odysee.com/@x:1/y:2", "video/odysee"),
            ("https://www.twitch.tv/somebody", "video/twitch"),
            ("https://dai.ly/x8abc", "video/dailymotion"),
            ("https://www.bitchute.com/video/abc/", "video/bitchute"),
            (
                "HTTPS://WWW.YOUTUBE.COM./watch?v=dQw4w9WgXcQ",
                "video/youtube",
            ),
        ] {
            assert_eq!(sub(url).as_deref(), Some(want), "{url}");
        }
    }

    #[test]
    fn not_video() {
        for url in [
            "https://example.com/watch?v=dQw4w9WgXcQ",
            "https://notyoutube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com.evil.example/watch",
            "ftp://youtube.com/x",
            "youtube.com/watch?v=dQw4w9WgXcQ",
            "not a url",
        ] {
            assert_eq!(sub(url), None, "{url}");
        }
    }

    #[test]
    fn video_ids() {
        let yt = Some("dQw4w9WgXcQ".to_string());
        assert_eq!(
            id("https://www.youtube.com/watch?feature=x&v=dQw4w9WgXcQ"),
            yt
        );
        assert_eq!(id("https://youtu.be/dQw4w9WgXcQ"), yt);
        assert_eq!(id("https://www.youtube.com/shorts/dQw4w9WgXcQ"), yt);
        assert_eq!(id("https://www.youtube.com/live/dQw4w9WgXcQ"), yt);
        assert_eq!(id("https://www.youtube.com/watch?v=short"), None);
        assert_eq!(id("https://www.youtube.com/@channel"), None);
        assert_eq!(
            id("https://rumble.com/v4abcd-a-title.html").as_deref(),
            Some("v4abcd")
        );
        assert_eq!(id("https://rumble.com/c/SomeChannel"), None);
        assert_eq!(
            id("https://rumble.com/embed/v5xyz9/").as_deref(),
            Some("v5xyz9")
        );
        // Rumble's own pages, not videos: no id
        for page in [
            "https://rumble.com/videos",
            "https://rumble.com/videos?sort=views",
            "https://rumble.com/vod",
            "https://rumble.com/very-popular-list",
            "https://rumble.com/",
        ] {
            assert_eq!(id(page), None, "{page}");
        }
    }

    #[test]
    fn user_rules_come_first() {
        let rules = vec![
            SiteRule {
                host: "tube.example.org".into(),
                path: Some("/w/".into()),
                subcategory: "video/peertube".into(),
            },
            SiteRule {
                host: "youtube.com".into(),
                path: Some("/playlist".into()),
                subcategory: "video/playlist".into(),
            },
        ];
        let s = |u: &str| classify(u, &rules).map(|s| s.subcategory);
        assert_eq!(
            s("https://tube.example.org/w/abc").as_deref(),
            Some("video/peertube")
        );
        assert_eq!(s("https://tube.example.org/about"), None);
        assert_eq!(
            s("https://www.youtube.com/playlist?list=x").as_deref(),
            Some("video/playlist")
        );
        assert_eq!(
            s("https://www.youtube.com/watch?v=dQw4w9WgXcQ").as_deref(),
            Some("video/youtube")
        );
    }

    #[test]
    fn subcategory_shape() {
        for ok in ["video", "video/youtube", "docs/rust-lang.org"] {
            assert!(valid_subcategory(ok), "{ok}");
        }
        for bad in ["", "Video", "video/", "/x", "a/b/c", "a b", "vidéo"] {
            assert!(!valid_subcategory(bad), "{bad}");
        }
    }
}
