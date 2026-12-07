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
//! Formats, never taller than `media_height`. A download over `media_max_bytes` tries again a
//! step lower ([`fallback_heights`]: 720, 480, 360, 240), all within one `media_timeout_secs`:
//! a long video plays at a lower height instead of not at all.
//!
//! - `download` with `ffmpeg` found (`[remote] ffmpeg`): the best video merged with the best
//!   audio into one `.mp4` (YouTube serves almost nothing else now), else one file with both,
//!   else audio alone. The `media_max_bytes` cap applies to the merged file.
//! - `download` without ffmpeg: one file with both, else audio alone — so a site that only
//!   serves them separately plays as audio.
//! - `stream`: the player takes one URL, so nothing is merged. One file with both, else audio
//!   alone; a site that serves video and audio only separately is refused with a pointer to
//!   `download`, rather than quietly playing its audio.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use clipborg_ipc::remote::MEDIA_EXTS;
use clipborg_ipc::{FetchItem, FetchResp};

use super::page::{is_executable, on_path, resolve_checked, run_bounded_in};
use super::{Cache, check_url, refused};
use crate::config::{MediaDelivery, Remote};

/// The one wording for "over `media_max_bytes`", whichever path noticed.
pub(super) const TOO_BIG: &str = "larger than media_max_bytes";

/// One file with audio and video, no taller than `height` (a real limit: there is no uncapped
/// video fallback), else the best audio-only format.
fn format(height: u32) -> String {
    format!("b[height<={height}][acodec!=none][vcodec!=none]/ba")
}

/// `download` with ffmpeg: the best video no taller than `height` plus the best audio, merged;
/// then what [`format`] picks.
fn merge_format(height: u32) -> String {
    format!("bv*[height<={height}]+ba/{}", format(height))
}

/// `stream`: [`format`], with separate video + audio tried before audio alone, so `-g` prints
/// two URLs (refused: the player takes one) instead of silently settling for the audio.
fn stream_format(height: u32) -> String {
    format!("b[height<={height}][acodec!=none][vcodec!=none]/bv*[height<={height}]+ba/ba")
}

/// The container separate video and audio are merged into.
const MERGE_EXT: &str = "mp4";

/// A tool named in `[remote]`: a name on `PATH`, or a path (`~` expanded).
fn find_tool(name: &str) -> Option<PathBuf> {
    let y = name.trim();
    if y.contains('/') {
        let p = crate::config::expand_home(Path::new(y));
        is_executable(&p).then_some(p)
    } else {
        on_path(y)
    }
}

/// The `yt-dlp` to run.
fn find_ytdlp(remote: &Remote) -> Option<PathBuf> {
    find_tool(&remote.ytdlp)
}

/// The `ffmpeg` yt-dlp merges with, if there is one.
fn find_ffmpeg(remote: &Remote) -> Option<PathBuf> {
    find_tool(&remote.ffmpeg)
}

/// The flags every run shares, up to and including `-f`, whose value the caller adds.
fn common_args() -> Vec<OsString> {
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
    .collect()
}

/// A download without merging: [`format`].
#[cfg(test)]
fn download_argv(remote: &Remote, url: &str, out_template: &Path) -> Vec<OsString> {
    download_argv_with(remote, remote.media_height, url, out_template, None)
}

/// The heights a download tries, tallest first: `media_height`, then each lower step. A long
/// video's 720p track is often past `media_max_bytes` (a 25-minute YouTube video's is about
/// 110 MB against the 100 MB default), and yt-dlp then aborts it and exits 0 with no file; a
/// lower height usually fits, and plays, where failing played nothing.
fn fallback_heights(max: u32) -> Vec<u32> {
    let mut heights = vec![max];
    heights.extend([720, 480, 360, 240].into_iter().filter(|h| *h < max));
    heights
}

/// A download; with `ffmpeg`, separate video and audio are merged ([`merge_format`]) by that
/// ffmpeg. `--max-filesize` is per format, so the merged file is checked again afterwards.
pub(super) fn download_argv_with(
    remote: &Remote,
    height: u32,
    url: &str,
    out_template: &Path,
    ffmpeg: Option<&Path>,
) -> Vec<OsString> {
    let mut argv = common_args();
    match ffmpeg {
        Some(ff) => {
            argv.push(merge_format(height).into());
            argv.push("--merge-output-format".into());
            argv.push(MERGE_EXT.into());
            argv.push("--ffmpeg-location".into());
            argv.push(ff.into());
        }
        None => argv.push(format(height).into()),
    }
    argv.push("--max-filesize".into());
    argv.push(remote.media_max_bytes.to_string().into());
    argv.push("-o".into());
    argv.push(out_template.into());
    argv.push("--".into());
    argv.push(url.into());
    argv
}

pub(super) fn stream_argv(remote: &Remote, url: &str) -> Vec<OsString> {
    let mut argv = common_args();
    argv.push(stream_format(remote.media_height).into());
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
        MediaDelivery::Download => download(remote, cache, entry_id, url, &ytdlp, limit)
            .map(|p| FetchItem::fetched(url, p.to_string_lossy())),
        MediaDelivery::Stream => {
            resolve_stream(remote, url, &ytdlp, limit).map(|s| FetchItem::streaming(url, s))
        }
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
    let ffmpeg = find_ffmpeg(remote);
    // a merged download is its own cache entry, so an audio-only file cached before ffmpeg
    // was installed is not served forever after
    let merge = if ffmpeg.is_some() { "+av" } else { "" };
    let key = Cache::key(&format!("{url}#media{}{merge}", remote.media_height));
    // A file cached under a larger `media_max_bytes` is not served once the cap is lowered:
    // fetch again, and the step-down below finds a height that fits the new cap.
    // The oversized file is removed, not just skipped: the new download may get another
    // extension, and a stale hit left beside it would be found (and refetched) every time.
    if let Some(hit) = cache.lookup(entry_id, &key).filter(|p| has_media_ext(p)) {
        if std::fs::metadata(&hit).is_ok_and(|m| m.len() <= remote.media_max_bytes) {
            return Ok(hit);
        }
        let _ = std::fs::remove_file(&hit);
    }
    let work = cache
        .scratch_dir(entry_id)
        .map_err(|e| format!("cache: {e:#}"))?;
    // While merging, both parts and the merged file sit in `work` at once: up to twice a
    // merged file that is within the cap. Past that the merged file can't fit; under it, the
    // size check below has the last word.
    let cap = if ffmpeg.is_some() {
        remote.media_max_bytes.saturating_mul(2)
    } else {
        remote.media_max_bytes
    };
    // One deadline for every attempt: falling back must not stretch media_timeout_secs.
    let deadline = Instant::now() + limit;
    let mut result = Err(format!(
        "yt-dlp produced no playable file (or it was {TOO_BIG})"
    ));
    for height in fallback_heights(remote.media_height) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match attempt(
            remote,
            height,
            url,
            ytdlp,
            ffmpeg.as_deref(),
            left,
            &work,
            cap,
        ) {
            Ok(file) => {
                result = adopt(cache, entry_id, &key, &file);
                break;
            }
            Err(Attempt::TooBig(why)) => {
                result = Err(why);
                // a part left by the aborted attempt would count against the next one's cap
                let _ = std::fs::remove_dir_all(&work);
                if let Err(e) = std::fs::create_dir_all(&work) {
                    result = Err(format!("cache: {e}"));
                    break;
                }
            }
            Err(Attempt::Failed(why)) => {
                result = Err(why);
                break;
            }
        }
    }
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// Why one height's download didn't produce a file.
enum Attempt {
    /// Too big (or nothing came out: yt-dlp exits 0 with no file when `--max-filesize`
    /// aborts): a lower height may fit.
    TooBig(String),
    /// Anything else; a lower height would fail the same way.
    Failed(String),
}

/// One download at `height` into `work`: the finished `media.<ext>`, within the cap.
#[allow(clippy::too_many_arguments)]
fn attempt(
    remote: &Remote,
    height: u32,
    url: &str,
    ytdlp: &Path,
    ffmpeg: Option<&Path>,
    limit: Duration,
    work: &Path,
    cap: u64,
) -> Result<PathBuf, Attempt> {
    let failed = |e: String| Attempt::Failed(e);
    let argv = download_argv_with(remote, height, url, &work.join("media.%(ext)s"), ffmpeg);
    run_bounded_in(ytdlp, &argv, limit, work, cap).map_err(|e| {
        if e == TOO_BIG {
            Attempt::TooBig(e)
        } else {
            Attempt::Failed(e.replace("the browser", "yt-dlp"))
        }
    })?;
    // `media.<ext>`, the finished file — not a part (`media.f137.mp4`) left over from a merge
    let file = std::fs::read_dir(work)
        .map_err(|e| failed(e.to_string()))?
        .flatten()
        .map(|e| e.path())
        .find(|p| has_media_ext(p) && p.file_stem().is_some_and(|s| s == "media"))
        .ok_or_else(|| {
            Attempt::TooBig(format!(
                "yt-dlp produced no playable file (or it was {TOO_BIG})"
            ))
        })?;
    let len = std::fs::metadata(&file)
        .map_err(|e| failed(e.to_string()))?
        .len();
    if len > remote.media_max_bytes {
        return Err(Attempt::TooBig(TOO_BIG.into()));
    }
    Ok(file)
}

/// Check the downloaded file's bytes, then move it into the cache.
fn adopt(cache: &Cache, entry_id: i64, key: &str, file: &Path) -> Result<PathBuf, String> {
    // by its bytes, not its name: a playlist or manifest saved as `media.mp4` would make
    // the player go out to the network on its own
    let mut head = [0u8; 16];
    let n = std::io::Read::read(
        &mut std::fs::File::open(file).map_err(|e| e.to_string())?,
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
        .adopt(entry_id, key, &ext, file)
        .map_err(|e| format!("cache: {e:#}"))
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
            "yt-dlp returned {} stream URLs (separate audio and video); the player takes one, \
             so video needs media_delivery = \"download\" (with ffmpeg)",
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
        let script = dir.join("fake-ytdlp");
        crate::remote::write_test_script(&script, body);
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

    /// A cached file over a since-lowered `media_max_bytes` is not served: it is dropped and
    /// fetched again under the new cap.
    #[test]
    fn a_lowered_cap_refetches() {
        let dir = scratch();
        let cache = Cache::new(&dir);
        let url = "http://127.0.0.1:9/v.mp4";
        let first = fetch_media(&fake(&dir, WRITE_MP4), &cache, 7, url).items[0]
            .path
            .clone()
            .expect("a path");
        let size = std::fs::metadata(&first).unwrap().len();
        // the cap drops below the cached file, and this yt-dlp fails: no stale hit is served
        let lowered = Remote {
            media_max_bytes: size - 1,
            ..fake(&dir, "exit 1")
        };
        let again = &fetch_media(&lowered, &cache, 7, url).items[0];
        assert_eq!(again.path, None, "{again:?}");
        assert!(!Path::new(&first).exists(), "the oversized file is removed");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn heights_step_down_from_the_configured_one() {
        assert_eq!(fallback_heights(720), [720, 480, 360, 240]);
        assert_eq!(fallback_heights(1080), [1080, 720, 480, 360, 240]);
        assert_eq!(fallback_heights(360), [360, 240]);
        assert_eq!(fallback_heights(144), [144]);
    }

    /// yt-dlp aborts a format over `--max-filesize` and exits 0 with no file. The download
    /// then tries the next height down instead of failing, within the one deadline.
    #[test]
    fn a_download_too_big_at_one_height_falls_back_to_a_lower_one() {
        let dir = scratch();
        let cache = Cache::new(&dir);
        let log = dir.join("formats.log");
        let r = fake(
            &dir,
            &format!(
                r#"prev=""; for a in "$@"; do [ "$prev" = "-f" ] && f="$a"; [ "$prev" = "-o" ] && o="$a"; prev="$a"; done
echo "$f" >> '{}'
case "$f" in *"height<=360]"*) printf '\000\000\000\040ftypisom' > "$(dirname "$o")/media.mp4";; esac"#,
                log.display()
            ),
        );
        let got = fetch_media(&r, &cache, 9, "http://127.0.0.1:9/long");
        let path = got.items[0].path.clone().expect("played at a lower height");
        assert!(path.contains("/remote/9/"), "{path}");
        let tried: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            // the first `height<=N` of each `-f`, merged (ffmpeg found) or not
            .map(|l| {
                let n = &l[l.find("height<=").unwrap() + 8..];
                n[..n.find(']').unwrap()].to_string()
            })
            .collect();
        assert_eq!(tried, ["720", "480", "360"], "{tried:?}");
        // a failure that is not about size does not walk down the heights
        let log2 = dir.join("failed.log");
        let broken = fake(&dir, &format!("echo x >> '{}'; exit 1", log2.display()));
        assert!(
            fetch_media(&broken, &cache, 10, "http://127.0.0.1:9/gone").items[0]
                .refused
                .is_some()
        );
        assert_eq!(std::fs::read_to_string(&log2).unwrap().lines().count(), 1);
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
            ..fake(&dir, "echo http://10.0.0.1/stream.mp4") // ip-gate-allow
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
                "echo http://127.0.0.1:9/v.mp4; echo http://10.0.0.1/a.m4a", // ip-gate-allow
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

    // ---- merging separate video and audio (download + ffmpeg) ------------------------

    const MERGE_SEL: &str = "bv*[height<=720]+ba/b[height<=720][acodec!=none][vcodec!=none]/ba";
    const PLAIN_SEL: &str = "b[height<=720][acodec!=none][vcodec!=none]/ba";

    /// A fake yt-dlp that reads `-f`, `--merge-output-format`, `--ffmpeg-location` and `-o`
    /// into `$sel`, `$mof`, `$ffl` and `$d` (the output directory), then runs `rest`.
    fn fake_parsing(dir: &Path, rest: &str) -> Remote {
        fake(
            dir,
            &format!(
                r#"sel=; mof=; ffl=; out=
while [ $# -gt 0 ]; do
  case "$1" in
    -f) sel=$2; shift;;
    --merge-output-format) mof=$2; shift;;
    --ffmpeg-location) ffl=$2; shift;;
    -o) out=$2; shift;;
    --) break;;
  esac
  shift
done
d=$(dirname "$out")
{rest}"#
            ),
        )
    }

    /// A stand-in ffmpeg: only ever checked for, never run (the fake yt-dlp "merges").
    fn with_ffmpeg(dir: &Path, r: Remote) -> Remote {
        let ff = dir.join("fake-ffmpeg");
        crate::remote::write_test_script(&ff, "exit 1");
        Remote {
            ffmpeg: ff.to_string_lossy().into_owned(),
            ..r
        }
    }

    fn no_ffmpeg(r: Remote) -> Remote {
        Remote {
            ffmpeg: "/nonexistent/ffmpeg".into(),
            ..r
        }
    }

    #[test]
    fn merge_argv_only_with_ffmpeg() {
        let s = |v: Vec<OsString>| -> Vec<String> {
            v.iter().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        let url = "https://example.com/v";
        let out = Path::new("/c/w/media.%(ext)s");
        let m = s(download_argv_with(
            &remote(),
            720,
            url,
            out,
            Some(Path::new("/opt/ff/ffmpeg")),
        ));
        let after = |flag: &str| m[m.iter().position(|a| a == flag).unwrap() + 1].clone();
        assert_eq!(after("-f"), MERGE_SEL);
        assert_eq!(after("--merge-output-format"), "mp4");
        assert_eq!(after("--ffmpeg-location"), "/opt/ff/ffmpeg");
        assert!(m.contains(&"--ignore-config".to_string()));
        assert_eq!(&m[m.len() - 2..], ["--", url]);
        let p = s(download_argv_with(&remote(), 720, url, out, None));
        assert!(p.contains(&PLAIN_SEL.to_string()));
        assert!(!p.contains(&"--merge-output-format".to_string()));
        assert!(!p.contains(&"--ffmpeg-location".to_string()));
    }

    #[test]
    fn download_merges_when_ffmpeg_is_there() {
        let dir = scratch();
        let cache = Cache::new(&dir);
        // checks it was asked to merge, then leaves a part behind next to the merged file
        let r = with_ffmpeg(
            &dir,
            fake_parsing(
                &dir,
                &format!(
                    r#"[ "$sel" = '{MERGE_SEL}' ] || exit 3
[ "$mof" = mp4 ] || exit 4
[ -x "$ffl" ] || exit 5
printf '\000\000\000\040ftypdash' > "$d/media.f137.mp4"
printf '\000\000\000\040ftypisommerged' > "$d/media.mp4""#
                ),
            ),
        );
        let item = &fetch_media(&r, &cache, 9, "http://127.0.0.1:9/v").items[0];
        let path = item.path.clone().unwrap_or_else(|| panic!("{item:?}"));
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"\0\0\0\x20ftypisommerged",
            "the merged file, not the part"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn download_without_ffmpeg_keeps_one_file() {
        let dir = scratch();
        let cache = Cache::new(&dir);
        let r = no_ffmpeg(fake_parsing(
            &dir,
            &format!(
                r#"[ "$sel" = '{PLAIN_SEL}' ] || exit 3
[ -z "$mof" ] && [ -z "$ffl" ] || exit 4
printf '\000\000\000\040ftypisom' > "$d/media.mp4""#
            ),
        ));
        let item = &fetch_media(&r, &cache, 10, "http://127.0.0.1:9/v").items[0];
        assert!(item.path.is_some(), "{item:?}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn oversize_merged_file_is_refused() {
        let dir = scratch();
        let cache = Cache::new(&dir);
        // each part (16 bytes) is within the cap; the merged file (48) is not
        let r = Remote {
            media_max_bytes: 40,
            ..with_ffmpeg(
                &dir,
                fake_parsing(
                    &dir,
                    r#"printf '\000\000\000\040ftypisom1234' > "$d/media.f137.mp4"
printf '\000\000\000\040ftypM4A 1234' > "$d/media.f140.m4a"
{ printf '\000\000\000\040ftypisom'; head -c 36 /dev/zero; } > "$d/media.mp4"
rm "$d/media.f137.mp4" "$d/media.f140.m4a""#,
                ),
            )
        };
        assert_eq!(
            fetch_media(&r, &cache, 11, "http://127.0.0.1:9/v").items[0]
                .refused
                .as_deref(),
            Some(TOO_BIG)
        );
        // nothing cached, nothing left in scratch
        assert_eq!(
            std::fs::read_dir(dir.join("remote/11")).map_or(0, |d| d.count()),
            0
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn stream_with_only_split_formats_points_at_download() {
        let dir = scratch();
        let cache = Cache::new(&dir);
        let stream_sel = "b[height<=720][acodec!=none][vcodec!=none]/bv*[height<=720]+ba/ba";
        let g: Vec<String> = stream_argv(&remote(), "http://127.0.0.1:9/page")
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(g.contains(&stream_sel.to_string()), "{g:?}");
        assert!(!g.contains(&"--merge-output-format".to_string()));
        // what yt-dlp -g prints for `bv*+ba`: the video URL, then the audio one
        let split = Remote {
            media_delivery: MediaDelivery::Stream,
            ..fake_parsing(
                &dir,
                &format!(
                    r#"[ "$sel" = '{stream_sel}' ] || exit 3
echo http://127.0.0.1:9/v.mp4; echo http://127.0.0.1:9/a.m4a"#
                ),
            )
        };
        let why = fetch_media(&split, &cache, 1, "http://127.0.0.1:9/page").items[0]
            .refused
            .clone()
            .unwrap();
        assert!(why.contains("media_delivery = \"download\""), "{why}");
        std::fs::remove_dir_all(dir).ok();
    }
}
