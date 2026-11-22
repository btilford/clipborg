//! `fetch kind=media`: the video or audio behind a URL clip, resolved by `yt-dlp`.
//!
//! Only ever on request (`[remote] media = "ask"`: Space or `:play` in the preview), never on
//! selection, and the GUI never autoplays it. The page URL passes the same rules as every
//! other fetch first, and `yt-dlp` runs with `--ignore-config` (no user config, so no
//! cookies-from-browser, proxy or output template sneaks in), `--no-cookies`, no playlist,
//! as an argv list (never a shell) with the URL after `--`, in its own process group killed
//! at `media_timeout_secs` — or as soon as what it has written passes `media_max_bytes`
//! (its own `--max-filesize` only works when the size is known up front).
//!
//! **The address rules stop at the page URL.** After that `yt-dlp` resolves, redirects and
//! follows embedded media URLs on its own, in either delivery mode; it is a separate program
//! with its own network stack. `media = "ask"` means trusting it with the URLs you choose to
//! play.
//!
//! - `media_delivery = "download"` (default): the file lands in the clip's cache directory
//!   and the GUI plays it locally. It is cached only if its first bytes are a media container
//!   ([`clipborg_ipc::remote::is_media_container`]): a playlist saved under a media name would
//!   make the player fetch on its own.
//! - `"stream"`: only the stream URL is resolved (`-g`) and handed back; the player fetches
//!   it, so the GUI does touch the network. Its host is still checked by [`check_url`].
//!
//! One format with both audio and video in a single file (or audio alone), up to
//! `media_height`: no merging, so no ffmpeg is needed and the player gets one plain URL.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clipborg_ipc::{FetchItem, FetchResp};

use super::page::{is_executable, on_path, resolve_checked, run_bounded_in};
use super::{Cache, check_url, refused};
use crate::config::{MediaDelivery, Remote};

/// What a downloaded file may be: what both GUIs' players open.
pub(crate) const MEDIA_EXTS: &[&str] = &[
    "mp4", "m4v", "webm", "mkv", "mov", "m4a", "mp3", "ogg", "oga", "opus", "flac", "wav", "aac",
];

/// The one wording for "over `media_max_bytes`", whichever path noticed.
pub(super) const TOO_BIG: &str = "larger than media_max_bytes";

/// One file with audio and video, no taller than `height` (a real limit: there is no uncapped
/// video fallback), else the best audio-only format.
fn format(height: u32) -> String {
    format!("b[height<={height}][acodec!=none][vcodec!=none]/ba")
}

/// The `yt-dlp` to run.
fn find_ytdlp(remote: &Remote) -> Option<PathBuf> {
    let y = remote.ytdlp.trim();
    if y.contains('/') {
        let p = crate::config::expand_home(Path::new(y));
        is_executable(&p).then_some(p)
    } else {
        on_path(y)
    }
}

/// The flags every run shares.
fn common_args(remote: &Remote) -> Vec<OsString> {
    [
        "--ignore-config",
        "--no-cookies",
        "--no-cookies-from-browser",
        "--no-playlist",
        "--no-cache-dir",
        "--no-mtime",
        "--no-part",
        "--no-progress",
        "--quiet",
        "--no-warnings",
        "-f",
    ]
    .iter()
    .map(OsString::from)
    .chain([OsString::from(format(remote.media_height))])
    .collect()
}

pub(super) fn download_argv(remote: &Remote, url: &str, out_template: &Path) -> Vec<OsString> {
    let mut argv = common_args(remote);
    argv.push("--max-filesize".into());
    argv.push(remote.media_max_bytes.to_string().into());
    argv.push("-o".into());
    argv.push(out_template.into());
    argv.push("--".into());
    argv.push(url.into());
    argv
}

pub(super) fn stream_argv(remote: &Remote, url: &str) -> Vec<OsString> {
    let mut argv = common_args(remote);
    argv.push("-g".into());
    argv.push("--".into());
    argv.push(url.into());
    argv
}

pub(super) fn fetch_media(remote: &Remote, cache: &Cache, entry_id: i64, url: &str) -> FetchResp {
    let one = |item: FetchItem| FetchResp {
        items: vec![item],
        page: None,
    };
    let target = match check_url(remote, url) {
        Ok(t) => t,
        Err(why) => return one(refused(url.into(), why)),
    };
    if let Err(why) = resolve_checked(&target) {
        return one(refused(url.into(), why));
    }
    let Some(ytdlp) = find_ytdlp(remote) else {
        return one(refused(
            url.into(),
            format!("no {} on PATH (set [remote] ytdlp)", remote.ytdlp),
        ));
    };
    let limit = Duration::from_secs(remote.media_timeout_secs);
    let outcome = match remote.media_delivery {
        MediaDelivery::Download => {
            download(remote, cache, entry_id, url, &ytdlp, limit).map(|p| FetchItem {
                url: url.into(),
                path: Some(p.to_string_lossy().into_owned()),
                ..Default::default()
            })
        }
        MediaDelivery::Stream => resolve_stream(remote, url, &ytdlp, limit).map(|s| FetchItem {
            url: url.into(),
            stream: Some(s),
            ..Default::default()
        }),
    };
    one(outcome.unwrap_or_else(|why| refused(url.into(), why)))
}

/// Download into a fresh directory inside the clip's cache directory (same filesystem, so the
/// finished file is renamed into place, never copied), then keep the one media file.
fn download(
    remote: &Remote,
    cache: &Cache,
    entry_id: i64,
    url: &str,
    ytdlp: &Path,
    limit: Duration,
) -> Result<PathBuf, String> {
    let key = Cache::key(&format!("{url}#media{}", remote.media_height));
    if let Some(hit) = cache.lookup(entry_id, &key).filter(|p| has_media_ext(p)) {
        return Ok(hit);
    }
    let work = cache
        .scratch_dir(entry_id)
        .map_err(|e| format!("cache: {e:#}"))?;
    let result = (|| {
        let argv = download_argv(remote, url, &work.join("media.%(ext)s"));
        run_bounded_in(ytdlp, &argv, limit, &work, remote.media_max_bytes)
            .map_err(|e| e.replace("the browser", "yt-dlp"))?;
        let file = std::fs::read_dir(&work)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .find(|p| has_media_ext(p))
            .ok_or_else(|| format!("yt-dlp produced no playable file (or it was {TOO_BIG})"))?;
        let len = std::fs::metadata(&file).map_err(|e| e.to_string())?.len();
        if len > remote.media_max_bytes {
            return Err(TOO_BIG.into());
        }
        // by its bytes, not its name: a playlist or manifest saved as `media.mp4` would make
        // the player go out to the network on its own
        let mut head = [0u8; 16];
        let n = std::io::Read::read(
            &mut std::fs::File::open(&file).map_err(|e| e.to_string())?,
            &mut head,
        )
        .map_err(|e| e.to_string())?;
        if !clipborg_ipc::remote::is_media_container(&head[..n]) {
            return Err("yt-dlp's file is not a media container (a playlist or page?)".into());
        }
        let ext = file
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("bin")
            .to_ascii_lowercase();
        cache
            .adopt(entry_id, &key, &ext, &file)
            .map_err(|e| format!("cache: {e:#}"))
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// `yt-dlp -g`: the URL to stream, checked like any other.
fn resolve_stream(
    remote: &Remote,
    url: &str,
    ytdlp: &Path,
    limit: Duration,
) -> Result<String, String> {
    let out = super::page::run_capture(ytdlp, &stream_argv(remote, url), limit)
        .map_err(|e| e.replace("the browser", "yt-dlp"))?;
    let urls: Vec<&str> = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    // every URL is checked, even though only one can be played
    for u in &urls {
        check_url(remote, u).map_err(|why| format!("stream URL refused: {why}"))?;
    }
    match urls.as_slice() {
        [] => Err("yt-dlp found no stream".into()),
        [one] => Ok((*one).to_string()),
        many => Err(format!(
            "yt-dlp returned {} stream URLs (separate audio and video); the player takes one",
            many.len()
        )),
    }
}

fn has_media_ext(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MEDIA_EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipborg_ipc::RemoteMode;

    fn remote() -> Remote {
        Remote {
            media: RemoteMode::Ask,
            allow_hosts: vec!["127.0.0.1".into()],
            media_timeout_secs: 5,
            ..Default::default()
        }
    }

    #[test]
    fn argv_is_a_list_with_the_url_last() {
        let url = "https://example.com/v?id=1;rm -rf ~";
        let s = |v: Vec<OsString>| -> Vec<String> {
            v.iter().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        let d = s(download_argv(
            &remote(),
            url,
            Path::new("/c/w/media.%(ext)s"),
        ));
        for flag in [
            "--ignore-config",
            "--no-cookies",
            "--no-playlist",
            "--max-filesize",
        ] {
            assert!(d.contains(&flag.to_string()), "{flag}");
        }
        assert!(d.contains(&"b[height<=720][acodec!=none][vcodec!=none]/ba".to_string()));
        assert_eq!(&d[d.len() - 2..], ["--", url]);
        let g = s(stream_argv(&remote(), url));
        assert!(g.contains(&"-g".to_string()));
        assert!(!g.contains(&"--max-filesize".to_string()));
        assert_eq!(&g[g.len() - 2..], ["--", url]);
    }

    /// A stand-in yt-dlp: a shell script that writes a file next to `-o`'s template, or prints
    /// a stream URL, or hangs.
    fn fake(dir: &Path, body: &str) -> Remote {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("fake-ytdlp");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        Remote {
            ytdlp: script.to_string_lossy().into_owned(),
            ..remote()
        }
    }

    fn scratch() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "clipborg-media-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    // The fake finds `-o`'s value and writes `media.mp4` beside it.
    const WRITE_MP4: &str = r#"while [ "$1" != "-o" ]; do shift; done; d=$(dirname "$2"); printf '\000\000\000\040ftypisom' > "$d/media.mp4""#;

    #[test]
    fn downloads_into_the_cache_once() {
        let dir = scratch();
        let cache = Cache::new(&dir);
        let r = fake(&dir, WRITE_MP4);
        let url = "http://127.0.0.1:9/v.mp4";
        let first = fetch_media(&r, &cache, 7, url);
        let path = first.items[0].path.clone().expect("a path");
        assert!(path.ends_with(".mp4"), "{path}");
        assert!(path.contains("/remote/7/"), "{path}");
        assert_eq!(std::fs::read(&path).unwrap(), b"\0\0\0\x20ftypisom");
        // no scratch dirs left behind
        let left: Vec<_> = std::fs::read_dir(dir.join("remote/7"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(left.len(), 1, "{left:?}");
        // cached: a yt-dlp that would fail is never run
        let broken = fake(&dir, "exit 1");
        assert_eq!(
            fetch_media(&broken, &cache, 7, url).items[0]
                .path
                .as_deref(),
            Some(path.as_str())
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn refusals() {
        let dir = scratch();
        let cache = Cache::new(&dir);
        let url = "http://127.0.0.1:9/v";
        // a playlist under a media name is not cached (a player would fetch its segments)
        let playlist = fake(
            &dir,
            r#"while [ "$1" != "-o" ]; do shift; done; printf '#EXTM3U\n#EXTINF:1,\nhttp://127.0.0.1:9/a.ts\n' > "$(dirname "$2")/media.mp4""#,
        );
        assert!(
            fetch_media(&playlist, &cache, 5, url).items[0]
                .refused
                .as_deref()
                .unwrap()
                .contains("not a media container")
        );
        // an unknown-size download is killed as soon as it passes the cap, not at the timeout
        let start = std::time::Instant::now();
        let huge = Remote {
            media_max_bytes: 1000,
            media_timeout_secs: 30,
            ..fake(
                &dir,
                r#"while [ "$1" != "-o" ]; do shift; done; f="$(dirname "$2")/media.mp4"; while true; do head -c 4096 /dev/zero >> "$f"; sleep 0.05; done"#,
            )
        };
        assert_eq!(
            fetch_media(&huge, &cache, 6, url).items[0]
                .refused
                .as_deref(),
            Some(TOO_BIG)
        );
        // the same wording when the file is whole but over the cap
        let big = Remote {
            media_max_bytes: 4,
            ..fake(&dir, WRITE_MP4)
        };
        assert_eq!(
            fetch_media(&big, &cache, 8, url).items[0]
                .refused
                .as_deref(),
            Some(TOO_BIG)
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        // rules first: no yt-dlp runs for a private address
        let private = Remote {
            allow_hosts: vec![],
            ..fake(&dir, WRITE_MP4)
        };
        assert_eq!(
            fetch_media(&private, &cache, 1, url).items[0]
                .refused
                .as_deref(),
            Some("private address")
        );
        // nothing playable
        let junk = fake(
            &dir,
            r#"while [ "$1" != "-o" ]; do shift; done; printf x > "$(dirname "$2")/media.html""#,
        );
        assert!(
            fetch_media(&junk, &cache, 2, url).items[0]
                .refused
                .as_deref()
                .unwrap()
                .contains("no playable file")
        );
        // a hang is killed
        let start = std::time::Instant::now();
        let hang = Remote {
            media_timeout_secs: 1,
            ..fake(&dir, "sleep 30")
        };
        assert!(
            fetch_media(&hang, &cache, 3, url).items[0]
                .refused
                .as_deref()
                .unwrap()
                .contains("timed out")
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        // no yt-dlp at all
        let none = Remote {
            ytdlp: "/nonexistent/yt-dlp".into(),
            ..remote()
        };
        assert!(
            fetch_media(&none, &cache, 4, url).items[0]
                .refused
                .as_deref()
                .unwrap()
                .contains("set [remote] ytdlp")
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn stream_delivery_returns_a_checked_url() {
        let dir = scratch();
        let cache = Cache::new(&dir);
        let ok = Remote {
            media_delivery: MediaDelivery::Stream,
            ..fake(&dir, "echo http://127.0.0.1:9/stream.mp4")
        };
        let r = fetch_media(&ok, &cache, 1, "http://127.0.0.1:9/page");
        assert_eq!(
            r.items[0].stream.as_deref(),
            Some("http://127.0.0.1:9/stream.mp4")
        );
        assert_eq!(r.items[0].path, None);
        let elsewhere = Remote {
            media_delivery: MediaDelivery::Stream,
            ..fake(&dir, "echo http://10.0.0.1/stream.mp4")
        };
        let r = fetch_media(&elsewhere, &cache, 1, "http://127.0.0.1:9/page");
        assert!(
            r.items[0]
                .refused
                .as_deref()
                .unwrap()
                .starts_with("stream URL refused")
        );
        // split audio+video: two URLs, and the player takes one
        let split = Remote {
            media_delivery: MediaDelivery::Stream,
            ..fake(
                &dir,
                "echo http://127.0.0.1:9/v.mp4; echo http://127.0.0.1:9/a.m4a",
            )
        };
        let why = fetch_media(&split, &cache, 1, "http://127.0.0.1:9/page").items[0]
            .refused
            .clone()
            .unwrap();
        assert!(why.contains("2 stream URLs"), "{why}");
        // a bad second URL is refused as such, not silently dropped
        let bad_second = Remote {
            media_delivery: MediaDelivery::Stream,
            ..fake(
                &dir,
                "echo http://127.0.0.1:9/v.mp4; echo http://10.0.0.1/a.m4a",
            )
        };
        assert!(
            fetch_media(&bad_second, &cache, 1, "http://127.0.0.1:9/page").items[0]
                .refused
                .as_deref()
                .unwrap()
                .starts_with("stream URL refused")
        );
        std::fs::remove_dir_all(dir).ok();
    }
}
