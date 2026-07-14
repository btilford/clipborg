mod watch;
mod windows;

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use tracing::{debug, info, warn};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    backend::ObjectId,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_seat::WlSeat},
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1;

use crate::categorize;
use crate::config::{CompiledFilters, Config};
use crate::db::{self, InsertOutcome, NewEntry};

pub struct State {
    offers: HashMap<ObjectId, Vec<String>>,
    pending_selection: Option<ZwlrDataControlOfferV1>,
    device_finished: bool,
    toplevels: HashMap<ObjectId, windows::ToplevelInfo>,
    active_app: String,
    active_title: String,
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

const PASSWORD_HINT_MIME: &str = "x-kde-passwordManagerHint";

pub fn run(config: &Config) -> Result<()> {
    let filters = config.compiled_filters()?;
    let db_path = config.db_path()?;
    let image_dir = config.image_dir()?;
    std::fs::create_dir_all(&image_dir)?;
    let conn_db = db::open(&db_path)?;
    // Session-scoped pins protect an entry only until the daemon restarts. This
    // must live here, not in db::open(), which every CLI subcommand also calls —
    // running it there would wipe session pins on e.g. a `clipborg list` invoked
    // between actual daemon restarts.
    conn_db.execute(
        "UPDATE entries SET pin_mode='none', expires_at=NULL WHERE pin_mode='session'",
        [],
    )?;

    let conn = Connection::connect_to_env().context("connecting to Wayland display")?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();

    let seat: WlSeat = globals
        .bind(&qh, 1..=1, ())
        .context("no wl_seat advertised")?;
    let data_manager: ZwlrDataControlManagerV1 = globals
        .bind(&qh, 1..=2, ())
        .context("compositor does not support zwlr_data_control_manager_v1 (wlr-data-control)")?;
    let toplevel_manager: Result<ZwlrForeignToplevelManagerV1, _> = globals.bind(&qh, 1..=3, ());
    if toplevel_manager.is_err() {
        warn!(
            "compositor lacks zwlr_foreign_toplevel_management_v1; entries will have no app/title attribution"
        );
    }
    let _device = data_manager.get_data_device(&seat, &qh, ());

    let mut state = State {
        offers: HashMap::new(),
        pending_selection: None,
        device_finished: false,
        toplevels: HashMap::new(),
        active_app: String::new(),
        active_title: String::new(),
    };

    let subs = crate::ipc::Subscribers::new();
    {
        let db_path = db_path.clone();
        let config = config.clone();
        let subs = subs.clone();
        std::thread::spawn(move || {
            if let Err(e) = crate::ipc::serve(&db_path, &config, subs) {
                warn!("ipc server exited: {e:#}");
            }
        });
    }

    // Fill the model cache for any `discover = true` provider, off the capture
    // loop: a provider that is slow or down must not delay the daemon coming up,
    // and by the time a UI opens a backend picker the answer is usually already
    // there.
    {
        let llm = config.llm.clone();
        std::thread::spawn(move || llm.refresh_discovered());
    }

    info!(db = %db_path.display(), "clipborg daemon started");

    loop {
        queue.blocking_dispatch(&mut state)?;
        if state.device_finished {
            bail!("data control device finished (seat gone?)");
        }
        if let Some(offer) = state.pending_selection.take() {
            let mimes = state.offers.remove(&offer.id()).unwrap_or_default();
            let app = state.active_app.clone();
            let title = state.active_title.clone();
            match handle_selection(
                &conn, &conn_db, config, &filters, &image_dir, &offer, &mimes, &app, &title,
            ) {
                Ok(()) => subs.notify_all(),
                Err(e) => warn!("capture failed: {e:#}"),
            }
            offer.destroy();
        }
    }
}

fn pick_mime(mimes: &[String]) -> Option<&str> {
    if mimes.iter().any(|m| m == "text/uri-list") {
        return Some("text/uri-list");
    }
    if mimes.iter().any(|m| m == "image/png") {
        return Some("image/png");
    }
    if let Some(img) = mimes.iter().find(|m| m.starts_with("image/")) {
        return Some(img);
    }
    if mimes.iter().any(|m| m == "text/plain;charset=utf-8") {
        return Some("text/plain;charset=utf-8");
    }
    if mimes.iter().any(|m| m == "text/plain") {
        return Some("text/plain");
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn handle_selection(
    conn: &Connection,
    conn_db: &rusqlite::Connection,
    config: &Config,
    filters: &CompiledFilters,
    image_dir: &std::path::Path,
    offer: &ZwlrDataControlOfferV1,
    mimes: &[String],
    app: &str,
    title: &str,
) -> Result<()> {
    if mimes.iter().any(|m| m == PASSWORD_HINT_MIME) {
        debug!("skipping: password manager hint");
        return Ok(());
    }
    if filters.blocks_app(app) {
        debug!(app, "skipping: app filter");
        return Ok(());
    }
    if filters.blocks_title(title) {
        debug!(title, "skipping: title filter");
        return Ok(());
    }
    // Drop the kinds we don't capture *before* choosing a mime, so an offer carrying both an
    // image and its text fallback still yields the text when images are off. Doing it after
    // `pick_mime` — which prefers images over text — would discard the whole offer instead.
    let offered: Vec<String> = mimes
        .iter()
        .filter(|m| config.capture.allows_mime(m))
        .cloned()
        .collect();
    let Some(mime) = pick_mime(&offered) else {
        debug!(?mimes, "skipping: no supported mime");
        return Ok(());
    };

    // Nothing of a disabled kind is ever read: the bytes don't enter the process at all.
    let bytes = watch::read_offer(conn, offer, mime)?;
    if bytes.is_empty() {
        return Ok(());
    }
    let hash = blake3::hash(&bytes).to_hex().to_string();

    let entry = if mime.starts_with("image/") {
        let ext = categorize::ext_for_mime(mime);
        let path = image_dir.join(format!("{hash}.{ext}"));
        if !path.exists() {
            std::fs::write(&path, &bytes)?;
        }
        NewEntry {
            hash,
            kind: "image".into(),
            category: "image".into(),
            content: None,
            preview: format!("[{} · {} KB]", mime, bytes.len().div_ceil(1024)),
            image_path: Some(path.to_string_lossy().into_owned()),
            image_mime: Some(mime.to_string()),
            app_class: app.into(),
            window_title: title.into(),
            source: "clipboard".into(),
            ..Default::default()
        }
    } else {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if text.trim().is_empty() {
            return Ok(());
        }
        if text.len() > config.storage.max_text_bytes {
            debug!(len = text.len(), "skipping: exceeds max_text_bytes");
            return Ok(());
        }
        if filters.blocks_content(&text) {
            debug!("skipping: content filter");
            return Ok(());
        }
        if mime == "text/uri-list" {
            let uris: Vec<&str> = text
                .lines()
                .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
                .collect();
            let preview = match uris.as_slice() {
                [] => return Ok(()),
                [one] => (*one).to_string(),
                [first, rest @ ..] => format!("{first} (+{} more)", rest.len()),
            };
            NewEntry {
                hash,
                kind: "files".into(),
                category: "files".into(),
                content: Some(text.clone()),
                preview,
                app_class: app.into(),
                window_title: title.into(),
                source: "clipboard".into(),
                ..Default::default()
            }
        } else {
            NewEntry {
                hash,
                kind: "text".into(),
                category: categorize::categorize_text(&text, None).into(),
                preview: categorize::preview_of(&text, 120),
                content: Some(text),
                app_class: app.into(),
                window_title: title.into(),
                source: "clipboard".into(),
                ..Default::default()
            }
        }
    };

    let outcome = db::insert_or_merge(conn_db, &entry, config.capture.dedup_window_secs)?;
    match outcome {
        InsertOutcome::Inserted(id) => debug!(id, kind = entry.kind, app, "captured"),
        InsertOutcome::Merged(id) => debug!(id, "merged"),
        InsertOutcome::Bumped(id) => debug!(id, "bumped"),
    }

    for img in db::prune(conn_db, &config.retention)? {
        if let Err(e) = std::fs::remove_file(&img)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!(img, "failed to unlink pruned image: {e}");
        }
    }
    Ok(())
}
