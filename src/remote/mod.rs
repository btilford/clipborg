//! The daemon's one network path for previews: the IPC `fetch` op.
//!
//! The front-ends never fetch. A GUI asks the daemon for a clip's remote content, the daemon
//! applies `[remote]` (mode, host lists, limits) and the safety rules below, downloads into a
//! private cache under the image store, and answers with local paths. Both GUIs then render
//! only local files, so they behave the same by construction.
//!
//! The rules, checked on **every hop** of a redirect chain:
//! - nothing for a clip that looks like a credential (the built-in token shapes);
//! - `http` / `https` only; no `user:pass@` authority; no token-bearing query (`?token=`,
//!   `?sig=`, a JWT, a known token shape);
//! - no localhost, `*.local`, single-label or other internal names, and no private, loopback,
//!   link-local, CGNAT, multicast or reserved **addresses** — checked on the addresses the
//!   name actually resolves to, in the resolver ureq connects with, so a public name pointing
//!   at a private address (or rebinding to one) is refused too. `allow_hosts` exempts a host;
//! - `deny_hosts` always wins; a non-empty `allow_hosts` is the only hosts fetched from;
//! - a timeout and a body cap; no cookies (ureq's `cookies` feature is off); no proxy from the
//!   environment, which would resolve names where the address check can't see them.

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use clipborg_ipc::{FetchItem, FetchKind, FetchReq, FetchResp, RemoteMode};
use rusqlite::Connection;
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

use crate::config::{Config, Remote};
use crate::db;

mod media;
pub mod metadata;
mod page;
mod video;

/// The 1×1 PNG the tests serve, for the page tests too.
#[cfg(test)]
fn tests_png() -> Vec<u8> {
    tests::PNG.to_vec()
}

/// Write an executable `#!/bin/sh` stand-in (fake yt-dlp, fake browser) for a test to run.
///
/// Not `fs::write` + `chmod`: the test harness runs tests on parallel threads, and if any
/// of them forks while this thread holds the file open for writing, the child inherits
/// that fd until it execs. Executing the script inside that window fails with ETXTBSY
/// ("Text file busy") — seen as ~1 in 13 runs of the suite. `install` writes the file in
/// its own process, so this process never holds a write fd to the inode that runs.
#[cfg(test)]
fn write_test_script(path: &std::path::Path, body: &str) {
    let src = path.with_extension("src");
    std::fs::write(&src, format!("#!/bin/sh\n{body}\n")).unwrap();
    let st = std::process::Command::new("install")
        .args(["-m", "755"])
        .arg(&src)
        .arg(path)
        .status()
        .unwrap();
    assert!(st.success(), "install {}", path.display());
}

/// Redirect hops followed before giving up; each one is re-checked.
const MAX_REDIRECTS: usize = 5;
const USER_AGENT: &str = concat!("clipborg/", env!("CARGO_PKG_VERSION"));

// ---- the op ---------------------------------------------------------------------------

/// The IPC `fetch` op. `Err` refuses the whole request (mode off, a credential, no such
/// entry); per-URL refusals come back as items.
pub fn handle_fetch(
    conn: &Connection,
    config: &Config,
    req: FetchReq,
) -> Result<FetchResp, String> {
    let id = req.id.ok_or("missing id")?;
    match req.kind {
        FetchKind::Image => {
            if config.remote.preview_images == RemoteMode::Off {
                return Err("remote images are off ([remote] preview_images = \"off\")".into());
            }
        }
        FetchKind::PageThumb => {
            if config.remote.page_thumbnails == RemoteMode::Off {
                return Err("page thumbnails are off ([remote] page_thumbnails = \"off\")".into());
            }
        }
        FetchKind::Media => {
            if config.remote.media == RemoteMode::Off {
                return Err("remote media is off ([remote] media = \"off\")".into());
            }
        }
        FetchKind::Unknown => return Err("unknown fetch kind".into()),
    }
    let entry = db::get(conn, id).map_err(|e| e.to_string())?;
    let Some(content) = entry.content.as_deref() else {
        return Ok(FetchResp::default());
    };
    if let Some(rule) = crate::insert::secret_rule(content) {
        return Err(format!(
            "not fetching: the clip looks like a credential ({rule})"
        ));
    }

    let cache = Cache::new(&config.image_dir().map_err(|e| e.to_string())?);
    let resp = match req.kind {
        FetchKind::PageThumb => {
            let url = clipborg_ipc::remote::page_url(&entry).ok_or("not a URL clip")?;
            page::fetch_page(&config.remote, &cache, id, &url, req.viewport)
        }
        FetchKind::Media => {
            let url = clipborg_ipc::remote::page_url(&entry).ok_or("not a URL clip")?;
            media::fetch_media(&config.remote, &cache, id, &url)
        }
        _ => fetch_images(&config.remote, &cache, id, content, req.urls),
    };
    cache.sweep_orphans(|id| entry_exists(conn, id));
    cache.sweep_stale_work();
    let fresh: Vec<PathBuf> = resp
        .items
        .iter()
        .filter_map(|i| i.path.as_deref().map(PathBuf::from))
        .collect();
    cache.enforce_cap_keeping(config.remote.cache_max_bytes, &fresh);
    Ok(resp)
}

/// `kind = image`: the clip's Markdown / `<img>` images, in parallel.
fn fetch_images(
    remote: &Remote,
    cache: &Cache,
    id: i64,
    content: &str,
    urls: Vec<String>,
) -> FetchResp {
    let found = clipborg_ipc::remote::image_urls(content);
    let mut items: Vec<FetchItem> = Vec::new();
    let mut wanted: Vec<String> = Vec::new();
    if urls.is_empty() {
        wanted = found;
    } else {
        for u in urls {
            if found.contains(&u) {
                if !wanted.contains(&u) {
                    wanted.push(u);
                }
            } else {
                items.push(refused(u, "not an image of this clip"));
            }
        }
    }

    let fetched: Vec<FetchItem> = std::thread::scope(|s| {
        let handles: Vec<_> = wanted
            .iter()
            .map(|url| s.spawn(|| fetch_image(remote, cache, id, url)))
            .collect();
        handles
            .into_iter()
            .zip(&wanted)
            .map(|(h, url)| {
                h.join()
                    .unwrap_or_else(|_| refused(url.clone(), "internal error"))
            })
            .collect()
    });
    items.extend(fetched);
    FetchResp { items, page: None }
}

/// Whether entry `id` is still in the db. Only a definite "no such row" is `false`: a busy or
/// failing db must never read as "gone" and wipe a live clip's downloads.
fn entry_exists(conn: &Connection, id: i64) -> bool {
    use rusqlite::OptionalExtension;
    conn.query_row("SELECT 1 FROM entries WHERE id = ?1", [id], |_| Ok(()))
        .optional()
        .map_or(true, |row| row.is_some())
}

/// Drop the downloads of clips that are gone, so a clip's cache goes with it and a reused
/// entry id never inherits an old clip's files. Not called directly: every delete path goes
/// through [`delete_ids`] / [`prune`], which pair the db call with this. (The IPC `delete`
/// op removes its victims' downloads itself, by id.)
fn clear_deleted(conn: &Connection, config: &Config) {
    if let Ok(dir) = config.image_dir() {
        Cache::new(&dir).sweep_orphans(|id| entry_exists(conn, id));
    }
}

// The db calls that create, change or remove clips, each paired with the remote-content
// bookkeeping it owes. Use these, not `db::` directly, so a new insert/delete path can't forget
// the half that lives here.

/// [`db::insert_or_merge`], and a newly stored clip is classified (and, with `metadata = "on"`,
/// queued for a page read) like any other URL clip.
pub fn insert_or_merge(
    conn: &Connection,
    config: &Config,
    entry: &db::NewEntry,
) -> anyhow::Result<db::InsertOutcome> {
    let outcome = db::insert_or_merge(conn, entry, config.capture.dedup_window_secs)?;
    if let db::InsertOutcome::Inserted(id) = outcome {
        metadata::on_inserted(conn, config, id);
    }
    Ok(outcome)
}

/// [`db::edit_content`], and the new content is classified again.
///
/// New content passes the capture gate ([`crate::insert::refusal`]) first. One it would
/// have dropped is refused with an error and the entry keeps its old content: dropping the
/// entry would lose what the user had, and storing the edit would keep the secret.
pub fn edit_content(
    conn: &Connection,
    config: &Config,
    id: i64,
    content: &str,
) -> anyhow::Result<()> {
    if let Some(why) = crate::insert::refusal(&config.compiled_filters()?, content) {
        anyhow::bail!(
            "edit not saved: clipborg would not store the new content ({why}); \
             entry {id} is unchanged"
        );
    }
    db::edit_content(conn, id, content)?;
    metadata::on_inserted(conn, config, id);
    Ok(())
}

/// [`db::delete_ids`], and the victims' downloads go too. Returns the image files to unlink.
pub fn delete_ids(
    conn: &Connection,
    config: &Config,
    victims: &[db::Entry],
) -> anyhow::Result<Vec<String>> {
    let images = db::delete_ids(conn, victims)?;
    clear_deleted(conn, config);
    Ok(images)
}

/// [`db::prune`] by the configured retention, and the pruned clips' downloads go too. Returns
/// the image files to unlink.
pub fn prune(conn: &Connection, config: &Config) -> anyhow::Result<Vec<String>> {
    let images = db::prune(conn, &config.retention)?;
    clear_deleted(conn, config);
    Ok(images)
}

fn refused(url: String, why: impl Into<String>) -> FetchItem {
    FetchItem::refused(url, why)
}

/// One image: from the cache if it's there, else downloaded, checked to really be an image
/// (by its bytes, not its `Content-Type`), and cached.
fn fetch_image(remote: &Remote, cache: &Cache, entry_id: i64, url: &str) -> FetchItem {
    let key = Cache::key(url);
    // The policy applies to a cached file too: a tightened deny_hosts must stop serving it.
    if let Err(why) = check_url(remote, url) {
        return refused(url.into(), why);
    }
    if let Some(p) = cache.lookup(entry_id, &key) {
        return FetchItem::fetched(url, p.to_string_lossy());
    }
    let outcome = download(remote, url, "image/*").and_then(|bytes| {
        let ext = image_ext(&bytes).ok_or("not an image (or not PNG/JPEG/GIF/WebP/BMP)")?;
        cache
            .store(entry_id, &key, ext, &bytes)
            .map_err(|e| format!("cache: {e:#}"))
    });
    match outcome {
        Ok(p) => FetchItem::fetched(url, p.to_string_lossy()),
        Err(why) => {
            tracing::debug!(why, "remote: fetch refused"); // never the URL: it is clip content
            refused(url.into(), why)
        }
    }
}

/// The formats every front-end can draw. SVG is not one: it can reference further URLs.
fn image_ext(bytes: &[u8]) -> Option<&'static str> {
    use image::ImageFormat as F;
    Some(match image::guess_format(bytes).ok()? {
        F::Png => "png",
        F::Jpeg => "jpg",
        F::Gif => "gif",
        F::WebP => "webp",
        F::Bmp => "bmp",
        _ => return None,
    })
}

// ---- policy (no network) --------------------------------------------------------------

/// A URL that passed the rules: where to connect, and whether its addresses may be private.
#[derive(Debug)]
pub(crate) struct Target {
    pub uri: Uri,
    pub allow_private: bool,
}

/// Every rule that can be checked from the URL alone. The address rule runs again on the
/// resolved addresses ([`GuardedResolver`]).
pub(crate) fn check_url(remote: &Remote, url: &str) -> Result<Target, String> {
    let url = url.trim();
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("only http(s) URLs are fetched".into());
    }
    let uri: Uri = url.parse().map_err(|_| "not a valid URL".to_string())?;
    match uri.scheme_str().map(str::to_ascii_lowercase).as_deref() {
        Some("http") | Some("https") => {}
        _ => return Err("only http(s) URLs are fetched".into()),
    }
    let authority = uri.authority().ok_or("not a valid URL")?;
    if authority.as_str().contains('@') {
        return Err("URL carries credentials (user:pass@)".into());
    }
    let host = normalize_host(authority.host());
    if host.is_empty() {
        return Err("not a valid URL".into());
    }
    if let Some(q) = uri.query()
        && let Some(why) = token_in_query(q)
    {
        return Err(format!("query string carries a token ({why})"));
    }
    if host_listed(&host, &remote.deny_hosts) {
        return Err("host is in deny_hosts".into());
    }
    let allowlisted = host_listed(&host, &remote.allow_hosts);
    if !remote.allow_hosts.is_empty() && !allowlisted {
        return Err("host is not in allow_hosts".into());
    }
    if !allowlisted {
        match host.parse::<IpAddr>() {
            Ok(ip) if !is_public(ip) => return Err("private address".into()),
            Ok(_) => {}
            Err(_) if is_internal_name(&host) => return Err("local host name".into()),
            Err(_) => {}
        }
    }
    Ok(Target {
        uri,
        allow_private: allowlisted,
    })
}

fn normalize_host(h: &str) -> String {
    h.trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// `host` is one of `list`, or a subdomain of one.
fn host_listed(host: &str, list: &[String]) -> bool {
    list.iter().any(|entry| {
        let e = normalize_host(entry);
        host == e
            || host
                .strip_suffix(&e)
                .is_some_and(|rest| rest.ends_with('.'))
    })
}

/// Names that only mean something on this machine or this network. mDNS (`.local`) would
/// also announce the lookup to the whole LAN.
fn is_internal_name(host: &str) -> bool {
    !host.contains('.')
        || [
            "localhost",
            "local",
            "internal",
            "home.arpa",
            "lan",
            "intranet",
        ]
        .iter()
        .any(|tld| host == *tld || host.ends_with(&format!(".{tld}")))
}

/// Query parameters that carry a credential, by name or by value.
fn token_in_query(query: &str) -> Option<&'static str> {
    const NAMES: &[&str] = &[
        "token",
        "accesstoken",
        "authtoken",
        "idtoken",
        "refreshtoken",
        "apikey",
        "secret",
        "clientsecret",
        "password",
        "passwd",
        "pwd",
        "auth",
        "authorization",
        "sig",
        "signature",
        "session",
        "sessionid",
        "jwt",
        "xamzsignature",
        "xamzcredential",
        "xamzsecuritytoken",
        "xgoogsignature",
        "xgoogcredential",
        "googleaccessid",
    ];
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let name: String = k
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if !v.is_empty() && NAMES.contains(&name.as_str()) {
            return Some("a credential parameter");
        }
        if looks_like_jwt(v) {
            return Some("a JWT");
        }
        if let Some(rule) = crate::insert::secret_rule(v) {
            return Some(rule);
        }
    }
    None
}

fn looks_like_jwt(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts[0].starts_with("eyJ")
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
}

/// A globally routable address. Everything else — loopback, RFC 1918, ULA, link-local, CGNAT,
/// multicast, broadcast, documentation, benchmarking and reserved ranges — is local by intent.
pub(crate) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_v4(v4);
            }
            let s = v6.segments();
            // NAT64 (64:ff9b::/96) reaches the IPv4 address it embeds // ip-gate-allow
            if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                let o = v6.octets();
                return is_public_v4(Ipv4Addr::new(o[12], o[13], o[14], o[15]));
            }
            // 6to4 (2002::/16) reaches the IPv4 address in its next 32 bits
            if s[0] == 0x2002 {
                let o = v6.octets();
                return is_public_v4(Ipv4Addr::new(o[2], o[3], o[4], o[5]));
            }
            !(v6.is_loopback()
                || (s[0] == 0x2001 && s[1] == 0) // Teredo: tunnels to an embedded address
                || (s[0] == 0x64 && s[1] == 0xff9b && s[2] == 1) // local-use NAT64
                || s[..4] == [0x100, 0, 0, 0] // discard-only
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00 // unique local
                || (s[0] & 0xffc0) == 0xfe80 // link-local
                || (s[0] & 0xffc0) == 0xfec0 // site-local (deprecated)
                || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
                || s[..6] == [0, 0, 0, 0, 0, 0]) // IPv4-compatible (deprecated)
        }
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // CGNAT 100.64/10
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF 192.0.0/24
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // benchmarking 198.18/15
        || o[0] >= 240) // reserved
}

// ---- download -------------------------------------------------------------------------

/// The resolver ureq connects with: the system's answer minus every non-public address,
/// unless the host is allowlisted. Checking here rather than before the request is what
/// makes it hold for the address actually dialled, redirects included.
#[derive(Debug)]
struct GuardedResolver {
    allow_private: bool,
    blocked: Arc<AtomicBool>,
}

impl Resolver for GuardedResolver {
    fn resolve(
        &self,
        uri: &Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let all = DefaultResolver::default().resolve(uri, config, timeout)?;
        if self.allow_private {
            return Ok(all);
        }
        let mut out = self.empty();
        for a in all.iter().filter(|a| is_public(a.ip())) {
            out.push(*a);
        }
        if out.is_empty() {
            self.blocked.store(true, Ordering::Relaxed);
            return Err(ureq::Error::HostNotFound);
        }
        Ok(out)
    }
}

/// Why a download didn't happen. `policy` = a rule refused it (as opposed to the network or
/// the server failing): a caller about to hand the same URL to a browser must stop there.
#[derive(Debug)]
pub(crate) struct DownloadError {
    pub policy: bool,
    pub why: String,
}

fn policy(why: impl Into<String>) -> DownloadError {
    DownloadError {
        policy: true,
        why: why.into(),
    }
}

fn failed(why: impl Into<String>) -> DownloadError {
    DownloadError {
        policy: false,
        why: why.into(),
    }
}

/// GET `url` under every rule, following redirects by hand so each hop is checked again.
/// Returns the body, or why not.
pub(crate) fn download(remote: &Remote, url: &str, accept: &str) -> Result<Vec<u8>, String> {
    download_from(remote, url, accept, remote.max_bytes)
        .map(|(body, _)| body)
        .map_err(|e| e.why)
}

/// [`download`] with its own body cap (at most `max_bytes`), also returning the URL the
/// redirects ended at.
pub(crate) fn download_from(
    remote: &Remote,
    url: &str,
    accept: &str,
    limit: u64,
) -> Result<(Vec<u8>, String), DownloadError> {
    let limit = limit.min(remote.max_bytes);
    let deadline = Instant::now() + Duration::from_secs(remote.timeout_secs);
    let mut url = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        let target = check_url(remote, &url).map_err(policy)?;
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| failed("timed out"))?;
        let blocked = Arc::new(AtomicBool::new(false));
        let config = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(left))
            .user_agent(USER_AGENT)
            .build();
        let agent = ureq::Agent::with_parts(
            config,
            DefaultConnector::default(),
            GuardedResolver {
                allow_private: target.allow_private,
                blocked: blocked.clone(),
            },
        );
        let mut resp = match agent.get(&target.uri).header("Accept", accept).call() {
            Ok(r) => r,
            Err(_) if blocked.load(Ordering::Relaxed) => return Err(policy("private address")),
            Err(ureq::Error::Timeout(_)) => return Err(failed("timed out")),
            Err(ureq::Error::HostNotFound) => return Err(failed("host not found")),
            Err(e) => return Err(failed(format!("request failed: {e}"))),
        };
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| failed(format!("HTTP {status} without a Location")))?;
            url = join_location(&target.uri, loc).map_err(policy)?;
            continue;
        }
        if status != 200 {
            return Err(failed(format!("HTTP {status}")));
        }
        if let Some(len) = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            && len > limit
        {
            return Err(failed(format!("larger than max_bytes ({len} bytes)")));
        }
        return resp
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map(|body| (body, url))
            .map_err(|e| {
                failed(match e {
                    ureq::Error::BodyExceedsLimit(_) => "larger than max_bytes".to_string(),
                    ureq::Error::Timeout(_) => "timed out".to_string(),
                    e => format!("reading the body failed: {e}"),
                })
            });
    }
    Err(policy(format!("more than {MAX_REDIRECTS} redirects")))
}

/// Resolve a redirect's `Location` against the URL that sent it.
fn join_location(base: &Uri, loc: &str) -> Result<String, String> {
    let loc = loc.trim();
    let lower = loc.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Ok(loc.to_string());
    }
    let scheme = base.scheme_str().unwrap_or("https");
    let authority = base.authority().map_or("", |a| a.as_str());
    if let Some(rest) = loc.strip_prefix("//") {
        return Ok(format!("{scheme}://{rest}"));
    }
    if loc.starts_with('/') {
        return Ok(format!("{scheme}://{authority}{loc}"));
    }
    if loc.contains(':') && !loc.starts_with('.') {
        return Err("redirect to a non-http(s) URL".into());
    }
    let path = base.path();
    let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
    let dir = if dir.is_empty() { "/" } else { dir };
    Ok(format!("{scheme}://{authority}{dir}{loc}"))
}

// ---- cache ----------------------------------------------------------------------------

/// `<image_dir>/remote/<entry id>/<blake3(url)>.<ext>`, private like the rest of the image
/// store. Per entry, so deleting a clip deletes its downloads ([`Cache::remove_entry`], and
/// [`Cache::sweep_orphans`] for clips removed by retention or the CLI); bounded overall by
/// `cache_max_bytes`, least recently used first.
pub struct Cache {
    root: PathBuf,
}

impl Cache {
    pub fn new(image_dir: &Path) -> Self {
        // A test that reaches the cache with `Config::default()` resolves the user's real
        // image dir, and `sweep_orphans` then deletes every download its scratch db doesn't
        // know. Tests must hand the cache a scratch dir.
        #[cfg(test)]
        assert!(
            image_dir.starts_with(std::env::temp_dir()),
            "test reached the remote cache outside the temp dir: {}",
            image_dir.display()
        );
        Self {
            root: image_dir.join("remote"),
        }
    }

    fn key(url: &str) -> String {
        blake3::hash(url.as_bytes()).to_hex()[..32].to_string()
    }

    fn entry_dir(&self, id: i64) -> PathBuf {
        self.root.join(id.to_string())
    }

    /// A cached file for `key`, touched so the size bound evicts it last.
    fn lookup(&self, id: i64, key: &str) -> Option<PathBuf> {
        let hit = self.find(id, key)?;
        if let Ok(f) = std::fs::File::options().append(true).open(&hit) {
            let _ = f.set_modified(std::time::SystemTime::now());
        }
        Some(hit)
    }

    /// Like [`Cache::lookup`], but a file written more than `max_age` ago is a miss. A hit is
    /// not touched: the mtime is the age, and refreshing it would keep a file forever.
    fn lookup_fresh(&self, id: i64, key: &str, max_age: std::time::Duration) -> Option<PathBuf> {
        let hit = self.find(id, key)?;
        let age = std::fs::metadata(&hit)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok());
        age.is_some_and(|a| a <= max_age).then_some(hit)
    }

    fn find(&self, id: i64, key: &str) -> Option<PathBuf> {
        std::fs::read_dir(self.entry_dir(id))
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.file_stem().and_then(|s| s.to_str()) == Some(key))
    }

    /// Written under a temporary name and renamed, so a GUI never reads half a file.
    fn store(&self, id: i64, key: &str, ext: &str, bytes: &[u8]) -> anyhow::Result<PathBuf> {
        crate::secure_fs::create_dir_private(&self.root)?;
        let dir = self.entry_dir(id);
        crate::secure_fs::create_dir_private(&dir)?;
        // Unique per call, and created exclusively: two requests for the same image (both
        // GUIs in `on` mode) must not write into one temp file.
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let tmp = dir.join(format!(
            ".{key}.{}.{}.tmp",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        {
            use std::io::Write;
            let mut f = crate::secure_fs::create_new_private(&tmp)?;
            f.write_all(bytes)?;
        }
        let path = dir.join(format!("{key}.{ext}"));
        std::fs::rename(&tmp, &path)?;
        Ok(path)
    }

    /// A fresh `0700` working directory inside the clip's cache directory, for a tool that
    /// writes its own files (`yt-dlp`): created exclusively, removed by the caller.
    fn scratch_dir(&self, id: i64) -> anyhow::Result<PathBuf> {
        use std::os::unix::fs::DirBuilderExt;
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        crate::secure_fs::create_dir_private(&self.root)?;
        let dir = self.entry_dir(id);
        crate::secure_fs::create_dir_private(&dir)?;
        let work = dir.join(format!(
            ".work-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&work)?;
        Ok(work)
    }

    /// Move a finished file (from [`Cache::scratch_dir`], same filesystem) into the cache.
    fn adopt(&self, id: i64, key: &str, ext: &str, file: &Path) -> anyhow::Result<PathBuf> {
        let path = self.entry_dir(id).join(format!("{key}.{ext}"));
        crate::secure_fs::tighten_file(file)?;
        std::fs::rename(file, &path)?;
        Ok(path)
    }

    /// Remove `.work-*` directories older than an hour (a download is killed long before):
    /// what a crashed or killed daemon left mid-download. `enforce_cap` only counts files, so
    /// these would otherwise never go.
    fn sweep_stale_work(&self) {
        let hour = std::time::SystemTime::now() - Duration::from_secs(3600);
        let Ok(dirs) = std::fs::read_dir(&self.root) else {
            return;
        };
        for entry_dir in dirs.flatten() {
            let Ok(inner) = std::fs::read_dir(entry_dir.path()) else {
                continue;
            };
            for w in inner.flatten() {
                let stale = w
                    .file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with(".work-"))
                    && w.metadata()
                        .is_ok_and(|m| m.is_dir() && m.modified().is_ok_and(|t| t < hour));
                if stale {
                    let _ = std::fs::remove_dir_all(w.path());
                }
            }
        }
    }

    /// Delete one clip's downloads.
    pub fn remove_entry(&self, id: i64) {
        let _ = std::fs::remove_dir_all(self.entry_dir(id));
    }

    /// Delete the downloads of every clip `live` says is gone.
    pub fn sweep_orphans(&self, live: impl Fn(i64) -> bool) {
        let Ok(dirs) = std::fs::read_dir(&self.root) else {
            return;
        };
        for d in dirs.flatten() {
            if let Some(id) = d.file_name().to_str().and_then(|n| n.parse::<i64>().ok())
                && !live(id)
            {
                let _ = std::fs::remove_dir_all(d.path());
            }
        }
    }

    /// Evict the least recently used files until the cache fits in `cap` bytes.
    // used by the metadata fetch, further up the stack
    #[allow(dead_code)]
    pub fn enforce_cap(&self, cap: u64) {
        self.enforce_cap_keeping(cap, &[]);
    }

    /// [`Cache::enforce_cap`], but never evicts `keep`: the files this very request just produced (a fetch must not delete
    /// its own answer). `media_max_bytes` is validated to be at most the cap, so everything
    /// else can always be evicted to make room.
    pub fn enforce_cap_keeping(&self, cap: u64, keep: &[PathBuf]) {
        let Ok(dirs) = std::fs::read_dir(&self.root) else {
            return;
        };
        let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = dirs
            .flatten()
            .filter_map(|d| std::fs::read_dir(d.path()).ok())
            .flat_map(|it| it.flatten())
            .filter_map(|f| {
                let m = f.metadata().ok().filter(|m| m.is_file())?;
                Some((m.modified().ok()?, m.len(), f.path()))
            })
            .collect();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        files.sort_by_key(|f| f.0);
        for (_, len, path) in files {
            if total <= cap {
                break;
            }
            if keep.contains(&path) {
                continue;
            }
            if std::fs::remove_file(&path).is_ok() {
                total -= len;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;

    fn remote() -> Remote {
        Remote {
            preview_images: RemoteMode::Ask,
            ..Default::default()
        }
    }

    fn allowing(hosts: &[&str]) -> Remote {
        Remote {
            allow_hosts: hosts.iter().map(|h| h.to_string()).collect(),
            ..remote()
        }
    }

    fn why(r: &Remote, url: &str) -> String {
        check_url(r, url).unwrap_err()
    }

    // ---- URL rules ----

    #[test]
    fn public_http_urls_pass() {
        let r = remote();
        for u in [
            "https://example.com/a.png",
            "http://example.com:8080/a.png?w=100&v=3",
            "https://93.184.215.14/x.gif", // ip-gate-allow
            "https://[2606:2800:21f:cb07:6820:80da:af6b:8b2c]/x.png", // ip-gate-allow
        ] {
            assert!(check_url(&r, u).is_ok(), "{u}");
        }
    }

    #[test]
    fn schemes_and_credentials_are_refused() {
        let r = remote();
        assert!(why(&r, "ftp://example.com/a.png").contains("http"));
        assert!(why(&r, "file:///etc/passwd").contains("http"));
        assert!(why(&r, "data:image/png;base64,AAAA").contains("http"));
        assert!(why(&r, "https://user:pw@example.com/a.png").contains("credentials"));
        assert!(why(&r, "https://user@example.com/a.png").contains("credentials"));
    }

    #[test]
    fn token_queries_are_refused() {
        let r = remote();
        for u in [
            "https://example.com/a.png?token=abc",
            "https://example.com/a.png?access_token=abc",
            "https://example.com/a.png?X-Amz-Signature=abc&X-Amz-Credential=d",
            "https://example.com/a.png?api-key=abc",
            "https://example.com/a.png?x=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl",
            "https://example.com/a.png?t=ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789",
        ] {
            assert!(why(&r, u).contains("token"), "{u}");
        }
        // a cache-buster or size is not a credential
        assert!(check_url(&r, "https://example.com/a.png?v=1700000000&w=640").is_ok());
        assert!(check_url(&r, "https://example.com/a.png?key").is_ok());
        // ordinary names that only look secret-ish are fine
        for u in [
            "https://example.com/a.png?code=en",
            "https://example.com/a.png?key=logo",
            "https://example.com/a.png?sid=12&pass=2",
        ] {
            assert!(check_url(&r, u).is_ok(), "{u}");
        }
    }

    #[test]
    fn a_cached_file_is_not_served_once_the_host_is_denied() {
        let s = serve(routes);
        let a = format!("http://127.0.0.1:{}/a.png", s.port);
        let (dir, mut config, conn, id) = setup(allowing(&["127.0.0.1"]), &format!("![a]({a})"));
        let first = handle_fetch(&conn, &config, req(id, &[])).unwrap();
        assert!(first.path_for(&a).is_some());
        let before = s.seen.lock().unwrap().len();

        config.remote.deny_hosts = vec!["127.0.0.1".into()];
        let again = handle_fetch(&conn, &config, req(id, &[])).unwrap();
        assert!(again.path_for(&a).is_none());
        assert!(
            again.items[0]
                .refused
                .as_deref()
                .unwrap()
                .contains("deny_hosts")
        );
        assert_eq!(s.seen.lock().unwrap().len(), before);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn private_addresses_and_names_are_refused() {
        let r = remote();
        for u in [
            "http://127.0.0.1/a.png",
            "http://10.1.2.3/a.png",                   // ip-gate-allow
            "http://172.16.0.1/a.png",                 // ip-gate-allow
            "http://192.168.1.1/a.png",                // ip-gate-allow
            "http://169.254.169.254/latest/meta-data", // ip-gate-allow
            "http://100.64.0.1/a.png",                 // ip-gate-allow
            "http://0.0.0.0/a.png",
            "http://[::1]/a.png",
            "http://[fd00::1]/a.png",         // ip-gate-allow
            "http://[fe80::1]/a.png",         // ip-gate-allow
            "http://[::ffff:10.0.0.1]/a.png", // ip-gate-allow
        ] {
            assert_eq!(why(&r, u), "private address", "{u}");
        }
        for u in [
            "http://localhost/a.png",
            "http://LOCALHOST./a.png",
            "http://api.localhost/a.png",
            "http://printer.local/a.png", // gate-allow
            "http://nas/a.png",
            "http://box.home.arpa/a.png", // ip-gate-allow
            "http://svc.internal/a.png",  // ip-gate-allow
        ] {
            assert_eq!(why(&r, u), "local host name", "{u}");
        }
    }

    #[test]
    fn host_lists() {
        let r = Remote {
            deny_hosts: vec!["tracker.example".into()],
            ..remote()
        };
        assert!(why(&r, "https://tracker.example/p.gif").contains("deny_hosts"));
        assert!(why(&r, "https://px.tracker.example/p.gif").contains("deny_hosts"));
        assert!(check_url(&r, "https://nottracker.example/p.gif").is_ok());

        // allow_hosts: exclusive, matches subdomains, and exempts from the private rule
        let r = allowing(&["example.com", "nas.home.arpa", "127.0.0.1"]); // gate-allow
        assert!(check_url(&r, "https://img.example.com/a.png").is_ok());
        assert!(why(&r, "https://other.org/a.png").contains("allow_hosts"));
        assert!(why(&r, "https://badexample.com/a.png").contains("allow_hosts"));
        let t = check_url(&r, "http://nas.home.arpa/a.png").unwrap(); // ip-gate-allow
        assert!(t.allow_private);
        assert!(
            check_url(&r, "http://127.0.0.1:9/a.png")
                .unwrap()
                .allow_private
        );
        assert!(
            !check_url(&remote(), "https://example.com/a.png")
                .unwrap()
                .allow_private
        );

        // deny wins over allow
        let r = Remote {
            allow_hosts: vec!["example.com".into()],
            deny_hosts: vec!["ads.example.com".into()],
            ..remote()
        };
        assert!(why(&r, "https://ads.example.com/a.png").contains("deny_hosts"));
    }

    #[test]
    fn address_classification() {
        let p = |s: &str| is_public(s.parse().unwrap());
        assert!(p("1.1.1.1")); // ip-gate-allow
        assert!(p("2606:4700:4700::1111")); // ip-gate-allow
        assert!(!p("198.18.0.1")); // ip-gate-allow
        assert!(!p("240.0.0.1")); // ip-gate-allow
        assert!(!p("255.255.255.255"));
        assert!(!p("224.0.0.1")); // ip-gate-allow
        assert!(!p("192.0.2.1"));
        assert!(!p("ff02::1")); // ip-gate-allow
        assert!(!p("2001:db8::1"));
        assert!(!p("64:ff9b::a00:1")); // NAT64 of 10.0.0.1 // ip-gate-allow
        assert!(p("64:ff9b::101:101")); // NAT64 of 1.1.1.1 // ip-gate-allow
        assert!(!p("2002:a00:1::1")); // 6to4 of 10.0.0.1 // ip-gate-allow
        assert!(p("2002:101:101::1")); // 6to4 of 1.1.1.1 // ip-gate-allow
        assert!(!p("2001:0:4136:e378::1")); // Teredo // ip-gate-allow
        assert!(!p("64:ff9b:1::1")); // ip-gate-allow
        assert!(!p("100::1")); // ip-gate-allow
        assert!(!p("::"));
    }

    /// The cache keeps a format's own extension: both GUIs pick their animated renderer
    /// (AnimatedImage, GPUI's frame player) from it, so a GIF/WebP must stay `.gif`/`.webp`.
    #[test]
    fn cached_files_keep_their_format() {
        assert_eq!(
            image_ext(b"GIF89a\x01\x00\x01\x00\x00\x00\x00"),
            Some("gif")
        );
        assert_eq!(image_ext(b"RIFF\x1a\x00\x00\x00WEBPVP8X"), Some("webp"));
        assert_eq!(image_ext(PNG), Some("png"));
        assert_eq!(image_ext(b"\xff\xd8\xff\xe0"), Some("jpg"));
        assert_eq!(
            image_ext(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
            None
        );
        assert_eq!(image_ext(b"<html>"), None);
    }

    #[test]
    fn redirect_locations_join() {
        let base: Uri = "https://h.example/a/b.png?x=1".parse().unwrap();
        let j = |l: &str| join_location(&base, l).unwrap();
        assert_eq!(j("https://o.example/c.png"), "https://o.example/c.png");
        assert_eq!(j("//o.example/c.png"), "https://o.example/c.png");
        assert_eq!(j("/c.png"), "https://h.example/c.png");
        assert_eq!(j("c.png"), "https://h.example/a/c.png");
        assert!(join_location(&base, "javascript:alert(1)").is_err());
    }

    // ---- against a local listener (127.0.0.1 only; never a real site) ----

    /// A tiny HTTP server answering every request with `respond(path)`. Records each
    /// request's head so a test can see what was (or wasn't) sent.
    struct Server {
        port: u16,
        seen: Arc<Mutex<Vec<String>>>,
    }

    fn serve(respond: fn(&str, u16) -> Vec<u8>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { break };
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                log.lock().unwrap().push(head);
                let _ = conn.write_all(&respond(&path, port));
            }
        });
        Server { port, seen }
    }

    pub(super) const PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0,
        0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1f, 0x15, 0xc4, 0x89,
    ];

    fn reply(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn routes(path: &str, port: u16) -> Vec<u8> {
        match path {
            "/a.png" => reply(
                "200 OK",
                "Content-Type: image/png\r\nSet-Cookie: s=1\r\n",
                PNG,
            ),
            "/page" => reply(
                "200 OK",
                "Content-Type: image/png\r\n",
                b"<html>not an image",
            ),
            "/big" => reply("200 OK", "", &vec![0u8; 4096]),
            "/hop" => reply("302 Found", "Location: /a.png\r\n", b""),
            "/away" => reply(
                "302 Found",
                &format!("Location: http://localhost:{port}/a.png\r\n"),
                b"",
            ),
            "/slow" => {
                std::thread::sleep(Duration::from_millis(2500));
                reply("200 OK", "", PNG)
            }
            _ => reply("404 Not Found", "", b""),
        }
    }

    #[test]
    fn loopback_is_never_dialled_unless_allowlisted() {
        let s = serve(routes);
        let url = format!("http://127.0.0.1:{}/a.png", s.port);
        assert_eq!(
            download(&remote(), &url, "image/*").unwrap_err(),
            "private address"
        );
        assert!(
            s.seen.lock().unwrap().is_empty(),
            "the listener was contacted"
        );
    }

    #[test]
    fn allowlisted_loopback_downloads() {
        let s = serve(routes);
        let r = allowing(&["127.0.0.1"]);
        let body = download(&r, &format!("http://127.0.0.1:{}/a.png", s.port), "image/*").unwrap();
        assert_eq!(body, PNG);
        let head = s.seen.lock().unwrap()[0].to_ascii_lowercase();
        assert!(head.contains("user-agent: clipborg/"), "{head}");
        assert!(head.contains("accept: image/*"), "{head}");
        assert!(!head.contains("cookie"), "{head}");
    }

    #[test]
    fn redirects_are_rechecked_and_carry_no_cookies() {
        let s = serve(routes);
        let r = allowing(&["127.0.0.1"]);
        // same allowed host: followed
        let body = download(&r, &format!("http://127.0.0.1:{}/hop", s.port), "*/*").unwrap();
        assert_eq!(body, PNG);
        // to a host outside allow_hosts: refused at the hop
        let err = download(&r, &format!("http://127.0.0.1:{}/away", s.port), "*/*").unwrap_err();
        assert!(err.contains("allow_hosts"), "{err}");
        for head in s.seen.lock().unwrap().iter() {
            assert!(!head.to_ascii_lowercase().contains("cookie:"), "{head}");
        }
    }

    #[test]
    fn a_public_name_resolving_to_loopback_is_refused() {
        // `localhost` is allowlisted by name here, so the name rule passes; what must still
        // stop it without the allowlist is the resolved-address check. Exercise that check
        // directly: a resolver that isn't told the host is allowlisted refuses 127.0.0.1.
        let s = serve(routes);
        let blocked = Arc::new(AtomicBool::new(false));
        let res = GuardedResolver {
            allow_private: false,
            blocked: blocked.clone(),
        };
        let uri: Uri = format!("http://localhost:{}/a.png", s.port)
            .parse()
            .unwrap();
        let cfg = ureq::config::Config::default();
        let t = NextTimeout {
            after: ureq::unversioned::transport::time::Duration::NotHappening,
            reason: ureq::Timeout::Global,
        };
        assert!(res.resolve(&uri, &cfg, t).is_err());
        assert!(blocked.load(Ordering::Relaxed));
        // and with the allowlist, the same name resolves and downloads
        let r = allowing(&["localhost"]);
        assert_eq!(
            download(&r, &format!("http://localhost:{}/a.png", s.port), "*/*").unwrap(),
            PNG
        );
    }

    #[test]
    fn limits_status_and_timeouts() {
        let s = serve(routes);
        let r = Remote {
            max_bytes: 1024,
            timeout_secs: 1,
            ..allowing(&["127.0.0.1"])
        };
        let u = |p: &str| format!("http://127.0.0.1:{}{p}", s.port);
        assert!(
            download(&r, &u("/big"), "*/*")
                .unwrap_err()
                .contains("max_bytes")
        );
        assert_eq!(download(&r, &u("/nope"), "*/*").unwrap_err(), "HTTP 404");
        assert_eq!(download(&r, &u("/slow"), "*/*").unwrap_err(), "timed out");
    }

    // ---- the op, end to end ----

    fn scratch() -> PathBuf {
        use std::sync::atomic::AtomicU32;
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!(
            "clipborg-remote-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn setup(remote: Remote, text: &str) -> (PathBuf, Config, Connection, i64) {
        let dir = scratch();
        let mut config = Config::default();
        config.storage.db_path = Some(dir.join("db.sqlite3"));
        config.storage.image_dir = Some(dir.join("images"));
        config.filters.skip_secrets = false; // so a credential-looking clip can be stored
        config.remote = remote;
        let conn = db::open(&config.db_path().unwrap()).unwrap();
        let id = match crate::insert::insert_text(
            &conn,
            &config,
            text.into(),
            crate::insert::Meta::default(),
        )
        .unwrap()
        {
            crate::insert::Inserted::Stored(id) => id,
            other => panic!("{other:?}"),
        };
        (dir, config, conn, id)
    }

    fn req(id: i64, urls: &[&str]) -> FetchReq {
        FetchReq {
            id: Some(id),
            kind: FetchKind::Image,
            urls: urls.iter().map(|u| u.to_string()).collect(),
            viewport: None,
        }
    }

    #[test]
    fn off_mode_refuses_the_request() {
        let (dir, config, conn, id) = setup(Remote::default(), "![x](https://example.com/a.png)");
        let err = handle_fetch(&conn, &config, req(id, &[])).unwrap_err();
        assert!(err.contains("off"), "{err}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_credential_clip_is_never_fetched() {
        let (dir, config, conn, id) = setup(
            remote(),
            "ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789 ![x](https://example.com/a.png)",
        );
        let err = handle_fetch(&conn, &config, req(id, &[])).unwrap_err();
        assert!(err.contains("credential"), "{err}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn fetches_caches_and_clears_with_the_entry() {
        let s = serve(routes);
        let a = format!("http://127.0.0.1:{}/a.png", s.port);
        let page = format!("http://127.0.0.1:{}/page", s.port);
        let text = format!("# t\n\n![a]({a})\n\n<img src=\"{page}\">\n");
        let (dir, config, conn, id) = setup(allowing(&["127.0.0.1"]), &text);

        let resp = handle_fetch(&conn, &config, req(id, &[])).unwrap();
        let path = resp.path_for(&a).expect("png fetched").to_string();
        assert!(
            path.starts_with(&*dir.join("images/remote").to_string_lossy()),
            "{path}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), PNG);
        let page_item = resp.items.iter().find(|i| i.url == page).unwrap();
        assert!(
            page_item
                .refused
                .as_deref()
                .unwrap()
                .contains("not an image")
        );

        // a second fetch is served from the cache
        let before = s.seen.lock().unwrap().len();
        let again = handle_fetch(&conn, &config, req(id, &[&a])).unwrap();
        assert_eq!(again.path_for(&a), Some(path.as_str()));
        assert_eq!(s.seen.lock().unwrap().len(), before);

        // a URL that isn't in the clip is refused without a request
        let other = format!("http://127.0.0.1:{}/hop", s.port);
        let r = handle_fetch(&conn, &config, req(id, &[&other])).unwrap();
        assert!(
            r.items[0]
                .refused
                .as_deref()
                .unwrap()
                .contains("not an image of this clip")
        );
        assert_eq!(s.seen.lock().unwrap().len(), before);

        // deleting the clip (as retention or the CLI does) clears its downloads, and only its
        let live = match crate::insert::insert_text(
            &conn,
            &config,
            "another clip".into(),
            crate::insert::Meta::default(),
        )
        .unwrap()
        {
            crate::insert::Inserted::Stored(live) => live,
            other => panic!("{other:?}"),
        };
        let other = Cache::new(&config.image_dir().unwrap())
            .store(live, "k", "png", PNG)
            .unwrap();
        conn.execute("DELETE FROM entries WHERE id = ?1", [id])
            .unwrap();
        clear_deleted(&conn, &config);
        assert!(other.exists(), "a live clip keeps its downloads");
        assert!(!Path::new(&path).exists());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn cache_is_size_bounded_oldest_first() {
        let dir = scratch();
        let cache = Cache::new(&dir);
        let old = cache.store(1, "aaa", "png", &[0; 600]).unwrap();
        let f = std::fs::File::options().append(true).open(&old).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        let new = cache.store(2, "bbb", "png", &[0; 600]).unwrap();
        cache.enforce_cap_keeping(1000, &[]);
        assert!(!old.exists());
        assert!(new.exists());
        cache.remove_entry(2);
        assert!(!new.exists());
        // the file just produced survives even when it is the least recently used
        let fresh = cache.store(3, "ccc", "png", &[0; 600]).unwrap();
        let f = std::fs::File::options().append(true).open(&fresh).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(600))
            .unwrap();
        let other = cache.store(4, "ddd", "png", &[0; 600]).unwrap();
        cache.enforce_cap_keeping(1000, std::slice::from_ref(&fresh));
        assert!(fresh.exists());
        assert!(!other.exists());
        std::fs::remove_dir_all(dir).ok();
    }

    // ---- [remote] metadata ----

    fn html_routes(path: &str, _port: u16) -> Vec<u8> {
        match path {
            "/article" => reply(
                "200 OK",
                "Content-Type: text/html\r\n",
                b"<html><head><title>Local Lab</title>\
                  <meta property=\"og:site_name\" content=\"Lab Site\">\
                  <meta name=\"description\" content=\"About the lab\"></head></html>",
            ),
            "/changed" => reply(
                "200 OK",
                "Content-Type: text/html\r\n",
                b"<html><head><title>Second Title</title></head></html>",
            ),
            "/untitled" => reply(
                "200 OK",
                "Content-Type: text/html\r\n",
                b"<html><head></head><body>hi</body></html>",
            ),
            _ => reply("404 Not Found", "", b""),
        }
    }

    fn with_metadata(mode: RemoteMode, allow: &[&str]) -> Remote {
        Remote {
            metadata: mode,
            ..allowing(allow)
        }
    }

    #[test]
    fn new_url_clips_are_classified_without_the_network() {
        let (dir, _config, conn, id) = setup(
            Remote::default(),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&si=tracker",
        );
        let e = db::get(&conn, id).unwrap();
        assert_eq!(e.meta("subcategory"), Some("video/youtube"));
        assert_eq!(e.meta("video_id"), Some("dQw4w9WgXcQ"));
        assert_eq!(e.title(), None);
        let only = |sub: &str| {
            let f = db::ListFilter {
                subcategory: Some(sub.into()),
                ..Default::default()
            };
            db::list(&conn, &f).unwrap().len()
        };
        assert_eq!(only("video"), 1);
        assert_eq!(only("video/youtube"), 1);
        assert_eq!(only("video/rumble"), 0);
        assert_eq!(only("vid"), 0, "a prefix of a word is not a parent");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn refetch_saves_the_page_and_keeps_the_users_values() {
        let s = serve(html_routes);
        let url = format!("http://127.0.0.1:{}/article", s.port);
        let (dir, config, conn, id) = setup(with_metadata(RemoteMode::Ask, &["127.0.0.1"]), &url);

        assert!(metadata::refetch(&conn, &config, id, true).unwrap());
        let e = db::get(&conn, id).unwrap();
        assert_eq!(e.title(), Some("Local Lab"));
        assert_eq!(e.meta("site"), Some("Lab Site"));
        assert_eq!(e.meta("description"), Some("About the lab"));
        // searchable by its title
        let f = db::ListFilter {
            query: Some("lab".into()),
            ..Default::default()
        };
        assert_eq!(db::list(&conn, &f).unwrap().len(), 1);
        // the same answer again changes nothing
        assert!(!metadata::refetch(&conn, &config, id, true).unwrap());

        // the user's title survives a refetch
        let edit = clipborg_ipc::MetaEditReq {
            set: [("title".to_string(), "Mine".to_string())].into(),
            ..Default::default()
        };
        db::edit_meta(&conn, id, &edit).unwrap();
        metadata::refetch(&conn, &config, id, true).unwrap();
        assert_eq!(db::get(&conn, id).unwrap().title(), Some("Mine"));
        // no request carried a cookie or anything but the page
        let seen = s.seen.lock().unwrap();
        assert!(
            seen.iter()
                .all(|h| !h.to_ascii_lowercase().contains("cookie"))
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_page_that_says_nothing_keeps_what_was_saved() {
        let s = serve(html_routes);
        let url = format!("http://127.0.0.1:{}/gone", s.port);
        let (dir, config, conn, id) = setup(with_metadata(RemoteMode::Ask, &["127.0.0.1"]), &url);
        db::set_fetched(&conn, id, &[("title", "Earlier".into())]).unwrap();
        assert!(!metadata::refetch(&conn, &config, id, true).unwrap());
        assert_eq!(db::get(&conn, id).unwrap().title(), Some("Earlier"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_page_with_no_metadata_keeps_what_was_saved_and_counts_as_missing() {
        let s = serve(html_routes);
        let url = format!("http://127.0.0.1:{}/untitled", s.port);
        let (dir, config, conn, id) = setup(with_metadata(RemoteMode::Ask, &["127.0.0.1"]), &url);
        // nothing fetched yet: missing, and a page that says nothing leaves it missing
        assert!(!metadata::has_page_metadata(&conn, id));
        assert!(!metadata::refetch(&conn, &config, id, true).unwrap());
        assert!(!metadata::has_page_metadata(&conn, id));
        // a reachable page with no title / site / description wipes nothing
        db::set_fetched(&conn, id, &[("title", "Earlier".into())]).unwrap();
        assert!(metadata::has_page_metadata(&conn, id));
        assert!(!metadata::refetch(&conn, &config, id, true).unwrap());
        assert_eq!(db::get(&conn, id).unwrap().title(), Some("Earlier"));
        // the site classification alone is not page metadata
        let (dir2, _c, conn2, id2) = setup(
            with_metadata(RemoteMode::Ask, &[]),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        );
        assert!(!metadata::has_page_metadata(&conn2, id2));
        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(dir2).ok();
    }

    #[test]
    fn refetch_obeys_the_mode_and_the_rules() {
        let s = serve(html_routes);
        let url = format!("http://127.0.0.1:{}/article", s.port);
        // off: refused, nothing sent
        let (dir, config, conn, id) = setup(with_metadata(RemoteMode::Off, &[]), &url);
        let err = metadata::refetch(&conn, &config, id, true).unwrap_err();
        assert!(err.contains("off"), "{err}");
        std::fs::remove_dir_all(dir).ok();
        // ask, but 127.0.0.1 is not allowlisted: the private-address rule refuses it
        let (dir, config, conn, id) = setup(with_metadata(RemoteMode::Ask, &[]), &url);
        let err = metadata::refetch(&conn, &config, id, true).unwrap_err();
        assert!(!err.is_empty());
        assert!(
            s.seen.lock().unwrap().is_empty(),
            "the listener was contacted"
        );
        // a clip that looks like a credential
        let (dir2, config2, conn2, id2) = setup(
            with_metadata(RemoteMode::Ask, &["127.0.0.1"]),
            &format!("{url}?ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789"),
        );
        assert!(metadata::refetch(&conn2, &config2, id2, true).is_err());
        assert!(s.seen.lock().unwrap().is_empty());
        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(dir2).ok();
    }

    #[test]
    fn the_card_saves_its_metadata_unless_off() {
        let s = serve(html_routes);
        let url = format!("http://127.0.0.1:{}/changed", s.port);
        let resp = FetchResp {
            items: Vec::new(),
            page: Some(clipborg_ipc::PageMeta {
                title: Some("From the card".into()),
                ..Default::default()
            }),
        };
        let (dir, config, conn, id) = setup(with_metadata(RemoteMode::Off, &[]), &url);
        assert!(!metadata::save_card(
            &conn,
            &config,
            id,
            &h(&conn, id),
            &resp
        ));
        assert_eq!(db::get(&conn, id).unwrap().title(), None);
        std::fs::remove_dir_all(dir).ok();

        let (dir, config, conn, id) = setup(with_metadata(RemoteMode::Ask, &[]), &url);
        assert!(metadata::save_card(
            &conn,
            &config,
            id,
            &h(&conn, id),
            &resp
        ));
        assert!(
            !metadata::save_card(&conn, &config, id, &h(&conn, id), &resp),
            "same answer twice"
        );
        assert_eq!(db::get(&conn, id).unwrap().title(), Some("From the card"));
        assert!(
            s.seen.lock().unwrap().is_empty(),
            "saving the card fetched nothing"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    fn h(conn: &Connection, id: i64) -> String {
        db::get(conn, id).unwrap().hash
    }

    #[test]
    fn a_fetch_never_lands_on_changed_content_or_a_reused_id() {
        let url = "https://example.com/page";
        let resp = FetchResp {
            items: Vec::new(),
            page: Some(clipborg_ipc::PageMeta {
                title: Some("Page title".into()),
                ..Default::default()
            }),
        };
        let (dir, config, conn, id) = setup(with_metadata(RemoteMode::Ask, &[]), url);
        let before = h(&conn, id);
        // edited while the fetch ran
        db::edit_content(&conn, id, "https://example.com/other").unwrap();
        assert!(!metadata::save_card(&conn, &config, id, &before, &resp));
        assert_eq!(db::get(&conn, id).unwrap().title(), None);
        // deleted, and the id reused by a plain-text clip
        let gone = db::get(&conn, id).unwrap();
        let old_hash = gone.hash.clone();
        db::delete_ids(&conn, &[gone]).unwrap();
        let again = match crate::insert::insert_text(
            &conn,
            &config,
            "just some words".into(),
            crate::insert::Meta::default(),
        )
        .unwrap()
        {
            crate::insert::Inserted::Stored(id) => id,
            other => panic!("{other:?}"),
        };
        assert_eq!(again, id, "SQLite reuses the id");
        assert!(!metadata::save_card(&conn, &config, id, &old_hash, &resp));
        let e = db::get(&conn, id).unwrap();
        assert_eq!((e.title(), e.meta("subcategory")), (None, None));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_content_edit_reclassifies() {
        let (dir, config, conn, id) = setup(
            Remote::default(),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        );
        db::edit_content(&conn, id, "https://rumble.com/v4abcd-x.html").unwrap();
        metadata::on_inserted(&conn, &config, id);
        let e = db::get(&conn, id).unwrap();
        assert_eq!(e.meta("subcategory"), Some("video/rumble"));
        assert_eq!(e.meta("video_id"), Some("v4abcd"));
        db::edit_content(&conn, id, "no longer a url").unwrap();
        metadata::on_inserted(&conn, &config, id);
        assert!(db::get(&conn, id).unwrap().meta.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn older_url_clips_are_classified_once() {
        let (dir, config, conn, id) = setup(
            Remote::default(),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        );
        // as stored before classification existed
        conn.execute("DELETE FROM entry_meta WHERE entry_id = ?1", [id])
            .unwrap();
        assert_eq!(db::get(&conn, id).unwrap().meta("subcategory"), None);
        assert_eq!(metadata::classify_unclassified(&conn, &config), 1);
        assert_eq!(
            db::get(&conn, id).unwrap().meta("subcategory"),
            Some("video/youtube")
        );
        // classified now: a second start leaves it alone
        assert_eq!(metadata::classify_unclassified(&conn, &config), 0);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn an_invalid_subcategory_filter_matches_nothing() {
        let (dir, _config, conn, _id) = setup(
            Remote::default(),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        );
        for s in ["%", "a/b/c", ",", "vid eo"] {
            let f = db::ListFilter {
                subcategory: Some(s.into()),
                ..Default::default()
            };
            assert!(db::list(&conn, &f).unwrap().is_empty(), "{s:?}");
        }
        std::fs::remove_dir_all(dir).ok();
    }
}
