//! `fetch kind=page_thumb`: a URL clip's card — a viewport screenshot of the page, taken by a
//! headless browser, plus what the page says about itself (`og:` / `twitter:` / `<title>`).
//!
//! No web view anywhere: QtWebEngine crashes QuickShell and `gpui-webview` refuses native
//! Wayland, so both GUIs show this screenshot as an image. The browser is configurable
//! (`[remote] screenshot_browser` / `screenshot_args`); its argv is built as a list and never
//! passes through a shell, the URL is one argv element, the profile is a fresh directory that
//! is deleted afterwards (so no cookies, history or logins), the sandbox stays on, and the
//! process group is killed at `screenshot_timeout_secs`.
//!
//! The page URL passes every rule in [`super::check_url`], its name is resolved and checked
//! here, and the browser is pinned to that checked address (`--host-resolver-rules`), so a
//! rebinding DNS answer can't swap in a private one. What the rules can't reach is what the
//! page itself then does in the browser: its subresources, and any further navigation it makes
//! (a script or meta redirect, or a different answer to the browser than to the daemon's
//! metadata request) go wherever it points, as in any browser. Without a browser, the card
//! falls back to the page's `og:image`, fetched under the rules like any image.

use std::ffi::OsString;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use clipborg_ipc::{FetchItem, FetchResp, PageMeta, Viewport};

use super::{Cache, Target, check_url, download_from, fetch_image, image_ext, refused};
use crate::config::Remote;

/// Largest HTML read for metadata: the `<head>` is near the top.
const META_BYTES: u64 = 1024 * 1024;

/// A cached screenshot older than this (by file mtime) is taken again.
const SCREENSHOT_MAX_AGE: Duration = Duration::from_secs(24 * 3600);

/// What a page says, plus its `og:image` (kept here: it is only the thumbnail fallback).
#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Meta {
    pub title: Option<String>,
    pub site: Option<String>,
    pub description: Option<String>,
    pub image: Option<String>,
    /// Where the page really is after redirects, so a cache hit screenshots the same page
    /// the first fetch did. Absent in files cached before this field existed.
    #[serde(default)]
    pub final_url: Option<String>,
}

impl Meta {
    fn wire(&self) -> PageMeta {
        PageMeta {
            title: self.title.clone(),
            site: self.site.clone(),
            description: self.description.clone(),
        }
    }
}

/// The thumbnail's size: `screenshot_width` wide, the pane's shape.
pub(super) fn thumb_size(width: u32, viewport: Option<Viewport>) -> (u32, u32) {
    let h = match viewport {
        Some(v) if v.width > 0 && v.height > 0 => {
            (u64::from(width) * u64::from(v.height) / u64::from(v.width)) as u32
        }
        _ => width * 10 / 16,
    };
    (width, h.clamp(width / 4, width * 2))
}

pub(super) fn fetch_page(
    remote: &Remote,
    cache: &Cache,
    entry_id: i64,
    url: &str,
    viewport: Option<Viewport>,
) -> FetchResp {
    sweep_stale_profiles();
    let fail = |why: String| FetchResp {
        items: vec![refused(url.into(), why)],
        page: None,
    };
    let target = match check_url(remote, url) {
        Ok(t) => t,
        Err(why) => return fail(why),
    };
    if let Err(why) = resolve_checked(&target) {
        return fail(why);
    }

    let video = super::video::video_host(url);
    let (meta, page) = match load_meta(remote, cache, entry_id, url, video.as_ref(), false) {
        Ok(found) => found,
        Err(why) => {
            // The page itself is off limits, but a known thumbnail is a plain image under
            // the usual rules: show it, and no screenshot.
            if let Some(thumb) = video.as_ref().and_then(super::video::known_thumbnail) {
                let mut it = fetch_image(remote, cache, entry_id, &thumb);
                if it.path.is_some() {
                    it.url = url.into();
                    return FetchResp {
                        items: vec![it],
                        page: None,
                    };
                }
            }
            return fail(why);
        }
    };

    // A video page's own preview image beats a screenshot of its player (or its consent
    // wall); the screenshot stays the fallback.
    if video.is_some()
        && let Some(img) = meta.as_ref().and_then(|m| m.image.as_deref())
    {
        let mut it = fetch_image(remote, cache, entry_id, img);
        if it.path.is_some() {
            it.url = url.into();
            return FetchResp {
                items: vec![it],
                page: meta.as_ref().map(Meta::wire),
            };
        }
    }

    let (w, h) = thumb_size(remote.screenshot_width, viewport);
    let key = Cache::key(&format!("{page}#{w}x{h}"));
    let shot = match cache.lookup_fresh(entry_id, &key, SCREENSHOT_MAX_AGE) {
        Some(p) => Ok(p),
        None => screenshot(remote, &page, w, h).and_then(|png| {
            cache
                .store(entry_id, &key, "png", &png)
                .map_err(|e| format!("cache: {e:#}"))
        }),
    };
    let item = match shot {
        Ok(p) => FetchItem {
            url: url.into(),
            path: Some(p.to_string_lossy().into_owned()),
            refused: None,
            stream: None,
        },
        // No browser, or it failed: the page's own preview image, under the same rules.
        Err(why) => match meta.as_ref().and_then(|m| m.image.as_deref()) {
            Some(img) => {
                let mut it = fetch_image(remote, cache, entry_id, img);
                it.url = url.into();
                if let Some(r) = &mut it.refused {
                    *r = format!("{why}; og:image: {r}");
                }
                it
            }
            None => refused(url.into(), why),
        },
    };
    FetchResp {
        items: vec![item],
        page: meta.as_ref().map(Meta::wire),
    }
}

/// Metadata, and where the page really is: a redirect the rules refuse stops everything (the
/// browser would follow it too); any other failure (a bot wall, not HTML) only costs the
/// metadata. Cached per entry unless `fresh` (a `clipborg meta refetch`).
fn load_meta(
    remote: &Remote,
    cache: &Cache,
    entry_id: i64,
    url: &str,
    video: Option<&super::video::Host>,
    fresh: bool,
) -> Result<(Option<Meta>, String), String> {
    if !fresh && let Some(m) = cached_meta(cache, entry_id, url) {
        // `screenshot` re-runs the URL rules and the resolve check on this address.
        let page = m.final_url.clone().unwrap_or_else(|| url.to_string());
        let page = page_for(video, url, page);
        return Ok((Some(m), page));
    }
    let (mut m, page) = match video {
        // oEmbed first for the hosts that have it; their HTML is a consent wall in some
        // places and a megabyte of script in all of them
        Some(host) => match oembed(remote, host, url) {
            Some(m) => (Some(m), url.to_string()),
            None => page_meta(remote, url)?,
        },
        None => page_meta(remote, url)?,
    };
    let page = page_for(video, url, page);
    // Only a result carrying something the site itself said is worth remembering; a bare
    // known thumbnail is not, or one transient failure becomes a permanent title-less card.
    let derived = worth_caching(&m);
    // YouTube's thumbnail is known from the id alone
    if let Some(host) = video {
        let m = m.get_or_insert_with(Meta::default);
        m.image = m
            .image
            .take()
            .or_else(|| super::video::known_thumbnail(host));
    }
    if let Some(m) = &mut m {
        m.final_url = Some(page.clone());
        if derived && let Ok(json) = serde_json::to_vec(m) {
            let _ = cache.store(entry_id, &meta_key(url), "json", &json);
        }
    }
    Ok((m, page))
}

/// What a URL clip's page says about itself, under every rule [`fetch_page`] applies, without
/// a browser or any image: what `[remote] metadata` saves on the entry. `Ok(None)` = the page
/// was reachable but said nothing readable.
pub(super) fn page_info(
    remote: &Remote,
    cache: &Cache,
    entry_id: i64,
    url: &str,
    fresh: bool,
) -> Result<Option<PageMeta>, String> {
    let target = check_url(remote, url)?;
    resolve_checked(&target)?;
    let video = super::video::video_host(url);
    let (meta, _) = load_meta(remote, cache, entry_id, url, video.as_ref(), fresh)?;
    Ok(meta.as_ref().map(Meta::wire))
}

/// The page's HTML metadata, and the URL its redirects ended at. `Err` only when a rule
/// refused a hop (the browser would follow it too); any other failure — a bot wall, not HTML —
/// only costs the metadata.
fn page_meta(remote: &Remote, url: &str) -> Result<(Option<Meta>, String), String> {
    match download_from(remote, url, "text/html,application/xhtml+xml", META_BYTES) {
        Ok((body, final_url)) => Ok((
            Some(parse_meta(&String::from_utf8_lossy(&body), &final_url)),
            final_url,
        )),
        Err(e) if e.policy => Err(e.why),
        Err(_) => Ok((None, url.to_string())),
    }
}

/// Whether a metadata result carries anything the site itself said (call before a known
/// thumbnail is filled in).
fn worth_caching(m: &Option<Meta>) -> bool {
    m.as_ref().is_some_and(|m| {
        m.title.is_some() || m.site.is_some() || m.description.is_some() || m.image.is_some()
    })
}

/// Where the screenshot goes: the canonical URL for the video hosts that have one (so the
/// same clip is one cache entry whichever path found it, and share trackers never reach the
/// browser), otherwise where the fetch ended.
fn page_for(video: Option<&super::video::Host>, url: &str, found: String) -> String {
    match video {
        Some(super::video::Host::Other) | None => found,
        Some(host) => super::video::canonical(host, url),
    }
}

/// A video host's oEmbed answer, under the same rules as everything else.
fn oembed(remote: &Remote, host: &super::video::Host, url: &str) -> Option<Meta> {
    let endpoint = super::video::oembed_url(host, url)?;
    let (body, _) = download_from(remote, &endpoint, "application/json", 256 * 1024).ok()?;
    super::video::parse_oembed(&body)
}

fn meta_key(url: &str) -> String {
    Cache::key(&format!("{url}#meta"))
}

fn cached_meta(cache: &Cache, entry_id: i64, url: &str) -> Option<Meta> {
    let p = cache.lookup(entry_id, &meta_key(url))?;
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

/// The address the page's name resolves to, if it is allowed: public, or the host is
/// allowlisted. `None` for an IP literal (already checked).
pub(super) fn resolve_checked(t: &Target) -> Result<Option<IpAddr>, String> {
    let host = t.uri.host().unwrap_or("").trim_matches(['[', ']']);
    if host.parse::<IpAddr>().is_ok() {
        return Ok(None);
    }
    let port = t
        .uri
        .port_u16()
        .unwrap_or(if t.uri.scheme_str() == Some("http") {
            80
        } else {
            443
        });
    let addrs: Vec<IpAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|_| "host not found".to_string())?
        .map(|a| a.ip())
        .collect();
    addrs
        .iter()
        .find(|ip| t.allow_private || super::is_public(**ip))
        .map(|ip| Some(*ip))
        .ok_or_else(|| {
            if addrs.is_empty() {
                "host not found".into()
            } else {
                "private address".into()
            }
        })
}

// ---- the browser ----------------------------------------------------------------------

/// Chromium-family headless flags. Sandbox on (never `--no-sandbox`); no proxy, extensions,
/// sync, first-run, background or component traffic; `--virtual-time-budget` lets the page
/// settle before the capture.
const CHROMIUM_ARGS: &[&str] = &[
    "--headless=new",
    "--hide-scrollbars",
    "--mute-audio",
    "--no-first-run",
    "--no-default-browser-check",
    "--no-proxy-server",
    "--disable-extensions",
    "--disable-sync",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-default-apps",
    "--deny-permission-prompts",
    "--user-data-dir={profile}",
    "--window-size={width},{height}",
    "--virtual-time-budget=5000",
    "--screenshot={out}",
];

/// Chromium first: distro `brave` launchers read the user's `brave-flags.conf` and load
/// policy-installed extensions, and one such setup was seen to keep `--headless` running until
/// the timeout with a fresh profile, where Chromium took half a second. Brave still works when
/// named in `screenshot_browser`, if it behaves on that machine.
const AUTO_BROWSERS: &[&str] = &[
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
    "brave",
    "brave-browser",
];

/// The browser to run: the configured one (a path, or a name on `PATH`), else the first
/// Chromium-family browser on `PATH`.
pub(super) fn find_browser(remote: &Remote) -> Option<PathBuf> {
    match remote.screenshot_browser.as_deref() {
        Some(b) if b.contains('/') => {
            let p = crate::config::expand_home(Path::new(b));
            is_executable(&p).then_some(p)
        }
        Some(name) => on_path(name),
        None => AUTO_BROWSERS.iter().find_map(|n| on_path(n)),
    }
}

pub(super) fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| is_executable(p))
}

pub(super) fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The browser's argv: `screenshot_args` (or the built-in flags plus the resolver pin) with
/// the placeholders filled in, the URL always one element of its own.
pub(super) fn build_argv(
    remote: &Remote,
    url: &str,
    out: &Path,
    profile: &Path,
    (w, h): (u32, u32),
    pin: Option<(&str, IpAddr)>,
) -> Vec<OsString> {
    // Placeholders are substituted anywhere in an argument (`--app={url}`), in one pass over
    // the template so a substituted value (a URL containing `{out}`) is never re-expanded.
    let fill = |a: &str| -> OsString {
        let mut res = String::with_capacity(a.len());
        let mut rest = a;
        while let Some(i) = rest.find('{') {
            res.push_str(&rest[..i]);
            rest = &rest[i..];
            let (val, len) = if rest.starts_with("{url}") {
                (url.to_string(), 5)
            } else if rest.starts_with("{out}") {
                (out.to_string_lossy().into_owned(), 5)
            } else if rest.starts_with("{profile}") {
                (profile.to_string_lossy().into_owned(), 9)
            } else if rest.starts_with("{width}") {
                (w.to_string(), 7)
            } else if rest.starts_with("{height}") {
                (h.to_string(), 8)
            } else {
                ("{".to_string(), 1)
            };
            res.push_str(&val);
            rest = &rest[len..];
        }
        res.push_str(rest);
        res.into()
    };
    let pin_flag: Option<OsString> = pin.map(|(host, ip)| {
        let ip = match ip {
            IpAddr::V6(v6) => format!("[{v6}]"),
            IpAddr::V4(v4) => v4.to_string(),
        };
        format!("--host-resolver-rules=MAP {host} {ip}").into()
    });
    if !remote.screenshot_args.is_empty() {
        // A custom template is pinned too: the flag goes first, and any resolver rules the
        // template carries itself are dropped (a later one would override ours).
        let mut argv: Vec<OsString> = pin_flag.into_iter().collect();
        argv.extend(
            remote
                .screenshot_args
                .iter()
                .filter(|a| !a.starts_with("--host-resolver-rules"))
                .map(|a| fill(a)),
        );
        return argv;
    }
    let mut argv: Vec<OsString> = CHROMIUM_ARGS.iter().map(|a| fill(a)).collect();
    argv.extend(pin_flag);
    // `--` ends the flags: a URL can never be read as one.
    argv.push("--".into());
    argv.push(url.into());
    argv
}

/// Run the browser once; the PNG it wrote, or why not.
fn screenshot(remote: &Remote, url: &str, w: u32, h: u32) -> Result<Vec<u8>, String> {
    let browser =
        find_browser(remote).ok_or("no screenshot browser (set [remote] screenshot_browser)")?;
    let target = check_url(remote, url)?;
    // Resolved again here (fetch_page checked once already): the answer pinned below is the one
    // this call checked, so a rebind between the two lookups can't reach the browser; it can
    // only make this lookup fail or differ from the earlier, advisory one.
    let pin = resolve_checked(&target)?;
    let host = target.uri.host().unwrap_or("").to_string();

    let profile = throwaway_dir().map_err(|e| format!("profile dir: {e}"))?;
    let out = profile.join("shot.png");
    let argv = build_argv(
        remote,
        url,
        &out,
        &profile.join("profile"),
        (w, h),
        pin.map(|ip| (host.as_str(), ip)),
    );
    let result = run_bounded(
        &browser,
        &argv,
        Duration::from_secs(remote.screenshot_timeout_secs),
    )
    .and_then(|()| std::fs::read(&out).map_err(|_| "the browser wrote no screenshot".into()))
    .and_then(|png| match image_ext(&png) {
        Some("png") => Ok(png),
        _ => Err("the browser's screenshot is not a PNG".into()),
    });
    let _ = std::fs::remove_dir_all(&profile);
    result
}

/// A fresh `0700` directory for one run: created, never reused (`create_dir` fails on an
/// existing name, so nothing planted at the name is ever written into).
fn throwaway_dir() -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let dir = std::env::temp_dir().join(format!("clipborg-shot-{}-{nanos:09}", std::process::id()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

/// Run `bin argv…` in its own process group, no stdio, killed (the whole group) at `limit`.
/// The group goes on success too: a browser can leave helpers behind.
pub(super) fn run_bounded(bin: &Path, argv: &[OsString], limit: Duration) -> Result<(), String> {
    run_group(bin, argv, limit, false, None).map(drop)
}

/// [`run_bounded`], keeping what the program printed (a few lines: the pipe is read once it
/// has exited, so a chatty program would block on a full pipe and time out).
pub(super) fn run_capture(
    bin: &Path,
    argv: &[OsString],
    limit: Duration,
) -> Result<String, String> {
    run_group(bin, argv, limit, true, None)
}

/// [`run_bounded`] for a program that writes into `dir`: killed as soon as what it wrote there
/// passes `cap` bytes, because a size it can't know in advance (a chunked or segmented
/// download) is a size its own limit can't enforce.
pub(super) fn run_bounded_in(
    bin: &Path,
    argv: &[OsString],
    limit: Duration,
    dir: &Path,
    cap: u64,
) -> Result<(), String> {
    run_group(bin, argv, limit, false, Some((dir, cap))).map(drop)
}

/// Bytes in the regular files under `dir`, sub-directories included (symlinks are neither
/// followed nor counted), so a temp file or a nested directory counts against the cap too.
fn dir_bytes(dir: &Path) -> u64 {
    dir_bytes_at(dir, 0)
}

fn dir_bytes_at(dir: &Path, depth: u8) -> u64 {
    if depth > 8 {
        return 0;
    }
    std::fs::read_dir(dir).map_or(0, |it| {
        it.flatten()
            .filter_map(|e| Some((e.path(), e.path().symlink_metadata().ok()?)))
            .map(|(p, m)| {
                if m.is_file() {
                    m.len()
                } else if m.is_dir() {
                    dir_bytes_at(&p, depth + 1)
                } else {
                    0
                }
            })
            .sum()
    })
}

fn run_group(
    bin: &Path,
    argv: &[OsString],
    limit: Duration,
    capture: bool,
    watch: Option<(&Path, u64)>,
) -> Result<String, String> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    let mut child = Command::new(bin)
        .args(argv)
        .stdin(Stdio::null())
        .stdout(if capture {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("starting {}: {e}", bin.display()))?;
    // `process_group(0)` made the child its own group leader, so its pid is the group id.
    let group = child.id() as libc::pid_t;
    let deadline = Instant::now() + limit;
    // Wait for the leader to exit WITHOUT reaping it: while it is an unreaped zombie its pid,
    // and so the group id, can't be handed to another process, which makes the `killpg`
    // below safe to aim at helpers it left behind. Reaped only after the kill.
    let mut timed_out = false;
    let mut too_big = false;
    while !exited(group) {
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        if let Some((dir, cap)) = watch
            && dir_bytes(dir) > cap
        {
            too_big = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if group > 0 {
        // SAFETY: plain syscall on the group this function created, whose leader is not yet
        // reaped; ESRCH (everyone already gone) is fine.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    match status {
        _ if too_big => Err(super::media::TOO_BIG.into()),
        _ if timed_out => Err("the browser timed out".into()),
        s if s.success() => {
            let mut out = String::new();
            if let Some(mut o) = child.stdout.take() {
                let _ = o.by_ref().take(64 * 1024).read_to_string(&mut out);
            }
            Ok(out)
        }
        s => Err(format!("the browser failed ({s})")),
    }
}

/// Whether child `pid` has exited, leaving it unreaped (`WNOWAIT`).
fn exited(pid: libc::pid_t) -> bool {
    // SAFETY: `info` is plain data zeroed before the call; waitid only writes into it.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let r = libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        );
        if r == 0 {
            return info.si_pid() != 0;
        }
        // ECHILD: already reaped, so it has exited. Any error but EINTR is final too: ending
        // the wait (`child.wait()` then reports the real status) beats polling to the timeout.
        std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR)
    }
}

/// Remove browser profiles a crashed or killed daemon left in the temp dir: ours by name,
/// owned by us, untouched for an hour (a running screenshot is at most minutes old).
pub(super) fn sweep_stale_profiles() {
    use std::os::unix::fs::MetadataExt;
    let Ok(dir) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    let uid = unsafe { libc::getuid() };
    let hour = std::time::SystemTime::now() - Duration::from_secs(3600);
    for d in dir.flatten() {
        let stale = d
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with("clipborg-shot-"))
            && d.metadata().is_ok_and(|m| {
                m.is_dir() && m.uid() == uid && m.modified().is_ok_and(|t| t < hour)
            });
        if stale {
            let _ = std::fs::remove_dir_all(d.path());
        }
    }
}

// ---- metadata -------------------------------------------------------------------------

/// Title, site, description and preview image from a page's HTML, from (in that order of
/// trust) OpenGraph, Twitter cards, JSON-LD (`<script type="application/ld+json">`, schema.org
/// `VideoObject` / `Article` / …), schema.org microdata (`itemprop`), then `<title>` and
/// `description`. Regex over the markup and a JSON parse of the JSON-LD blocks: no DOM, and
/// nothing in the page is run.
pub(super) fn parse_meta(html: &str, page_url: &str) -> Meta {
    use regex::Regex;
    use std::sync::LazyLock;
    static META: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<(?:meta|link)\b[^>]*>").unwrap());
    static LD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?is)<script\b[^>]*type\s*=\s*["']?application/ld\+json["']?[^>]*>(.*?)</script>"#,
        )
        .unwrap()
    });
    static ATTR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)([a-z:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#).unwrap()
    });
    static TITLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<title\b[^>]*>(.*?)</title>").unwrap());

    let head = &html[..html.len().min(512 * 1024)];
    let head = &head[..(0..=head.len())
        .rev()
        .find(|i| head.is_char_boundary(*i))
        .unwrap_or(0)];
    let mut tags: Vec<(String, String)> = Vec::new();
    for m in META.find_iter(head) {
        let (mut key, mut content) = (None, None);
        for a in ATTR.captures_iter(m.as_str()) {
            let v = a
                .get(2)
                .or_else(|| a.get(3))
                .or_else(|| a.get(4))
                .map_or("", |v| v.as_str());
            match a[1].to_ascii_lowercase().as_str() {
                "property" | "name" => key = Some(v.to_ascii_lowercase()),
                // microdata, kept apart from `name=`: `itemprop="name"` is a title
                "itemprop" => key = Some(format!("itemprop:{}", v.to_ascii_lowercase())),
                "content" | "href" => content = Some(v.to_string()),
                _ => {}
            }
        }
        if let (Some(k), Some(c)) = (key, content) {
            tags.push((k, c));
        }
    }
    let ld = LD
        .captures_iter(head)
        .filter_map(|c| serde_json::from_str::<serde_json::Value>(c[1].trim()).ok())
        .fold(LdMeta::default(), |mut acc, v| {
            acc.absorb(&v, 0);
            acc
        });
    let get = |keys: &[&str], max: usize| -> Option<String> {
        keys.iter().find_map(|k| {
            tags.iter()
                .find(|(t, _)| t == k)
                .map(|(_, v)| clean(v, max))
                .filter(|v| !v.is_empty())
        })
    };
    let ld_clean = |v: &Option<String>, max| {
        v.as_deref()
            .map(|s| clean(s, max))
            .filter(|s| !s.is_empty())
    };
    let title = get(&["og:title", "twitter:title"], 300)
        .or_else(|| ld_clean(&ld.title, 300))
        .or_else(|| get(&["itemprop:name", "itemprop:headline"], 300))
        .or_else(|| {
            TITLE
                .captures(head)
                .map(|c| clean(&c[1], 300))
                .filter(|t| !t.is_empty())
        });
    let image = get(
        &[
            "og:image",
            "og:image:url",
            "og:image:secure_url",
            "twitter:image",
            "twitter:image:src",
        ],
        2048,
    )
    .or_else(|| ld_clean(&ld.image, 2048))
    .or_else(|| get(&["itemprop:thumbnailurl", "itemprop:image"], 2048))
    .and_then(|i| {
        let base: ureq::http::Uri = page_url.parse().ok()?;
        super::join_location(&base, &i).ok()
    });
    Meta {
        title,
        site: get(&["og:site_name", "application-name"], 120).or_else(|| ld_clean(&ld.site, 120)),
        description: get(&["og:description", "twitter:description"], 600)
            .or_else(|| ld_clean(&ld.description, 600))
            .or_else(|| get(&["itemprop:description"], 600))
            .or_else(|| get(&["description"], 600)),
        image,
        final_url: None,
    }
}

/// The first title / description / image / publisher found in a page's JSON-LD, which may be
/// one object, an array, or an `@graph`.
#[derive(Default)]
struct LdMeta {
    title: Option<String>,
    description: Option<String>,
    image: Option<String>,
    site: Option<String>,
}

impl LdMeta {
    fn absorb(&mut self, v: &serde_json::Value, depth: usize) {
        use serde_json::Value;
        if depth > 4 {
            return;
        }
        match v {
            Value::Array(items) => items.iter().for_each(|i| self.absorb(i, depth + 1)),
            Value::Object(o) => {
                if let Some(g) = o.get("@graph") {
                    self.absorb(g, depth + 1);
                }
                let s = |k: &str| o.get(k).and_then(Value::as_str).map(String::from);
                // site-wide and navigation nodes describe the site, not the content
                let types: Vec<&str> = match o.get("@type") {
                    Some(Value::String(t)) => vec![t.as_str()],
                    Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
                    _ => Vec::new(),
                };
                let has = |names: &[&str]| types.iter().any(|t| names.contains(t));
                let site_node = has(&[
                    "WebSite",
                    "Organization",
                    "Corporation",
                    "Person",
                    "BreadcrumbList",
                    "ListItem",
                    "SearchAction",
                ]);
                // an ImageObject names a picture (often the logo), not the page
                let skip = site_node || has(&["ImageObject"]);
                if !skip {
                    self.title = self
                        .title
                        .take()
                        .or_else(|| s("name").or_else(|| s("headline")));
                    self.description = self.description.take().or_else(|| s("description"));
                    self.image = self.image.take().or_else(|| {
                        ["thumbnailUrl", "image"]
                            .iter()
                            .find_map(|k| o.get(*k).and_then(ld_url))
                    });
                }
                self.site = self.site.take().or_else(|| {
                    o.get("publisher")
                        .and_then(|p| p.get("name"))
                        .and_then(Value::as_str)
                        .map(String::from)
                });
            }
            _ => {}
        }
    }
}

/// A JSON-LD image: a URL string, an `ImageObject` (`url` / `contentUrl`), or a list of either.
fn ld_url(v: &serde_json::Value) -> Option<String> {
    use serde_json::Value;
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => items.iter().find_map(ld_url),
        Value::Object(o) => o
            .get("url")
            .or_else(|| o.get("contentUrl"))
            .and_then(Value::as_str)
            .map(String::from),
        _ => None,
    }
}

/// Entities decoded, whitespace collapsed, at most `max` characters.
pub(super) fn clean(s: &str, max: usize) -> String {
    let decoded = decode_entities(s);
    let mut out: String = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > max {
        out = out.chars().take(max - 1).collect::<String>() + "…";
    }
    out
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail.find(';').filter(|e| *e <= 10);
        let decoded = end.and_then(|e| {
            let ent = &tail[1..e];
            let c = match ent {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" | "#39" => '\'',
                "nbsp" => ' ',
                _ => {
                    let n = ent.strip_prefix('#')?;
                    let code = match n.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => n.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, e + 1))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &tail[len..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipborg_ipc::RemoteMode;

    fn remote() -> Remote {
        Remote {
            page_thumbnails: RemoteMode::Ask,
            ..Default::default()
        }
    }

    #[test]
    fn thumbnails_take_the_panes_shape() {
        let v = |w, h| {
            Some(Viewport {
                width: w,
                height: h,
            })
        };
        assert_eq!(thumb_size(1280, v(600, 450)), (1280, 960));
        assert_eq!(thumb_size(1280, None), (1280, 800));
        // a sliver or a tower is clamped
        assert_eq!(thumb_size(1280, v(1000, 10)), (1280, 320));
        assert_eq!(thumb_size(1920, v(100, 1000)), (1920, 3840));
    }

    #[test]
    fn metadata_from_og_twitter_and_title() {
        let html = r#"<html><head>
            <title> Fallback &amp; title </title>
            <meta property="og:title" content="The &quot;Real&quot; Title">
            <meta content='A site' property='og:site_name'>
            <meta name="description" content="plain desc">
            <meta name="twitter:description" content="tw &#8212; desc">
            <meta property="og:image" content="/img/card.png">
            </head><body><script>alert(1)</script></body></html>"#;
        let m = parse_meta(html, "https://example.com/post/1");
        assert_eq!(m.title.as_deref(), Some("The \"Real\" Title"));
        assert_eq!(m.site.as_deref(), Some("A site"));
        assert_eq!(m.description.as_deref(), Some("tw \u{2014} desc"));
        assert_eq!(m.image.as_deref(), Some("https://example.com/img/card.png"));

        let m = parse_meta("<title>\n  Only\n  this </title>", "https://e.com/");
        assert_eq!(m.title.as_deref(), Some("Only this"));
        assert_eq!((m.site, m.description, m.image), (None, None, None));
        assert_eq!(parse_meta("", "https://e.com/"), Meta::default());
        let long = format!("<title>{}</title>", "x".repeat(1000));
        assert_eq!(
            parse_meta(&long, "https://e.com/")
                .title
                .unwrap()
                .chars()
                .count(),
            300
        );
    }

    #[test]
    fn only_page_derived_metadata_is_cached() {
        // both fetches failed: nothing from the site (fetch_page checks this before the
        // known thumbnail is filled in), so it must not be remembered
        assert!(!worth_caching(&None));
        assert!(!worth_caching(&Some(Meta::default())));
        assert!(worth_caching(&Some(Meta {
            title: Some("t".into()),
            ..Meta::default()
        })));
    }

    #[test]
    fn video_pages_use_the_canonical_url_on_every_path() {
        use super::super::video::Host;
        let id = || Host::YouTube {
            id: "dQw4w9WgXcQ".into(),
        };
        let raw = "https://youtu.be/dQw4w9WgXcQ?si=TRACKER";
        assert_eq!(
            page_for(Some(&id()), raw, raw.into()),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
        assert_eq!(
            page_for(
                Some(&Host::Other),
                "https://twitch.tv/x?a=1",
                "https://twitch.tv/x?a=1".into()
            ),
            "https://twitch.tv/x?a=1"
        );
        assert_eq!(
            page_for(None, "https://e.com/", "https://e.com/p".into()),
            "https://e.com/p"
        );
    }

    #[test]
    fn metadata_from_json_ld_and_microdata() {
        // JSON-LD in an @graph, image as an ImageObject list, publisher as the site
        let html = r#"<head><title>t</title>
            <script type="application/ld+json">{"@context":"https://schema.org","@graph":[
              {"@type":"WebSite","publisher":{"@type":"Organization","name":"Vid Site"}},
              {"@type":"VideoObject","name":"Video &amp; title","description":"About it",
               "thumbnailUrl":["/thumbs/1.jpg","/thumbs/2.jpg"]}]}</script>
            <script type="application/ld+json">not json at all</script></head>"#;
        let m = parse_meta(html, "https://v.example/watch/1");
        assert_eq!(m.title.as_deref(), Some("Video & title"));
        assert_eq!(m.description.as_deref(), Some("About it"));
        assert_eq!(m.site.as_deref(), Some("Vid Site"));
        assert_eq!(m.image.as_deref(), Some("https://v.example/thumbs/1.jpg"));

        // a WebSite node with its own name and logo, listed first, is not the content
        let html = r#"<script type="application/ld+json">{"@graph":[
              {"@type":"WebSite","name":"Vid Site","description":"Site blurb","image":"/logo.png"},
              {"@type":["Organization"],"name":"Vid Inc","logo":"/l.png","image":"/org.png"},
              {"@type":"BreadcrumbList","name":"Crumbs"},
              {"@type":"VideoObject","name":"The clip","description":"About the clip",
               "thumbnailUrl":"/thumbs/clip.jpg"}]}</script>"#;
        let m = parse_meta(html, "https://v.example/watch/1");
        assert_eq!(m.title.as_deref(), Some("The clip"));
        assert_eq!(m.description.as_deref(), Some("About the clip"));
        assert_eq!(
            m.image.as_deref(),
            Some("https://v.example/thumbs/clip.jpg")
        );

        // description order: og/twitter, JSON-LD, microdata, then plain meta description
        let html = r#"<meta name="description" content="plain">
            <meta itemprop="description" content="micro">
            <script type="application/ld+json">{"@type":"Article","description":"ld"}</script>"#;
        let m = parse_meta(html, "https://v.example/");
        assert_eq!(m.description.as_deref(), Some("ld"));
        let html = r#"<meta name="description" content="plain">
            <meta itemprop="description" content="micro">"#;
        let m = parse_meta(html, "https://v.example/");
        assert_eq!(m.description.as_deref(), Some("micro"));
        let m = parse_meta(
            r#"<meta name="description" content="plain">"#,
            "https://v.example/",
        );
        assert_eq!(m.description.as_deref(), Some("plain"));

        // microdata only
        let html = r#"<div itemscope itemtype="https://schema.org/VideoObject">
            <meta itemprop="name" content="Micro title">
            <meta itemprop="description" content="Micro desc">
            <link itemprop="thumbnailUrl" href="https://cdn.example/t.jpg"></div>"#;
        let m = parse_meta(html, "https://v.example/");
        assert_eq!(m.title.as_deref(), Some("Micro title"));
        assert_eq!(m.description.as_deref(), Some("Micro desc"));
        assert_eq!(m.image.as_deref(), Some("https://cdn.example/t.jpg"));

        // OpenGraph still wins over JSON-LD
        let html = r#"<meta property="og:title" content="OG">
            <script type="application/ld+json">{"name":"LD","image":{"url":"https://x/i.png"}}</script>"#;
        let m = parse_meta(html, "https://v.example/");
        assert_eq!(m.title.as_deref(), Some("OG"));
        assert_eq!(m.image.as_deref(), Some("https://x/i.png"));
    }

    #[test]
    fn argv_is_a_list_with_the_url_alone() {
        let r = remote();
        let url = "https://example.com/a b;rm -rf ~";
        let argv = build_argv(
            &r,
            url,
            Path::new("/t/shot.png"),
            Path::new("/t/profile"),
            (1280, 800),
            Some(("example.com", "93.184.215.14".parse().unwrap())),
        );
        let s: Vec<String> = argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(s.contains(&"--headless=new".to_string()));
        assert!(s.contains(&"--user-data-dir=/t/profile".to_string()));
        assert!(s.contains(&"--window-size=1280,800".to_string()));
        assert!(s.contains(&"--screenshot=/t/shot.png".to_string()));
        assert!(s.contains(&"--host-resolver-rules=MAP example.com 93.184.215.14".to_string()));
        assert!(!s.iter().any(|a| a.contains("no-sandbox")));
        assert_eq!(&s[s.len() - 2..], ["--", url]);

        let custom = Remote {
            screenshot_args: vec![
                "--screenshot".into(),
                "{out}".into(),
                "--window-size={width},{height}".into(),
                "{url}".into(),
            ],
            ..remote()
        };
        let argv = build_argv(
            &custom,
            url,
            Path::new("/o.png"),
            Path::new("/p"),
            (1366, 900),
            None,
        );
        let s: Vec<String> = argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(s, ["--screenshot", "/o.png", "--window-size=1366,900", url]);
    }

    #[test]
    fn custom_templates_are_pinned_and_substitute_inside_arguments() {
        let custom = Remote {
            screenshot_args: vec![
                "--host-resolver-rules=MAP * 10.0.0.1".into(),
                "--app={url}".into(),
                "--shot={out}:{width}x{height}:{profile}".into(),
            ],
            ..remote()
        };
        let argv = build_argv(
            &custom,
            "https://example.com/{out}",
            Path::new("/o.png"),
            Path::new("/p"),
            (1366, 900),
            Some(("example.com", "93.184.215.14".parse().unwrap())),
        );
        let s: Vec<String> = argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            s,
            [
                "--host-resolver-rules=MAP example.com 93.184.215.14",
                "--app=https://example.com/{out}",
                "--shot=/o.png:1366x900:/p",
            ]
        );
    }

    #[test]
    fn old_screenshots_are_a_cache_miss() {
        let dir = std::env::temp_dir().join(format!("clipborg-age-{}", std::process::id()));
        let cache = Cache::new(&dir);
        let p = cache.store(7, "k", "png", b"x").unwrap();
        let day = Duration::from_secs(24 * 3600);
        assert_eq!(cache.lookup_fresh(7, "k", day), Some(p.clone()));
        let f = std::fs::File::options().append(true).open(&p).unwrap();
        f.set_modified(std::time::SystemTime::now() - 2 * day)
            .unwrap();
        assert_eq!(cache.lookup_fresh(7, "k", day), None);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn browser_lookup() {
        let missing = Remote {
            screenshot_browser: Some("/nonexistent/brave".into()),
            ..remote()
        };
        assert_eq!(find_browser(&missing), None);
        let sh = Remote {
            screenshot_browser: Some("sh".into()),
            ..remote()
        };
        assert!(find_browser(&sh).is_some_and(|p| p.ends_with("sh")));
    }

    /// A stand-in browser (a shell script) writes the PNG, hangs, or writes junk.
    fn fake_browser(dir: &Path, body: &str) -> Remote {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("fake-browser");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        Remote {
            screenshot_browser: Some(script.to_string_lossy().into_owned()),
            screenshot_args: vec!["{out}".into(), "{url}".into()],
            screenshot_timeout_secs: 1,
            allow_hosts: vec!["127.0.0.1".into()],
            ..remote()
        }
    }

    #[test]
    fn screenshots_run_bounded() {
        let dir = std::env::temp_dir().join(format!("clipborg-fakeb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("src.png");
        std::fs::write(&png, super::super::tests_png()).unwrap();
        let url = "http://127.0.0.1:9/page";

        let ok = fake_browser(&dir, &format!("cp '{}' \"$1\"", png.display()));
        assert_eq!(
            screenshot(&ok, url, 1280, 800).unwrap(),
            super::super::tests_png()
        );

        let junk = fake_browser(&dir, "echo nope > \"$1\"");
        assert!(
            screenshot(&junk, url, 1280, 800)
                .unwrap_err()
                .contains("not a PNG")
        );

        let start = Instant::now();
        let hang = fake_browser(&dir, "sleep 30");
        assert_eq!(
            screenshot(&hang, url, 1280, 800).unwrap_err(),
            "the browser timed out"
        );
        assert!(start.elapsed() < Duration::from_secs(5));

        // the page rules run before any browser does
        let private = Remote {
            allow_hosts: vec![],
            ..ok.clone()
        };
        assert_eq!(
            screenshot(&private, url, 1280, 800).unwrap_err(),
            "private address"
        );
        std::fs::remove_dir_all(dir).ok();
    }
}
