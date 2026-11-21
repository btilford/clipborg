//! `[remote] metadata`: a URL clip's page title / site / description, saved on the entry as
//! *fetched* metadata. A value the user set always wins and is never overwritten; a refetch
//! only replaces fetched rows.
//!
//! Three ways in, all under the same address and credential rules as every other fetch:
//!
//! - **the card** (`fetch kind=page_thumb`, Ctrl+I / `:fetch`) saves what it read, unless the
//!   mode is `off`;
//! - **`clipborg meta refetch`** reads it now (`ask` or `on`), bypassing the cache;
//! - **capture** (`on` only): a new URL clip is queued for the daemon's one background
//!   worker, off the capture path. One page at a time; a full queue drops the request rather
//!   than block capture.
//!
//! Separately, and with no network at all, every new URL clip gets its `subcategory`
//! (`video/youtube`, …) from [`crate::sites`].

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

/// A clip was just stored: classify it if it is a URL, and with `metadata = "on"` queue it for
/// the background worker (a no-op outside the daemon, which owns the worker).
pub fn on_inserted(conn: &Connection, config: &Config, id: i64) {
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
    if config.remote.metadata == RemoteMode::On
        && let Some(tx) = QUEUE.get()
        && tx.try_send(id).is_err()
    {
        debug!(id, "metadata: queue full, skipped");
    }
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
    let Some(page) = page else {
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
