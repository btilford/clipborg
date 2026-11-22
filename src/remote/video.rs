//! Video sites, for the URL card: which clips are videos, and where their card comes from.
//!
//! A screenshot is the wrong picture of a video page (a consent wall in the EU, a cookie
//! banner, a player that hasn't loaded), so a video host's card uses the site's own preview
//! image. YouTube, Rumble and Vimeo get it from their **oEmbed** endpoints — a small JSON
//! answer meant for exactly this, more reliable than scraping their HTML. YouTube also has a
//! fixed thumbnail URL per video id, used when oEmbed fails. The other video hosts use their
//! HTML metadata like any page, with the image preferred over a screenshot.
//!
//! The URL sent to oEmbed is a canonical one built from the video id where there is one
//! (`https://www.youtube.com/watch?v=ID`), so share trackers such as `?si=` never leave
//! the machine.

use ureq::http::Uri;

use super::page::Meta;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Host {
    YouTube {
        id: String,
    },
    Rumble,
    Vimeo,
    /// A video host with no oEmbed handling here: HTML metadata, image over screenshot.
    Other,
}

const OTHER_HOSTS: &[&str] = &[
    "twitch.tv",
    "dailymotion.com",
    "dai.ly",
    "odysee.com",
    "bitchute.com",
    "kick.com",
];

fn host_is(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|rest| rest.ends_with('.'))
}

/// The video host `url` is on, if any.
pub(super) fn video_host(url: &str) -> Option<Host> {
    let uri: Uri = url.parse().ok()?;
    let host = uri.host()?.trim_end_matches('.').to_ascii_lowercase();
    if host_is(&host, "youtube.com") || host_is(&host, "youtube-nocookie.com") || host == "youtu.be"
    {
        return youtube_id(&uri, &host).map(|id| Host::YouTube { id });
    }
    if host_is(&host, "rumble.com") {
        return Some(Host::Rumble);
    }
    if host_is(&host, "vimeo.com") {
        return Some(Host::Vimeo);
    }
    OTHER_HOSTS
        .iter()
        .any(|d| host_is(&host, d))
        .then_some(Host::Other)
}

/// `watch?v=ID`, `youtu.be/ID`, `/shorts/ID`, `/live/ID`, `/embed/ID`, `/v/ID`.
fn youtube_id(uri: &Uri, host: &str) -> Option<String> {
    let path = uri.path();
    let candidate = if host == "youtu.be" {
        path.trim_start_matches('/').split('/').next()
    } else if path == "/watch" {
        uri.query()?.split('&').find_map(|kv| kv.strip_prefix("v="))
    } else {
        ["/shorts/", "/live/", "/embed/", "/v/"]
            .iter()
            .find_map(|p| path.strip_prefix(p))
            .and_then(|rest| rest.split('/').next())
    }?;
    (candidate.len() == 11
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then(|| candidate.to_string())
}

fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The page URL to hand oEmbed: canonical where the id is known, query-less otherwise.
pub(super) fn canonical(host: &Host, url: &str) -> String {
    match host {
        Host::YouTube { id } => format!("https://www.youtube.com/watch?v={id}"),
        _ => {
            let bare = url.split(['?', '#']).next().unwrap_or(url);
            // an unlisted Vimeo link is `?h=HASH`; without it oEmbed cannot find the clip
            let hash = (*host == Host::Vimeo)
                .then(|| {
                    let query = url.split('#').next()?.split_once('?')?.1;
                    query.split('&').find_map(|kv| kv.strip_prefix("h="))
                })
                .flatten()
                .filter(|h| !h.is_empty() && h.bytes().all(|b| b.is_ascii_alphanumeric()));
            match hash {
                Some(h) => format!("{bare}?h={h}"),
                None => bare.to_string(),
            }
        }
    }
}

/// The host's oEmbed request for `url`, if it has one.
pub(super) fn oembed_url(host: &Host, url: &str) -> Option<String> {
    let page = encode(&canonical(host, url));
    Some(match host {
        Host::YouTube { .. } => format!("https://www.youtube.com/oembed?format=json&url={page}"),
        Host::Rumble => format!("https://rumble.com/api/Media/oembed.json?url={page}"),
        Host::Vimeo => format!("https://vimeo.com/api/oembed.json?url={page}"),
        Host::Other => return None,
    })
}

/// A thumbnail that needs no request to find: YouTube's per-id image.
pub(super) fn known_thumbnail(host: &Host) -> Option<String> {
    match host {
        Host::YouTube { id } => Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
        _ => None,
    }
}

/// The card from an oEmbed answer: `title`, `provider_name`, `author_name`, `thumbnail_url`.
pub(super) fn parse_oembed(json: &[u8]) -> Option<Meta> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let s = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(|x| super::page::clean(x, 600))
            .filter(|x| !x.is_empty())
    };
    let m = Meta {
        title: s("title"),
        site: s("provider_name"),
        description: s("author_name").map(|a| format!("by {a}")),
        image: s("thumbnail_url").filter(|u| u.starts_with("https://") || u.starts_with("http://")),
        final_url: None,
    };
    (m.title.is_some() || m.image.is_some()).then_some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yt(id: &str) -> Option<Host> {
        Some(Host::YouTube { id: id.into() })
    }

    #[test]
    fn youtube_urls() {
        for u in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com/watch?feature=share&v=dQw4w9WgXcQ&t=42",
            "https://m.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=x",
            "https://youtu.be/dQw4w9WgXcQ?si=TRACKER",
            "https://www.youtube.com/shorts/dQw4w9WgXcQ",
            "https://www.youtube.com/live/dQw4w9WgXcQ?si=x",
            "https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ",
        ] {
            assert_eq!(video_host(u), yt("dQw4w9WgXcQ"), "{u}");
        }
        // a channel or a malformed id is not a video
        assert_eq!(video_host("https://www.youtube.com/@somechannel"), None);
        assert_eq!(video_host("https://www.youtube.com/watch?v=short"), None);
        assert_eq!(
            video_host("https://notyoutube.com/watch?v=dQw4w9WgXcQ"),
            None
        );
    }

    #[test]
    fn other_hosts() {
        assert_eq!(
            video_host("https://rumble.com/v4abcd-some-title.html"),
            Some(Host::Rumble)
        );
        assert_eq!(video_host("https://vimeo.com/76979871"), Some(Host::Vimeo));
        assert_eq!(
            video_host("https://www.twitch.tv/somebody"),
            Some(Host::Other)
        );
        assert_eq!(video_host("https://odysee.com/@x:1/y:2"), Some(Host::Other));
        assert_eq!(video_host("https://example.com/video.mp4"), None);
    }

    #[test]
    fn oembed_requests_carry_no_trackers() {
        let h = video_host("https://youtu.be/dQw4w9WgXcQ?si=TRACKER").unwrap();
        assert_eq!(
            oembed_url(&h, "https://youtu.be/dQw4w9WgXcQ?si=TRACKER").unwrap(),
            "https://www.youtube.com/oembed?format=json&url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DdQw4w9WgXcQ"
        );
        assert_eq!(
            known_thumbnail(&h).unwrap(),
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"
        );
        let r = "https://rumble.com/v4abcd-title.html?e9s=src_v1_ucp";
        assert_eq!(
            oembed_url(&Host::Rumble, r).unwrap(),
            "https://rumble.com/api/Media/oembed.json?url=https%3A%2F%2Frumble.com%2Fv4abcd-title.html"
        );
        assert_eq!(oembed_url(&Host::Other, "https://twitch.tv/x"), None);
    }

    #[test]
    fn vimeo_keeps_only_the_unlisted_hash() {
        assert_eq!(
            canonical(
                &Host::Vimeo,
                "https://vimeo.com/76979871?h=ab12cd34ef&utm=x#t=5"
            ),
            "https://vimeo.com/76979871?h=ab12cd34ef"
        );
        assert_eq!(
            canonical(&Host::Vimeo, "https://vimeo.com/76979871?utm=x"),
            "https://vimeo.com/76979871"
        );
        assert_eq!(
            canonical(&Host::Rumble, "https://rumble.com/v1-t.html?h=abc"),
            "https://rumble.com/v1-t.html"
        );
        assert!(
            oembed_url(&Host::Vimeo, "https://vimeo.com/1?h=abc")
                .unwrap()
                .ends_with("%3Fh%3Dabc")
        );
    }

    #[test]
    fn oembed_answers() {
        let m = parse_oembed(
            br#"{"title":"A &amp; B","author_name":"Someone","provider_name":"YouTube",
                 "thumbnail_url":"https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg","type":"video"}"#,
        )
        .unwrap();
        assert_eq!(m.title.as_deref(), Some("A & B"));
        assert_eq!(m.site.as_deref(), Some("YouTube"));
        assert_eq!(m.description.as_deref(), Some("by Someone"));
        assert!(m.image.unwrap().ends_with("hqdefault.jpg"));
        // Rumble's shape, and junk
        let m = parse_oembed(
            br#"{"type":"video","title":"R","author_name":"C","provider_name":"Rumble",
                 "thumbnail_url":"https://sp.rmbl.ws/s8/1/x.jpg","html":"<iframe>"}"#,
        )
        .unwrap();
        assert_eq!(m.site.as_deref(), Some("Rumble"));
        assert_eq!(parse_oembed(b"<html>"), None);
        assert_eq!(parse_oembed(br#"{"thumbnail_url":"javascript:x"}"#), None);
    }
}
