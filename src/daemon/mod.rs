//! The capture loop: platform-neutral.
//!
//! Everything OS-specific — how a clipboard change arrives, how content is read, who was
//! focused — lives behind [`crate::platform`]. What's left here is the part that is the same
//! everywhere: decide whether to keep a clip, and if so, what to make of it.

use anyhow::Result;
use tracing::{debug, info, warn};

use crate::categorize;
use crate::config::{CompiledFilters, Config};
use crate::db::{self, InsertOutcome, NewEntry};
use crate::platform::{self, ClipboardWatcher, Selection};

pub fn run(config: &Config) -> Result<()> {
    let filters = config.compiled_filters()?;
    let db_path = config.db_path()?;
    let image_dir = config.image_dir()?;
    let data_root = crate::config::data_dir().ok();
    // Upgrade path: images written before clipborg set its own modes are still 0644. Only in
    // a directory that is clipborg's — `image_dir = "~/Pictures"` is a photo library.
    if crate::secure_fs::ensure_data_dir(&image_dir, data_root.as_deref())? {
        crate::secure_fs::tighten_files_in(&image_dir)?;
    }
    // Claim the socket before anything that assumes this is the only daemon: a second one
    // would wipe the first one's session pins below, then capture alongside it. A socket
    // (or fallback directory) another user holds stops us too. Any other bind failure only
    // costs the ipc front-ends — capture works without it.
    let listener = match crate::ipc::bind() {
        Ok(l) => Some(l),
        Err(e) if crate::ipc::refuses_start(&e) => return Err(e),
        Err(e) => {
            warn!("ipc server not started: {e:#}");
            None
        }
    };
    let conn_db = db::open(&db_path)?;
    // Session-scoped pins protect an entry only until the daemon restarts. This
    // must live here, not in db::open(), which every CLI subcommand also calls —
    // running it there would wipe session pins on e.g. a `clipborg list` invoked
    // between actual daemon restarts.
    conn_db.execute(
        "UPDATE entries SET pin_mode='none', expires_at=NULL WHERE pin_mode='session'",
        [],
    )?;

    let mut watcher = platform::watcher(config)?;

    let subs = crate::ipc::Subscribers::new();
    crate::remote::metadata::start(db_path.clone(), config.clone(), subs.clone());
    if let Some(listener) = listener {
        let db_path = db_path.clone();
        let config = config.clone();
        let subs = subs.clone();
        std::thread::spawn(move || crate::ipc::serve(listener, &db_path, &config, subs));
    }

    // Fill the model cache for any `discover = true` provider, off the capture
    // loop: a provider that is slow or down must not delay the daemon coming up,
    // and by the time a UI opens a backend picker the answer is usually already
    // there.
    {
        let llm = config.llm.clone();
        std::thread::spawn(move || llm.refresh_discovered());
    }

    // The config path too: which file was read depends on the environment (`CLIPBORG_CONFIG`,
    // `XDG_CONFIG_HOME`, and on macOS the `~/.config` fallback), and defaults are silent.
    let config_path = match crate::config::base_path() {
        Ok(p) if p.exists() => p.display().to_string(),
        Ok(p) => format!("{} (not found: defaults)", p.display()),
        Err(e) => format!("({e})"),
    };
    info!(db = %db_path.display(), config = %config_path, "clipborg daemon started");

    loop {
        let selection = watcher.next_selection()?;
        match capture(&selection, &conn_db, config, &filters, &image_dir) {
            Ok(()) => subs.notify_all(),
            Err(e) => warn!("capture failed: {e:#}"),
        }
    }
}

fn pick_mime<'m>(mimes: &[&'m str]) -> Option<&'m str> {
    if let Some(m) = mimes.iter().find(|m| **m == "text/uri-list") {
        return Some(m);
    }
    if let Some(m) = mimes.iter().find(|m| **m == "image/png") {
        return Some(m);
    }
    if let Some(img) = mimes.iter().find(|m| m.starts_with("image/")) {
        return Some(img);
    }
    if let Some(m) = mimes.iter().find(|m| **m == "text/plain;charset=utf-8") {
        return Some(m);
    }
    if let Some(m) = mimes.iter().find(|m| **m == "text/plain") {
        return Some(m);
    }
    None
}

/// Everything that can be decided about a clip *before* reading it.
///
/// Which is: the platform's own don't-keep-this hints, the app and title filters, and whether
/// any mime on offer is one we capture at all. Ordered so that the cheapest and most
/// consequential check — a password manager saying "not this one" — happens first.
///
/// `Ok(None)` means "don't capture this", which is a normal outcome, not a failure.
fn choose_mime<'m>(
    selection: &'m impl Selection,
    config: &Config,
    filters: &CompiledFilters,
) -> Option<&'m str> {
    if let Some(reason) = selection.hints().skip_reason() {
        debug!(reason, "skipping: platform hint");
        return None;
    }
    if filters.blocks_app(selection.app()) {
        debug!(app = selection.app(), "skipping: app filter");
        return None;
    }
    if filters.blocks_title(selection.title()) {
        debug!(title = selection.title(), "skipping: title filter");
        return None;
    }
    // Drop the kinds we don't capture *before* choosing a mime, so an offer carrying both an
    // image and its text fallback still yields the text when images are off. Doing it after
    // `pick_mime` — which prefers images over text — would discard the whole offer instead.
    let offered: Vec<&str> = selection
        .mimes()
        .iter()
        .map(String::as_str)
        .filter(|m| config.capture.allows_mime(m))
        .collect();
    let picked = pick_mime(&offered);
    if picked.is_none() {
        debug!(mimes = ?selection.mimes(), "skipping: no supported mime");
    }
    picked
}

fn capture(
    selection: &impl Selection,
    conn_db: &rusqlite::Connection,
    config: &Config,
    filters: &CompiledFilters,
    image_dir: &std::path::Path,
) -> Result<()> {
    let Some(mime) = choose_mime(selection, config, filters) else {
        return Ok(());
    };

    // The first and only point at which the content exists. Nothing skipped above — a password,
    // a blocked app, a disabled kind — was ever read: the bytes don't enter the process at all.
    let bytes = selection.read(mime)?;
    if bytes.is_empty() {
        return Ok(());
    }
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let app = selection.app();
    let title = selection.title();

    let entry = if mime.starts_with("image/") {
        // The Wayland reader already stops at this limit; this is the same rule for a backend
        // whose read is not a stream (macOS hands back the whole `NSData`).
        if bytes.len() > config.storage.max_image_bytes {
            warn!(
                len = bytes.len(),
                limit = config.storage.max_image_bytes,
                "skipping: image exceeds max_image_bytes"
            );
            return Ok(());
        }
        let ext = categorize::ext_for_mime(mime);
        let path = image_dir.join(format!("{hash}.{ext}"));
        if !path.exists() {
            crate::secure_fs::write_private(&path, &bytes)?;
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
            warn!(
                len = text.len(),
                limit = config.storage.max_text_bytes,
                "skipping: text exceeds max_text_bytes"
            );
            return Ok(());
        }
        // Before the user's own list, not after: someone whose `content_regex` already
        // covers forge tokens would otherwise get the silent generic message for the case
        // most worth naming. Deliberately `info!` too — a clip vanishing without
        // explanation is the one way this feature becomes a bug report. Only the rule id
        // is logged; logging the content would rebuild the leak inside the journal.
        if let Some(rule) = filters.secret_shape(&text) {
            info!(rule, "skipping: content is a credential");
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

    let outcome = crate::remote::insert_or_merge(conn_db, config, &entry)?;
    match outcome {
        InsertOutcome::Inserted(id) => debug!(id, kind = entry.kind, app, "captured"),
        InsertOutcome::Merged(id) => debug!(id, "merged"),
        InsertOutcome::Bumped(id) => debug!(id, "bumped"),
    }

    // (which also drops the downloads of whatever retention just removed)
    for img in crate::remote::prune(conn_db, config)? {
        if let Err(e) = std::fs::remove_file(&img)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!(img, "failed to unlink pruned image: {e}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Hints;
    use crate::platform::fake::FakeSelection;

    fn cfg() -> Config {
        Config::default()
    }

    fn chosen(selection: &impl Selection, config: &Config) -> Option<String> {
        let filters = config.compiled_filters().unwrap();
        choose_mime(selection, config, &filters).map(str::to_string)
    }

    #[test]
    fn a_sensitive_clip_is_never_read() {
        let sel = FakeSelection::text("hunter2").with_hints(Hints {
            sensitive: true,
            ..Default::default()
        });
        assert_eq!(chosen(&sel, &cfg()), None);
        // The property. Not "no db row" — no *read*. A clipboard manager that reads a password
        // and then discards it has still read the password.
        assert_eq!(sel.reads(), 0);
    }

    #[test]
    fn transient_and_auto_generated_are_skipped_too() {
        for hints in [
            Hints {
                transient: true,
                ..Default::default()
            },
            Hints {
                auto_generated: true,
                ..Default::default()
            },
        ] {
            let sel = FakeSelection::text("whatever").with_hints(hints);
            assert_eq!(chosen(&sel, &cfg()), None);
            assert_eq!(sel.reads(), 0);
        }
    }

    #[test]
    fn an_ordinary_clip_picks_its_mime() {
        let sel = FakeSelection::text("hello");
        assert_eq!(
            chosen(&sel, &cfg()).as_deref(),
            Some("text/plain;charset=utf-8")
        );
    }

    #[test]
    fn a_blocked_app_is_never_read() {
        let mut config = cfg();
        config.filters.apps = vec!["secretapp".into()];
        let sel = FakeSelection::text("hello").with_app("secretapp");
        assert_eq!(chosen(&sel, &config), None);
        assert_eq!(sel.reads(), 0);
    }

    #[test]
    fn a_disabled_kind_falls_back_to_the_text_the_offer_also_carried() {
        let mut config = cfg();
        config.capture.images = false;
        let sel =
            FakeSelection::text("a caption").with_mimes(&["image/png", "text/plain;charset=utf-8"]);
        // Not None: the image is dropped, but the offer's text fallback still captures.
        assert_eq!(
            chosen(&sel, &config).as_deref(),
            Some("text/plain;charset=utf-8")
        );
    }

    #[test]
    fn an_image_only_offer_is_skipped_when_images_are_off() {
        let mut config = cfg();
        config.capture.images = false;
        let sel = FakeSelection::text("").with_mimes(&["image/png"]);
        assert_eq!(chosen(&sel, &config), None);
        assert_eq!(sel.reads(), 0);
    }

    #[test]
    fn an_image_over_max_image_bytes_is_not_stored() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::create_all(&conn);
        let image_dir = std::env::temp_dir().join(format!(
            "clipborg-daemon-img-{}-{}",
            std::process::id(),
            line!()
        ));
        let mut config = cfg();
        config.storage.max_image_bytes = 10;
        let filters = config.compiled_filters().unwrap();
        let mut sel = FakeSelection::text("").with_mimes(&["image/png"]);
        sel.content = vec![0u8; 11];

        capture(&sel, &conn, &config, &filters, &image_dir).unwrap();

        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
        assert!(!image_dir.exists(), "no image file may be written");
    }

    #[test]
    fn hints_report_why_they_skip() {
        assert_eq!(Hints::default().skip_reason(), None);
        assert!(
            Hints {
                sensitive: true,
                ..Default::default()
            }
            .skip_reason()
            .is_some()
        );
    }
}
