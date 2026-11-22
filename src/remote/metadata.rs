//! `[remote] metadata`: a URL clip's page title / site / description, saved on the entry as
//! *fetched* metadata. A value the user set always wins and is never overwritten; a refetch
//! only replaces fetched rows.
//!
//! Three ways in, all under the same address and credential rules as every other fetch:
//!
//! - **the card** (`fetch kind=page_thumb`, Ctrl+I / `:fetch`) saves what it read, unless the
//!   mode is `off`;
//! - **`clipborg meta refetch`** asks the daemon (`meta_refetch`) to read it now (`ask` or
//!   `on`), bypassing the cache;
//! - **capture or a content edit** (`on` only): the entry is queued for the daemon's one
//!   background worker, off the capture path. One page at a time; a full queue drops the
//!   request rather than block capture.
//!
//! Every page read happens in the daemon: the CLI and TUI never touch the network.
//!
//! Separately, and with no network at all, every new URL clip gets its `subcategory`
//! (`video/youtube`, …) from [`crate::sites`], and the daemon classifies older URL clips
//! once at startup.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::mpsc::{SyncSender, sync_channel};

use clipborg_ipc::{FetchResp, MetaSource, PageMeta, RemoteMode};
use rusqlite::Connection;
use tracing::{debug, warn};

use super::Cache;
use crate::config::Config;
use crate::db;

/// Background requests waiting for the worker. A copy burst beyond this is dropped (each one
/// can still be fetched later with `clipborg meta refetch`).
const QUEUE_LEN: usize = 64;

static QUEUE: OnceLock<SyncSender<i64>> = OnceLock::new();

/// The fetched values for `url`: its site classification, plus what the page said.
fn values(config: &Config, url: &str, page: Option<&PageMeta>) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if let Some(site) = crate::sites::classify(url, &config.remote.sites) {
        out.push(("subcategory", site.subcategory));
        if let Some(id) = site.video_id {
            out.push(("video_id", id));
        }
    }
    if let Some(p) = page {
        for (k, v) in [
            ("title", &p.title),
            ("site", &p.site),
            ("description", &p.description),
        ] {
            if let Some(v) = v {
                out.push((k, v.clone()));
            }
        }
    }
    out
}

/// Whether a read page carried anything that is saved (title, site, description). A page that
/// said none of those must not replace what an earlier read saved.
fn says_something(p: &PageMeta) -> bool {
    p.title.is_some() || p.site.is_some() || p.description.is_some()
}

/// Whether the entry has a fetched title, site or description: what `clipborg meta refetch
/// --missing` looks for. The site classification (`subcategory`, `video_id`) does not count,
/// it needs no fetch. A page that said nothing leaves no row, so it counts as missing and is
/// tried again by the next `--missing` run.
pub fn has_page_metadata(conn: &Connection, id: i64) -> bool {
    db::meta_rows(conn, id).is_ok_and(|m| {
        m.rows.iter().any(|r| {
            r.source == MetaSource::Fetched
                && matches!(r.key.as_str(), "title" | "site" | "description")
        })
    })
}

/// Replace the entry's fetched rows with `vals`, unless they already say that, and only while
/// the entry still holds the content (`hash`) they were read for. True when something
/// changed (so the front-ends are told to requery).
fn store(
    conn: &Connection,
    id: i64,
    hash: &str,
    vals: &[(&'static str, String)],
) -> Result<bool, String> {
    let before = db::meta_rows(conn, id).map_err(|e| e.to_string())?;
    let mut old: Vec<(&str, &str)> = before
        .rows
        .iter()
        .filter(|r| r.source == MetaSource::Fetched)
        .map(|r| (r.key.as_str(), r.value.as_str()))
        .collect();
    old.sort();
    if !db::set_fetched_if(conn, id, Some(hash), vals).map_err(|e| e.to_string())? {
        return Ok(false);
    }
    let after = db::meta_rows(conn, id).map_err(|e| e.to_string())?;
    let mut new: Vec<(&str, &str)> = after
        .rows
        .iter()
        .filter(|r| r.source == MetaSource::Fetched)
        .map(|r| (r.key.as_str(), r.value.as_str()))
        .collect();
    new.sort();
    Ok(old != new)
}

/// A clip was just stored, or its content edited: classify it if it is a URL, and with
/// `metadata = "on"` have its page read in the background. Inside the daemon that is its own
/// queue; from the CLI or TUI (another process) the daemon is asked to queue it, since only
/// the daemon touches the network. No daemon running: nothing is fetched (`clipborg meta
/// refetch` does it later).
pub(super) fn on_inserted(conn: &Connection, config: &Config, id: i64) {
    let Ok(entry) = db::get(conn, id) else {
        return;
    };
    let Some(url) = clipborg_ipc::remote::page_url(&entry) else {
        return;
    };
    let vals = values(config, &url, None);
    if !vals.is_empty()
        && let Err(e) = store(conn, id, &entry.hash, &vals)
    {
        warn!(id, "metadata: classifying failed: {e}");
    }
    if config.remote.metadata != RemoteMode::On {
        return;
    }
    if QUEUE.get().is_some() {
        enqueue(config, id);
    } else {
        ask_daemon_to_queue(id);
    }
}

/// Hand `id` to the daemon's background worker (`metadata = "on"` only). A full queue drops
/// it rather than block the caller.
pub fn enqueue(config: &Config, id: i64) {
    if config.remote.metadata == RemoteMode::On
        && let Some(tx) = QUEUE.get()
        && tx.try_send(id).is_err()
    {
        debug!(id, "metadata: queue full, skipped");
    }
}

/// Best effort: a CLI / TUI edit is not held up by, or failed for, a daemon that is down.
fn ask_daemon_to_queue(id: i64) {
    // a test's entry ids belong to its own scratch database, never to a running daemon's
    if cfg!(test) {
        return;
    }
    let req = clipborg_ipc::Request::MetaRefetch(clipborg_ipc::MetaRefetchReq {
        ids: vec![id],
        queue: true,
    });
    let sent = clipborg_ipc::client::Client::connect().and_then(|mut c| {
        c.set_timeout(Some(std::time::Duration::from_secs(2)))?;
        c.call_raw(&req)
    });
    if let Err(e) = sent {
        debug!(id, "metadata: not queued: {e:#}");
    }
}

/// Classify the URL clips stored before classification existed (or before a `[[remote.sites]]`
/// rule was added): every URL entry with no fetched metadata at all, so nothing fetched is
/// replaced. No network. The number of entries that gained a subcategory.
pub fn classify_unclassified(conn: &Connection, config: &Config) -> usize {
    let ids = match db::url_ids_without_fetched(conn) {
        Ok(ids) => ids,
        Err(e) => {
            warn!("metadata: listing unclassified URL clips failed: {e:#}");
            return 0;
        }
    };
    let mut classified = 0;
    for id in ids {
        let Ok(entry) = db::get(conn, id) else {
            continue;
        };
        let Some(url) = clipborg_ipc::remote::page_url(&entry) else {
            continue;
        };
        let vals = values(config, &url, None);
        if !vals.is_empty() && store(conn, id, &entry.hash, &vals).unwrap_or(false) {
            classified += 1;
        }
    }
    classified
}

/// The card was loaded (`fetch kind=page_thumb`): save what the page said, unless the mode is
/// off. `hash` is the entry's content hash from before the fetch: if the entry changed (or its
/// id now belongs to another clip) nothing is saved. True when the entry's metadata changed.
pub fn save_card(
    conn: &Connection,
    config: &Config,
    id: i64,
    hash: &str,
    resp: &FetchResp,
) -> bool {
    if config.remote.metadata == RemoteMode::Off {
        return false;
    }
    let (Some(page), Ok(entry)) = (resp.page.as_ref(), db::get(conn, id)) else {
        return false;
    };
    if !says_something(page) {
        return false;
    }
    let Some(url) = clipborg_ipc::remote::page_url(&entry) else {
        return false;
    };
    store(conn, id, hash, &values(config, &url, Some(page))).unwrap_or_else(|e| {
        warn!(id, "metadata: saving the card's metadata failed: {e}");
        false
    })
}

/// Read entry `id`'s page now and save it. `fresh` skips the per-entry cache (a refetch).
/// Refused with the mode off, for a clip that looks like a credential, and for anything the
/// address rules refuse. True when the entry's metadata changed.
pub fn refetch(conn: &Connection, config: &Config, id: i64, fresh: bool) -> Result<bool, String> {
    if config.remote.metadata == RemoteMode::Off {
        return Err("URL metadata is off ([remote] metadata = \"off\")".into());
    }
    let entry = db::get(conn, id).map_err(|e| e.to_string())?;
    let url = clipborg_ipc::remote::page_url(&entry).ok_or("not a URL clip")?;
    if let Some(rule) = entry
        .content
        .as_deref()
        .and_then(crate::insert::secret_rule)
    {
        return Err(format!(
            "not fetching: the clip looks like a credential ({rule})"
        ));
    }
    let cache = Cache::new(&config.image_dir().map_err(|e| e.to_string())?);
    let page = super::page::page_info(&config.remote, &cache, id, &url, fresh)?;
    let Some(page) = page.filter(says_something) else {
        // reachable, but nothing readable: keep whatever was saved before
        return Ok(false);
    };
    // the entry as it was when the fetch started: an edit or a reused id in between is not
    // written to
    let changed = store(conn, id, &entry.hash, &values(config, &url, Some(&page)))?;
    cache.sweep_orphans(|id| super::entry_exists(conn, id));
    cache.enforce_cap(config.remote.cache_max_bytes);
    Ok(changed)
}

/// Start the daemon's background worker. Called once, by the daemon only.
pub fn start(db_path: PathBuf, config: Config, subs: crate::ipc::Subscribers) {
    let (tx, rx) = sync_channel::<i64>(QUEUE_LEN);
    if QUEUE.set(tx).is_err() {
        return;
    }
    std::thread::spawn(move || {
        let conn = match db::open(&db_path) {
            Ok(c) => c,
            Err(e) => {
                warn!("metadata worker: {e:#}");
                return;
            }
        };
        // off the capture path, before any page is read: pure, so whatever the mode
        if classify_unclassified(&conn, &config) > 0 {
            subs.notify_all();
        }
        for id in rx {
            match refetch(&conn, &config, id, false) {
                Ok(true) => subs.notify_all(),
                Ok(false) => {}
                // a refusal names a rule or a status; it never carries the clip itself
                Err(why) => debug!(id, "metadata: {why}"),
            }
        }
    });
}
