use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};
use std::path::Path;

pub(crate) const SCHEMA: &str = include_str!("schema.sql");
/// Version 3: entry metadata and tags. Applied to new and old databases alike.
const META_SCHEMA: &str = include_str!("schema_meta.sql");
const SCHEMA_VERSION: i64 = 3;

/// The whole current schema on an empty database, for tests that skip `open`.
#[cfg(test)]
pub(crate) fn create_all(conn: &Connection) {
    conn.execute_batch(SCHEMA).unwrap();
    conn.execute_batch(META_SCHEMA).unwrap();
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// Open (creating if needed) the clipboard database, private to the user.
///
/// Ordering here is load-bearing. The database file is tightened to `0600` *before* WAL is
/// enabled, because SQLite derives the `-wal` and `-shm` permissions from the database
/// file's own mode at the moment it creates them. Set the pragma first and the sidecars —
/// which hold committed clipboard rows just like the main file — are born world-readable.
/// They are re-checked afterwards anyway; it costs a stat and does not depend on that
/// SQLite behaviour staying true.
///
/// Every CLI subcommand calls this, so an existing 0644 database is tightened by the next
/// `clipborg list`, not only by a fresh install.
pub fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        // The directory is tightened only if it is clipborg's; the database file always is.
        let root = crate::config::data_dir().ok();
        crate::secure_fs::ensure_data_dir(parent, root.as_deref())?;
    }
    let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    crate::secure_fs::tighten_file(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    for sidecar in wal_sidecars(path) {
        crate::secure_fs::tighten_file(&sidecar)?;
    }
    conn.busy_timeout(std::time::Duration::from_millis(5000))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    migrate(&conn)?;
    Ok(conn)
}

/// The two files SQLite puts beside the database in WAL mode. Named by appending to the
/// full filename, not by replacing an extension: `db.sqlite3` becomes `db.sqlite3-wal`.
fn wal_sidecars(path: &Path) -> [std::path::PathBuf; 2] {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let mut shm = path.as_os_str().to_owned();
    shm.push("-shm");
    [wal.into(), shm.into()]
}

/// One write transaction, with the version read inside it: the daemon and a CLI started at
/// the same moment can both open an old database, and the second must see the first's
/// finished migration rather than run it again. A crash part-way rolls the whole step back.
fn migrate(conn: &Connection) -> Result<()> {
    let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    refuse_newer(current)?;
    if current == SCHEMA_VERSION {
        return Ok(());
    }
    immediate(conn, "the schema migration", migrate_locked)
}

/// A database a newer clipborg migrated has a schema this one doesn't know; reading or
/// writing it could lose data, so don't open it at all.
fn refuse_newer(version: i64) -> Result<()> {
    if version > SCHEMA_VERSION {
        bail!(
            "the clipboard database is schema version {version}, newer than this clipborg \
             understands ({SCHEMA_VERSION}); upgrade clipborg"
        );
    }
    Ok(())
}

/// Run `f` inside `BEGIN IMMEDIATE` … `COMMIT`, rolling back if `f` fails.
///
/// A failed `COMMIT` is rolled back too. SQLite can leave the transaction open when the
/// commit itself fails (`SQLITE_BUSY`, a deferred constraint, `SQLITE_FULL`); on the daemon's
/// long-lived connection that would make every later `BEGIN` fail and capture stop silently.
fn immediate<T>(
    conn: &Connection,
    what: &str,
    f: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .with_context(|| format!("starting {what}"))?;
    let result = f(conn);
    let finish = conn.execute_batch(if result.is_ok() { "COMMIT" } else { "ROLLBACK" });
    if finish.is_err() && !conn.is_autocommit() {
        // Best effort: the error worth reporting is the one that got us here.
        let _ = conn.execute_batch("ROLLBACK");
    }
    finish.with_context(|| format!("finishing {what}"))?;
    result
}

fn migrate_locked(conn: &Connection) -> Result<()> {
    // Re-read under the write lock: another process may have migrated meanwhile.
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    refuse_newer(version)?;
    if version < 1 {
        conn.execute_batch(SCHEMA)?;
    }
    if version < 2 && version >= 1 {
        conn.execute_batch(
            "ALTER TABLE entries ADD COLUMN pin_mode TEXT NOT NULL DEFAULT 'none';
             ALTER TABLE entries ADD COLUMN expires_at INTEGER;
             UPDATE entries SET pin_mode = 'forever' WHERE pinned = 1;
             DROP INDEX IF EXISTS idx_entries_pinned;
             ALTER TABLE entries DROP COLUMN pinned;
             CREATE INDEX idx_entries_pin_mode ON entries(pin_mode);",
        )?;
    }
    if version < 3 {
        conn.execute_batch(META_SCHEMA)?;
    }
    if version < SCHEMA_VERSION {
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    Ok(())
}

/// Pin protection level. `Until` expires at a specific timestamp and rejoins
/// normal prune/delete eligibility once passed (swept in `prune`); `Session`
/// is reset to `None` once at daemon startup (see `daemon::run`); `Forever`
/// is a true favorite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinMode {
    None,
    Session,
    Until,
    Forever,
}

impl PinMode {
    pub fn as_str(self) -> &'static str {
        match self {
            PinMode::None => "none",
            PinMode::Session => "session",
            PinMode::Until => "until",
            PinMode::Forever => "forever",
        }
    }
}

impl std::str::FromStr for PinMode {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "none" => Ok(PinMode::None),
            "session" => Ok(PinMode::Session),
            "until" => Ok(PinMode::Until),
            "forever" => Ok(PinMode::Forever),
            other => bail!("invalid pin mode: {other} (expected none|session|until|forever)"),
        }
    }
}

/// SQL predicate (bind `:now` as the last positional arg after it) selecting
/// rows that are currently protected from prune/bulk-delete: favorites,
/// session-pins, and not-yet-expired `until`-pins.
const PROTECTED_SQL: &str = "(pin_mode = 'forever' OR pin_mode = 'session' OR (pin_mode = 'until' AND (expires_at IS NULL OR expires_at > ?)))";

/// The row type is the wire type: defined in `clipborg-ipc` so the daemon's storage shape and
/// what a front-end decodes off the socket cannot drift apart.
pub use clipborg_ipc::Entry;

/// The entry's category with a user override applied (`meta_edit` `category`). Used both as
/// the selected column and in the `category IN (…)` filter, so a filter matches what is shown.
macro_rules! category_sql {
    () => {
        "COALESCE((SELECT m.value FROM entry_meta m WHERE m.entry_id = entries.id \
         AND m.key = 'category' AND m.source = 'user' AND m.value != ''), entries.category)"
    };
}

const COLS: &str = concat!(
    "id, hash, kind, ",
    category_sql!(),
    ", content, preview, image_path, image_mime, \
     app_class, window_title, source, file_path, filetype, line_range, register, \
     pin_mode, expires_at, created_at, modified_at, last_used_at, use_count"
);

fn row_to_entry(row: &rusqlite::Row) -> rusqlite::Result<Entry> {
    Ok(Entry {
        id: row.get(0)?,
        hash: row.get(1)?,
        kind: row.get(2)?,
        category: row.get(3)?,
        content: row.get(4)?,
        preview: row.get(5)?,
        image_path: row.get(6)?,
        image_mime: row.get(7)?,
        app_class: row.get(8)?,
        window_title: row.get(9)?,
        source: row.get(10)?,
        file_path: row.get(11)?,
        filetype: row.get(12)?,
        line_range: row.get(13)?,
        register: row.get(14)?,
        pin_mode: row.get(15)?,
        expires_at: row.get(16)?,
        created_at: row.get(17)?,
        modified_at: row.get(18)?,
        last_used_at: row.get(19)?,
        use_count: row.get(20)?,
        meta: Default::default(),
        tags: Vec::new(),
    })
}

#[derive(Debug, Default)]
pub struct NewEntry {
    pub hash: String,
    pub kind: String,
    pub category: String,
    pub content: Option<String>,
    pub preview: String,
    pub image_path: Option<String>,
    pub image_mime: Option<String>,
    pub app_class: String,
    pub window_title: String,
    pub source: String,
    pub file_path: Option<String>,
    pub filetype: Option<String>,
    pub line_range: Option<String>,
    pub register: Option<String>,
}

pub enum InsertOutcome {
    Inserted(i64),
    Merged(i64),
    Bumped(i64),
}

/// Insert, or merge/bump an existing row with the same content hash.
/// Within `dedup_window_secs` of the last use, the two captures are the same
/// copy event seen twice (e.g. nvim hook + clipboard watcher): merge metadata —
/// nvim fields always win, app/title fill in when the existing ones are empty.
/// Outside the window it's a re-copy of known content: bump recency only.
pub fn insert_or_merge(
    conn: &Connection,
    e: &NewEntry,
    dedup_window_secs: i64,
) -> Result<InsertOutcome> {
    // The nvim hook (one-shot `clipborg insert` process) and the daemon's clipboard
    // watcher can both fire for the same yank at nearly the same instant, each on its own
    // connection. Without a transaction here, both see "no existing row" in the SELECT
    // below and both INSERT, producing duplicate rows with the same hash — the nvim-sourced
    // row (with file/register/line-range metadata) then loses out to whichever generic
    // clipboard row happens to sort first. BEGIN IMMEDIATE takes the write lock up front so
    // the second caller blocks until the first commits, then sees the just-inserted row.
    immediate(conn, "insert_or_merge transaction", |conn| {
        insert_or_merge_locked(conn, e, dedup_window_secs)
    })
}

fn insert_or_merge_locked(
    conn: &Connection,
    e: &NewEntry,
    dedup_window_secs: i64,
) -> Result<InsertOutcome> {
    let ts = now();
    let existing: Option<(i64, i64, String, String, String)> = conn
        .query_row(
            "SELECT id, last_used_at, app_class, window_title, source
             FROM entries WHERE hash = ?1 ORDER BY last_used_at DESC LIMIT 1",
            params![e.hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .map(Some)
        .or_else(|err| match err {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;

    match existing {
        None => {
            conn.execute(
                "INSERT INTO entries (hash, kind, category, content, preview, image_path,
                    image_mime, app_class, window_title, source, file_path, filetype,
                    line_range, register, created_at, modified_at, last_used_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?15,?15)",
                params![
                    e.hash,
                    e.kind,
                    e.category,
                    e.content,
                    e.preview,
                    e.image_path,
                    e.image_mime,
                    e.app_class,
                    e.window_title,
                    e.source,
                    e.file_path,
                    e.filetype,
                    e.line_range,
                    e.register,
                    ts
                ],
            )?;
            Ok(InsertOutcome::Inserted(conn.last_insert_rowid()))
        }
        Some((id, last_used, app, title, source)) if ts - last_used <= dedup_window_secs => {
            let nvim = e.source == "nvim";
            let new_app = if !e.app_class.is_empty() && app.is_empty() {
                &e.app_class
            } else {
                &app
            };
            let new_title = if !e.window_title.is_empty() && title.is_empty() {
                &e.window_title
            } else {
                &title
            };
            let new_source = if nvim || source == "nvim" {
                "nvim"
            } else {
                source.as_str()
            };
            if nvim {
                conn.execute(
                    "UPDATE entries SET app_class=?2, window_title=?3, source=?4,
                        file_path=?5, filetype=?6, line_range=?7, register=?8,
                        category=?9, last_used_at=?10, use_count=use_count+1
                     WHERE id=?1",
                    params![
                        id,
                        new_app,
                        new_title,
                        new_source,
                        e.file_path,
                        e.filetype,
                        e.line_range,
                        e.register,
                        e.category,
                        ts
                    ],
                )?;
            } else {
                conn.execute(
                    "UPDATE entries SET app_class=?2, window_title=?3, source=?4,
                        last_used_at=?5, use_count=use_count+1
                     WHERE id=?1",
                    params![id, new_app, new_title, new_source, ts],
                )?;
            }
            Ok(InsertOutcome::Merged(id))
        }
        Some((id, ..)) => {
            conn.execute(
                "UPDATE entries SET last_used_at=?2, use_count=use_count+1 WHERE id=?1",
                params![id, ts],
            )?;
            Ok(InsertOutcome::Bumped(id))
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct ListFilter {
    pub query: Option<String>,
    pub app: Option<String>,
    pub category: Option<String>,
    pub kind: Option<String>,
    pub pin_mode: Option<String>,
    /// Absolute epoch cutoff; matches `until`-pins expiring at or before it.
    pub expiring_before: Option<i64>,
    pub older_than_secs: Option<i64>,
    pub limit: Option<u64>,
    /// "app" | "title" | "host". `app`/`title` are SQL ORDER BY clauses; `host` has no
    /// column to sort on and is applied to the fetched rows instead (see `list`).
    pub group_by: Option<String>,
    /// "recent" (default, last_used_at) | "created" | "modified" | "use_count"
    pub sort: Option<String>,
    /// Comma-list of tags; matches entries carrying any of them.
    pub tag: Option<String>,
    /// Comma-list of subcategories (`video`, `video/youtube`); `video` also matches every
    /// `video/…`.
    pub subcategory: Option<String>,
}

fn build_where(
    f: &ListFilter,
    clauses: &mut Vec<String>,
    args: &mut Vec<Box<dyn rusqlite::ToSql>>,
) {
    if let Some(q) = &f.query {
        // Content and metadata (title, note, description, tags) are separate indexes, so each
        // word is matched against both: `brave tonight` finds a clip copied from brave whose
        // note says tonight.
        for word in q.split_whitespace() {
            clauses.push(
                "(id IN (SELECT rowid FROM entries_fts WHERE entries_fts MATCH ?) \
                 OR id IN (SELECT rowid FROM meta_fts WHERE meta_fts MATCH ?))"
                    .into(),
            );
            args.push(Box::new(fts_query(word)));
            args.push(Box::new(fts_query(word)));
        }
    }
    if let Some(subs) = &f.subcategory {
        let subs: Vec<String> = subs
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| crate::sites::valid_subcategory(s))
            .collect();
        if !subs.is_empty() {
            // the effective value: the user's override, else the classified one
            let value = "COALESCE((SELECT m.value FROM entry_meta m WHERE m.entry_id = entries.id \
                 AND m.key = 'subcategory' AND m.source = 'user'), (SELECT m.value FROM entry_meta m \
                 WHERE m.entry_id = entries.id AND m.key = 'subcategory' AND m.source = 'fetched'))";
            let any: Vec<String> = subs
                .iter()
                .map(|_| format!("({value} = ? OR {value} LIKE ?)"))
                .collect();
            clauses.push(format!("({})", any.join(" OR ")));
            for s in subs {
                // valid_subcategory admits no `%` or `_`, so the pattern needs no escaping
                args.push(Box::new(s.clone()));
                args.push(Box::new(format!("{s}/%")));
            }
        } else {
            clauses.push("0".into()); // like an invalid tag filter: nothing, not everything
        }
    }
    if let Some(tags) = &f.tag {
        let tags: Vec<String> = tags
            .split(',')
            .filter_map(clipborg_ipc::meta::normalize_tag)
            .collect();
        if !tags.is_empty() {
            let placeholders = vec!["?"; tags.len()].join(", ");
            clauses.push(format!(
                "id IN (SELECT entry_id FROM entry_tags WHERE tag IN ({placeholders}))"
            ));
            for t in tags {
                args.push(Box::new(t));
            }
        } else {
            // a tag filter with no valid tag in it matches nothing, never everything (bulk
            // delete runs on what this selects)
            clauses.push("0".into());
        }
    }
    if let Some(app) = &f.app {
        clauses.push("app_class = ? COLLATE NOCASE".into());
        args.push(Box::new(app.clone()));
    }
    // A comma-list matches any of the named categories. One category is the degenerate
    // case, so the single-value spelling (`cat:url`) is unaffected. This exists because
    // the natural content-type groupings don't map one-to-one onto categories: "images"
    // means a pasted bitmap *and* a path to an image file.
    if let Some(cat) = &f.category {
        let cats: Vec<String> = cat
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if !cats.is_empty() {
            let placeholders = vec!["?"; cats.len()].join(", ");
            clauses.push(format!("{} IN ({placeholders})", category_sql!()));
            for c in cats {
                args.push(Box::new(c));
            }
        }
    }
    if let Some(kind) = &f.kind {
        clauses.push("kind = ?".into());
        args.push(Box::new(kind.clone()));
    }
    if let Some(mode) = &f.pin_mode {
        clauses.push("pin_mode = ?".into());
        args.push(Box::new(mode.clone()));
    }
    if let Some(before) = f.expiring_before {
        clauses.push("pin_mode = 'until' AND expires_at IS NOT NULL AND expires_at <= ?".into());
        args.push(Box::new(before));
    }
    if let Some(secs) = f.older_than_secs {
        clauses.push("created_at < ?".into());
        args.push(Box::new(now() - secs));
    }
}

fn sort_key(sort: Option<&str>) -> &'static str {
    match sort {
        Some("created") => "created_at DESC",
        Some("modified") => "modified_at DESC",
        Some("use_count") => "use_count DESC",
        _ => "last_used_at DESC",
    }
}

/// Turn free text into a safe FTS5 prefix query: each whitespace token is
/// quoted (killing FTS syntax injection) and given a trailing * for
/// search-as-you-type.
fn fts_query(q: &str) -> String {
    q.split_whitespace()
        .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn list(conn: &Connection, f: &ListFilter) -> Result<Vec<Entry>> {
    let mut clauses = Vec::new();
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    build_where(f, &mut clauses, &mut args);
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let tie = sort_key(f.sort.as_deref());
    let order = match f.group_by.as_deref() {
        Some("app") => {
            format!("ORDER BY app_class COLLATE NOCASE, window_title COLLATE NOCASE, {tie}")
        }
        Some("title") => {
            format!("ORDER BY window_title COLLATE NOCASE, app_class COLLATE NOCASE, {tie}")
        }
        _ => format!("ORDER BY {tie}"),
    };
    let limit_sql = f.limit.map(|n| format!("LIMIT {n}")).unwrap_or_default();
    let sql = format!("SELECT {COLS} FROM entries {where_sql} {order} {limit_sql}");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(
        rusqlite::params_from_iter(args.iter().map(|a| a.as_ref())),
        row_to_entry,
    )?;
    let mut entries = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    attach_meta(conn, &mut entries)?;
    if f.group_by.as_deref() == Some("host") {
        group_by_host(&mut entries);
    }
    Ok(entries)
}

/// Contiguously group url entries by site, preserving the SQL sort within each group (the
/// sort is stable). There's no host column to `ORDER BY` — the host is parsed out of the
/// stored preview, which always holds the head of the url, so this can only happen after
/// the rows are fetched. Entries with no parseable host sort last.
fn group_by_host(entries: &mut [Entry]) {
    entries.sort_by_key(|e| {
        let host = crate::categorize::host_of(&e.preview);
        (host.is_none(), host.unwrap_or_default())
    });
}

pub fn get(conn: &Connection, id: i64) -> Result<Entry> {
    let entry = conn
        .query_row(
            &format!("SELECT {COLS} FROM entries WHERE id = ?1"),
            params![id],
            row_to_entry,
        )
        .with_context(|| format!("no entry with id {id}"))?;
    let mut one = [entry];
    attach_meta(conn, &mut one)?;
    let [entry] = one;
    Ok(entry)
}

// ---- metadata -------------------------------------------------------------------------

use clipborg_ipc::meta as rules;
use clipborg_ipc::{MetaEditReq, MetaResp, MetaRow, MetaSource};

/// Fill `meta` (user over fetched, empty values dropped) and `tags` for each entry.
fn attach_meta(conn: &Connection, entries: &mut [Entry]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let index: std::collections::HashMap<i64, usize> =
        entries.iter().enumerate().map(|(i, e)| (e.id, i)).collect();
    let ids: Vec<i64> = entries.iter().map(|e| e.id).collect();
    for chunk in ids.chunks(500) {
        let marks = vec!["?"; chunk.len()].join(",");
        // `MetaSource::Fetched` sorts before `User` as text, so a user row overwrites the
        // fetched one (`source_sort_order_user_after_fetched` pins this).
        let mut stmt = conn.prepare(&format!(
            "SELECT entry_id, key, value FROM entry_meta WHERE entry_id IN ({marks})
             ORDER BY entry_id, key, source"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, key, value) = row?;
            if let Some(&i) = index.get(&id) {
                entries[i].meta.insert(key, value);
            }
        }
        let mut stmt = conn.prepare(&format!(
            "SELECT entry_id, tag FROM entry_tags WHERE entry_id IN ({marks}) ORDER BY entry_id, tag"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, tag) = row?;
            if let Some(&i) = index.get(&id) {
                entries[i].tags.push(tag);
            }
        }
    }
    Ok(())
}

/// The category the categorizer gave the entry, ignoring a user override: what an editor
/// shows as the "detected" value.
pub fn detected_category(conn: &Connection, id: i64) -> Result<String> {
    conn.query_row("SELECT category FROM entries WHERE id = ?1", [id], |r| {
        r.get(0)
    })
    .with_context(|| format!("no entry with id {id}"))
}

fn require_entry(conn: &Connection, id: i64) -> Result<()> {
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM entries WHERE id = ?1", [id], |r| {
        r.get(0)
    })?;
    if n == 0 {
        bail!("no entry with id {id}");
    }
    Ok(())
}

/// Every stored metadata row of an entry, both sources, and its tags.
pub fn meta_rows(conn: &Connection, id: i64) -> Result<MetaResp> {
    require_entry(conn, id)?;
    let mut stmt = conn.prepare(
        "SELECT key, value, source, updated_at FROM entry_meta WHERE entry_id = ?1
         ORDER BY key, source DESC",
    )?;
    let rows = stmt
        .query_map([id], |r| {
            let source: String = r.get(2)?;
            Ok(MetaRow {
                key: r.get(0)?,
                value: r.get(1)?,
                // never mislabel a row of unknown provenance as fetched
                source: MetaSource::parse(&source).ok_or_else(|| {
                    rusqlite::Error::FromSqlConversionFailure(
                        2,
                        rusqlite::types::Type::Text,
                        format!("unknown metadata source {source:?}").into(),
                    )
                })?,
                updated_at: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut stmt = conn.prepare("SELECT tag FROM entry_tags WHERE entry_id = ?1 ORDER BY tag")?;
    let tags = stmt
        .query_map([id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(MetaResp { rows, tags })
}

/// Insert or update one `(entry, key, source)` metadata value.
fn upsert_meta(
    conn: &Connection,
    entry_id: i64,
    key: &str,
    value: &str,
    source: MetaSource,
    now: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO entry_meta (entry_id, key, value, source, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (entry_id, key, source) DO UPDATE SET value = ?3, updated_at = ?5",
        params![entry_id, key, value, source.as_str(), now],
    )?;
    Ok(())
}

/// Apply a `meta_edit` to the user's rows, atomically: everything is validated first, so a
/// bad key or tag changes nothing.
pub fn edit_meta(conn: &Connection, id: i64, edit: &MetaEditReq) -> Result<()> {
    for (k, v) in &edit.set {
        rules::check_value(k, v).map_err(anyhow::Error::msg)?;
    }
    for k in &edit.unset {
        if !rules::valid_key(k) {
            bail!("invalid key {k:?}");
        }
    }
    let norm = |tags: &[String]| -> Result<Vec<String>> {
        tags.iter()
            .map(|t| {
                rules::normalize_tag(t).with_context(|| {
                    format!(
                        "invalid tag {t:?}: no spaces or commas, at most {} characters",
                        rules::MAX_TAG_LEN
                    )
                })
            })
            .collect()
    };
    let tag_add = norm(&edit.tag_add)?;
    let tag_remove = norm(&edit.tag_remove)?;

    let tx = conn.unchecked_transaction()?;
    require_entry(&tx, id)?;
    let ts = now();
    for k in &edit.unset {
        tx.execute(
            "DELETE FROM entry_meta WHERE entry_id = ?1 AND key = ?2 AND source = ?3",
            params![id, k, MetaSource::User.as_str()],
        )?;
    }
    for (k, v) in &edit.set {
        upsert_meta(&tx, id, k, v, MetaSource::User, ts)?;
    }
    for t in &tag_remove {
        tx.execute(
            "DELETE FROM entry_tags WHERE entry_id = ?1 AND tag = ?2",
            params![id, t],
        )?;
    }
    for t in &tag_add {
        tx.execute(
            "INSERT OR IGNORE INTO entry_tags (entry_id, tag) VALUES (?1, ?2)",
            params![id, t],
        )?;
    }
    check_limits(&tx, id)?;
    refresh_meta_fts(&tx, id)?;
    tx.commit()?;
    Ok(())
}

fn check_limits(conn: &Connection, id: i64) -> Result<()> {
    let keys: i64 = conn.query_row(
        // the user's own only: fetched rows are capped by `set_fetched`, and must never be what
        // blocks an edit
        "SELECT COUNT(*) FROM entry_meta WHERE entry_id = ?1 AND source = ?2",
        params![id, MetaSource::User.as_str()],
        |r| r.get(0),
    )?;
    if keys as usize > rules::MAX_KEYS {
        bail!(
            "an entry holds at most {} values of your own",
            rules::MAX_KEYS
        );
    }
    let tags: i64 = conn.query_row(
        "SELECT COUNT(*) FROM entry_tags WHERE entry_id = ?1",
        [id],
        |r| r.get(0),
    )?;
    if tags as usize > rules::MAX_TAGS {
        bail!("an entry holds at most {} tags", rules::MAX_TAGS);
    }
    Ok(())
}

/// Replace an entry's fetched metadata with `values` (a refetch). User rows are untouched.
/// Invalid keys are skipped, values are trimmed and cut to the length limit, and empty ones
/// are not stored: what a page says is not trusted to be well-formed.
#[cfg(test)]
pub fn set_fetched(conn: &Connection, id: i64, values: &[(&str, String)]) -> Result<()> {
    set_fetched_if(conn, id, None, values).map(|_| ())
}

/// [`set_fetched`], only while the entry still holds the content with `expected_hash`. A fetch
/// takes seconds: in that time the entry can be edited, or deleted and its id reused by a new
/// clip (no AUTOINCREMENT), and a page's title must not land on whatever is there now.
/// `Ok(false)` = not written.
/// URL entries with no fetched metadata at all: the ones a startup classification may write
/// to without replacing anything a page said.
pub fn url_ids_without_fetched(conn: &Connection) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT id FROM entries WHERE category = 'url' AND NOT EXISTS \
         (SELECT 1 FROM entry_meta m WHERE m.entry_id = entries.id AND m.source = ?1) \
         ORDER BY id",
    )?;
    let ids = stmt
        .query_map([MetaSource::Fetched.as_str()], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(ids)
}

pub fn set_fetched_if(
    conn: &Connection,
    id: i64,
    expected_hash: Option<&str>,
    values: &[(&str, String)],
) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    require_entry(&tx, id)?;
    if let Some(want) = expected_hash {
        let have: String =
            tx.query_row("SELECT hash FROM entries WHERE id = ?1", [id], |r| r.get(0))?;
        if have != want {
            return Ok(false);
        }
    }
    tx.execute(
        "DELETE FROM entry_meta WHERE entry_id = ?1 AND source = ?2",
        params![id, MetaSource::Fetched.as_str()],
    )?;
    let ts = now();
    let mut stored = 0;
    for (k, v) in values {
        // No control characters at all: a page title is printed by `clipborg list` straight
        // to a terminal, and an ESC in it (`&#27;]52;…`) would be a terminal command.
        let v: String = v
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(rules::MAX_VALUE_LEN)
            .collect();
        if v.is_empty() || !rules::valid_key(k) || rules::check_value(k, &v).is_err() {
            continue;
        }
        if stored >= rules::MAX_KEYS / 2 {
            break;
        }
        upsert_meta(&tx, id, k, &v, MetaSource::Fetched, ts)?;
        stored += 1;
    }
    refresh_meta_fts(&tx, id)?;
    tx.commit()?;
    Ok(true)
}

/// Rewrite the entry's `meta_fts` row from its effective metadata and tags.
pub fn refresh_meta_fts(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM meta_fts WHERE rowid = ?1", [id])?;
    let mut one = [Entry {
        id,
        ..Default::default()
    }];
    attach_meta(conn, &mut one)?;
    let e = &one[0];
    let mut text: Vec<&str> = e
        .meta
        .iter()
        .filter(|(k, _)| k.as_str() != "category")
        .map(|(_, v)| v.as_str())
        .collect();
    text.extend(e.tags.iter().map(String::as_str));
    if !text.is_empty() {
        conn.execute(
            "INSERT INTO meta_fts (rowid, text) VALUES (?1, ?2)",
            params![id, text.join("\n")],
        )?;
    }
    Ok(())
}

/// Rows that have something the user wrote on them (a non-empty metadata value, a category
/// override included, or a tag). `prune` keeps these: annotating an entry says it is worth
/// keeping. An empty user value only hides a fetched one (or is a no-op `category`), so it is
/// not an annotation. An explicit delete still removes annotated rows.
// Static SQL cannot bind: `'user'` is `MetaSource::User.as_str()`, pinned by a test.
const ANNOTATED_SQL: &str = "(EXISTS (SELECT 1 FROM entry_meta m WHERE m.entry_id = entries.id \
     AND m.source = 'user' AND m.value != '') OR EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = entries.id))";

pub fn touch(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE entries SET last_used_at=?2, use_count=use_count+1 WHERE id=?1",
        params![id, now()],
    )?;
    Ok(())
}

/// `expires_at` is required for `PinMode::Until` and cleared (`NULL`) for every other mode.
pub fn set_pin_mode(
    conn: &Connection,
    id: i64,
    mode: PinMode,
    expires_at: Option<i64>,
) -> Result<()> {
    if mode == PinMode::Until && expires_at.is_none() {
        bail!("pin mode 'until' requires an expires_at timestamp");
    }
    let expires_at = if mode == PinMode::Until {
        expires_at
    } else {
        None
    };
    let n = conn.execute(
        "UPDATE entries SET pin_mode=?2, expires_at=?3 WHERE id=?1",
        params![id, mode.as_str(), expires_at],
    )?;
    if n == 0 {
        bail!("no entry with id {id}");
    }
    Ok(())
}

pub fn edit_content(conn: &Connection, id: i64, content: &str) -> Result<()> {
    let entry = get(conn, id)?;
    if entry.kind != "text" && entry.kind != "files" {
        bail!("cannot edit {} entries", entry.kind);
    }
    let hash = blake3::hash(content.as_bytes()).to_hex().to_string();
    let category = if entry.kind == "files" {
        "files".to_string()
    } else {
        crate::categorize::categorize_text(content, entry.filetype.as_deref()).to_string()
    };
    let preview = crate::categorize::preview_of(content, 120);
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE entries SET content=?2, preview=?3, hash=?4, category=?5, modified_at=?6
         WHERE id=?1",
        params![id, content, preview, hash, category, now()],
    )?;
    // What was fetched described the old content (a page title for the old URL); the user's
    // own values are about the entry and stay.
    tx.execute(
        "DELETE FROM entry_meta WHERE entry_id = ?1 AND source = ?2",
        params![id, MetaSource::Fetched.as_str()],
    )?;
    refresh_meta_fts(&tx, id)?;
    tx.commit()?;
    Ok(())
}

#[derive(Debug, Default, Clone)]
pub struct DeleteFilter {
    pub ids: Vec<i64>,
    pub list: ListFilter,
    pub pattern: Option<String>,
    pub all: bool,
    pub include_pinned: bool,
}

/// Select candidate rows for deletion. Regex `pattern` is applied in Rust
/// (no REGEXP function in bundled sqlite). Protected rows (favorites, session
/// pins, not-yet-expired manual pins) are excluded unless `include_pinned`.
///
/// Whether the filter constrains anything is decided from the SQL it actually builds, not
/// from which fields are `Some`: `--category ''`, `--category ','` or a blank query are
/// present but build no clause, so they would select every row. An empty `pattern` is the
/// same (an empty regex matches everything).
pub fn delete_candidates(conn: &Connection, f: &DeleteFilter) -> Result<Vec<Entry>> {
    let mut clauses = Vec::new();
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    build_where(&f.list, &mut clauses, &mut args);
    let pattern = f.pattern.as_deref().filter(|p| !p.is_empty());
    if clauses.is_empty() && f.ids.is_empty() && pattern.is_none() && !f.all {
        bail!("refusing unconstrained delete; pass --all to delete everything");
    }
    if !f.ids.is_empty() {
        let marks = f.ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        clauses.push(format!("id IN ({marks})"));
        for id in &f.ids {
            args.push(Box::new(*id));
        }
    }
    if !f.include_pinned {
        clauses.push(format!("NOT {PROTECTED_SQL}"));
        args.push(Box::new(now()));
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!("SELECT {COLS} FROM entries {where_sql} ORDER BY id");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows: Vec<Entry> = stmt
        .query_map(
            rusqlite::params_from_iter(args.iter().map(|a| a.as_ref())),
            row_to_entry,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some(pat) = pattern {
        let re = regex::Regex::new(pat).with_context(|| format!("invalid --pattern: {pat}"))?;
        rows.retain(|e| {
            e.content
                .as_deref()
                .map(|c| re.is_match(c))
                .unwrap_or(false)
                || re.is_match(&e.preview)
                || re.is_match(&e.window_title)
        });
    }
    Ok(rows)
}

/// Delete rows by id, returning image paths that must be unlinked by the caller.
pub fn delete_ids(conn: &Connection, entries: &[Entry]) -> Result<Vec<String>> {
    let mut images = Vec::new();
    for chunk in entries.chunks(500) {
        let marks = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let args = rusqlite::params_from_iter(chunk.iter().map(|e| e.id));
        conn.execute(&format!("DELETE FROM entries WHERE id IN ({marks})"), args)?;
        images.extend(chunk.iter().filter_map(|e| e.image_path.clone()));
    }
    Ok(images)
}

/// Enforce per-kind caps; protected rows (favorites, session pins, not-yet-expired
/// manual pins) neither count nor get pruned. Returns image paths to unlink.
pub fn prune(conn: &Connection, retention: &crate::config::Retention) -> Result<Vec<String>> {
    // Expired `until` pins rejoin normal eligibility before caps are applied below.
    conn.execute(
        "UPDATE entries SET pin_mode='none', expires_at=NULL
         WHERE pin_mode='until' AND expires_at <= ?1",
        params![now()],
    )?;

    let mut images = Vec::new();
    for (kinds, cap) in [
        (vec!["text"], retention.max_text_entries),
        (vec!["image"], retention.max_image_entries),
        (vec!["files"], retention.max_file_entries),
    ] {
        let kind = kinds[0];
        let sql = format!(
            "SELECT id, image_path FROM entries
             WHERE kind = ? AND NOT {PROTECTED_SQL} AND NOT {ANNOTATED_SQL}
             ORDER BY last_used_at DESC LIMIT -1 OFFSET ?"
        );
        let mut stmt = conn.prepare(&sql)?;
        let victims: Vec<(i64, Option<String>)> = stmt
            .query_map(params![kind, now(), cap as i64], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for chunk in victims.chunks(500) {
            let marks = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let args = rusqlite::params_from_iter(chunk.iter().map(|(id, _)| *id));
            conn.execute(&format!("DELETE FROM entries WHERE id IN ({marks})"), args)?;
        }
        images.extend(victims.into_iter().filter_map(|(_, p)| p));
    }
    Ok(images)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_source_stored_form_is_stable() {
        // stored values and the static SQL literals (`'user'`, `'fetched'`) depend on these
        assert_eq!(MetaSource::User.as_str(), "user");
        assert_eq!(MetaSource::Fetched.as_str(), "fetched");
        for s in [MetaSource::User, MetaSource::Fetched] {
            assert_eq!(MetaSource::parse(s.as_str()), Some(s));
        }
        assert_eq!(MetaSource::parse("other"), None);
    }

    #[test]
    fn source_sort_order_user_after_fetched() {
        // `attach_meta` relies on it: later rows (user) overwrite earlier ones (fetched)
        assert!(MetaSource::Fetched.as_str() < MetaSource::User.as_str());
    }

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        create_all(&conn);
        conn
    }

    fn text_entry(content: &str) -> NewEntry {
        NewEntry {
            hash: blake3::hash(content.as_bytes()).to_hex().to_string(),
            kind: "text".into(),
            category: "text".into(),
            content: Some(content.into()),
            preview: content.into(),
            app_class: "ghostty".into(),
            window_title: "term".into(),
            source: "clipboard".into(),
            ..Default::default()
        }
    }

    #[test]
    fn insert_then_bump() {
        let conn = mem();
        let e = text_entry("hello");
        assert!(matches!(
            insert_or_merge(&conn, &e, 5).unwrap(),
            InsertOutcome::Inserted(_)
        ));
        // same content immediately: merged (within window)
        assert!(matches!(
            insert_or_merge(&conn, &e, 5).unwrap(),
            InsertOutcome::Merged(_)
        ));
        // outside window: bumped
        conn.execute("UPDATE entries SET last_used_at = last_used_at - 100", [])
            .unwrap();
        assert!(matches!(
            insert_or_merge(&conn, &e, 5).unwrap(),
            InsertOutcome::Bumped(_)
        ));
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        let uses: i64 = conn
            .query_row("SELECT use_count FROM entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uses, 3);
    }

    #[test]
    fn nvim_merge_wins() {
        let conn = mem();
        insert_or_merge(&conn, &text_entry("yanked"), 5).unwrap();
        let mut nv = text_entry("yanked");
        nv.source = "nvim".into();
        nv.file_path = Some("/tmp/x.lua".into());
        nv.filetype = Some("lua".into());
        nv.category = "code".into();
        assert!(matches!(
            insert_or_merge(&conn, &nv, 5).unwrap(),
            InsertOutcome::Merged(_)
        ));
        let e = &list(&conn, &ListFilter::default()).unwrap()[0];
        assert_eq!(e.source, "nvim");
        assert_eq!(e.filetype.as_deref(), Some("lua"));
        assert_eq!(e.category, "code");
        // clipboard attribution retained
        assert_eq!(e.app_class, "ghostty");
    }

    #[test]
    fn fts_search() {
        let conn = mem();
        insert_or_merge(&conn, &text_entry("the quick brown fox"), 5).unwrap();
        insert_or_merge(&conn, &text_entry("lazy dog"), 5).unwrap();
        let f = ListFilter {
            query: Some("qui".into()),
            ..Default::default()
        };
        let hits = list(&conn, &f).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].content.as_deref(), Some("the quick brown fox"));
        // FTS syntax injection is neutralized
        let f = ListFilter {
            query: Some("\"unbalanced AND (".into()),
            ..Default::default()
        };
        assert!(list(&conn, &f).unwrap().is_empty());
    }

    #[test]
    fn fts_follows_edit() {
        let conn = mem();
        insert_or_merge(&conn, &text_entry("original words"), 5).unwrap();
        let id = list(&conn, &ListFilter::default()).unwrap()[0].id;
        edit_content(&conn, id, "replacement prose").unwrap();
        let hits = list(
            &conn,
            &ListFilter {
                query: Some("replacement".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        let hits = list(
            &conn,
            &ListFilter {
                query: Some("original".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(hits.is_empty());
        assert!(get(&conn, id).unwrap().modified_at >= get(&conn, id).unwrap().created_at);
    }

    #[test]
    fn pinned_survives_prune_and_delete() {
        let conn = mem();
        for i in 0..5 {
            insert_or_merge(&conn, &text_entry(&format!("entry {i}")), 5).unwrap();
        }
        let id = list(&conn, &ListFilter::default()).unwrap()[4].id;
        set_pin_mode(&conn, id, PinMode::Forever, None).unwrap();
        let retention = crate::config::Retention {
            max_text_entries: 2,
            max_image_entries: 0,
            max_file_entries: 0,
        };
        prune(&conn, &retention).unwrap();
        let left = list(&conn, &ListFilter::default()).unwrap();
        assert_eq!(left.len(), 3); // 2 cap + 1 pinned
        assert!(left.iter().any(|e| e.id == id));

        let df = DeleteFilter {
            all: true,
            ..Default::default()
        };
        let victims = delete_candidates(&conn, &df).unwrap();
        assert_eq!(victims.len(), 2);
        delete_ids(&conn, &victims).unwrap();
        let left = list(&conn, &ListFilter::default()).unwrap();
        assert_eq!(left.len(), 1);
        assert!(left[0].is_pinned());
    }

    #[test]
    fn unconstrained_delete_refused() {
        let conn = mem();
        assert!(delete_candidates(&conn, &DeleteFilter::default()).is_err());
    }

    /// A filter that is present but builds no clause selects every row, so it must count as
    /// no filter at all: `--category ''`, `--category ','`, `--pattern ''`, `query: "  "`.
    #[test]
    fn empty_filters_are_not_constraints() {
        let conn = mem();
        insert_or_merge(&conn, &text_entry("alpha"), 5).unwrap();
        insert_or_merge(&conn, &text_entry("beta"), 5).unwrap();
        let with_list = |list: ListFilter| DeleteFilter {
            list,
            ..Default::default()
        };
        let cases = [
            with_list(ListFilter {
                category: Some(String::new()),
                ..Default::default()
            }),
            with_list(ListFilter {
                category: Some(" , ,".into()),
                ..Default::default()
            }),
            with_list(ListFilter {
                query: Some("   ".into()),
                ..Default::default()
            }),
            DeleteFilter {
                pattern: Some(String::new()),
                ..Default::default()
            },
        ];
        for f in cases {
            let err = delete_candidates(&conn, &f).expect_err(&format!("{f:?}"));
            assert!(err.to_string().contains("unconstrained"), "{err}");
            // ...and the same filter with `all` is the explicit delete-everything
            let all = DeleteFilter { all: true, ..f };
            assert_eq!(delete_candidates(&conn, &all).unwrap().len(), 2);
        }
    }

    #[test]
    fn until_pin_expires_and_rejoins_prune() {
        let conn = mem();
        for i in 0..3 {
            insert_or_merge(&conn, &text_entry(&format!("entry {i}")), 5).unwrap();
        }
        let id = list(&conn, &ListFilter::default()).unwrap()[2].id;
        set_pin_mode(&conn, id, PinMode::Until, Some(now() + 3600)).unwrap();
        // not yet expired: excluded from unprotected delete candidates
        let df = DeleteFilter {
            all: true,
            ..Default::default()
        };
        let victims = delete_candidates(&conn, &df).unwrap();
        assert!(!victims.iter().any(|e| e.id == id));

        // force it into the past, then a prune sweep should flip it back to 'none'
        conn.execute(
            "UPDATE entries SET expires_at = ?1 WHERE id = ?2",
            params![now() - 10, id],
        )
        .unwrap();
        let retention = crate::config::Retention {
            max_text_entries: 100,
            max_image_entries: 0,
            max_file_entries: 0,
        };
        prune(&conn, &retention).unwrap();
        assert_eq!(get(&conn, id).unwrap().pin_mode, "none");
    }

    #[test]
    fn session_pin_survives_delete_until_reset() {
        let conn = mem();
        insert_or_merge(&conn, &text_entry("keep for session"), 5).unwrap();
        let id = list(&conn, &ListFilter::default()).unwrap()[0].id;
        set_pin_mode(&conn, id, PinMode::Session, None).unwrap();

        let df = DeleteFilter {
            all: true,
            ..Default::default()
        };
        assert!(delete_candidates(&conn, &df).unwrap().is_empty());

        // simulate the daemon-startup reset (daemon::run does this once at boot)
        conn.execute(
            "UPDATE entries SET pin_mode='none', expires_at=NULL WHERE pin_mode='session'",
            [],
        )
        .unwrap();
        let victims = delete_candidates(&conn, &df).unwrap();
        assert_eq!(victims.len(), 1);
        assert_eq!(victims[0].id, id);
    }

    #[test]
    fn pin_mode_filter_and_sort() {
        let conn = mem();
        insert_or_merge(&conn, &text_entry("fav"), 5).unwrap();
        let fav_id = list(&conn, &ListFilter::default()).unwrap()[0].id;
        set_pin_mode(&conn, fav_id, PinMode::Forever, None).unwrap();
        insert_or_merge(&conn, &text_entry("plain"), 5).unwrap();

        let f = ListFilter {
            pin_mode: Some("forever".into()),
            ..Default::default()
        };
        let hits = list(&conn, &f).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, fav_id);

        let f = ListFilter {
            sort: Some("use_count".into()),
            ..Default::default()
        };
        // both have use_count 1 initially; touch one to bump it to the front
        touch(&conn, fav_id).unwrap();
        let hits = list(&conn, &f).unwrap();
        assert_eq!(hits[0].id, fav_id);
    }

    #[test]
    fn delete_by_pattern_and_app() {
        let conn = mem();
        insert_or_merge(&conn, &text_entry("my api_key = 123"), 5).unwrap();
        let mut other = text_entry("innocent");
        other.app_class = "brave".into();
        insert_or_merge(&conn, &other, 5).unwrap();

        let df = DeleteFilter {
            pattern: Some("api_key".into()),
            ..Default::default()
        };
        let v = delete_candidates(&conn, &df).unwrap();
        assert_eq!(v.len(), 1);

        let df = DeleteFilter {
            list: ListFilter {
                app: Some("brave".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let v = delete_candidates(&conn, &df).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].app_class, "brave");
    }

    // ---- metadata ----

    fn id_of(o: InsertOutcome) -> i64 {
        match o {
            InsertOutcome::Inserted(id) | InsertOutcome::Merged(id) | InsertOutcome::Bumped(id) => {
                id
            }
        }
    }

    fn set(pairs: &[(&str, &str)]) -> MetaEditReq {
        MetaEditReq {
            set: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    fn search(conn: &Connection, q: &str) -> Vec<i64> {
        let f = ListFilter {
            query: Some(q.into()),
            ..Default::default()
        };
        list(conn, &f).unwrap().iter().map(|e| e.id).collect()
    }

    #[test]
    fn user_value_beats_fetched_and_refetch_keeps_it() {
        let conn = mem();
        let id = id_of(insert_or_merge(&conn, &text_entry("https://example.com/a"), 5).unwrap());
        set_fetched(
            &conn,
            id,
            &[("title", "Fetched".into()), ("site", "Ex".into())],
        )
        .unwrap();
        assert_eq!(get(&conn, id).unwrap().title(), Some("Fetched"));

        edit_meta(&conn, id, &set(&[("title", "Mine")])).unwrap();
        set_fetched(&conn, id, &[("title", "Refetched".into())]).unwrap();
        let e = get(&conn, id).unwrap();
        assert_eq!(e.title(), Some("Mine"));
        // the refetch replaced every fetched row: `site` is gone
        assert_eq!(e.meta("site"), None);

        // unset brings the fetched value back; "" hides it
        edit_meta(
            &conn,
            id,
            &MetaEditReq {
                unset: vec!["title".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(get(&conn, id).unwrap().title(), Some("Refetched"));
        edit_meta(&conn, id, &set(&[("title", "")])).unwrap();
        let e = get(&conn, id).unwrap();
        assert_eq!(e.title(), None);
        // kept as "" so a front-end knows the title is hidden, not just missing
        assert_eq!(e.meta.get("title").map(String::as_str), Some(""));
        let rows = meta_rows(&conn, id).unwrap().rows;
        assert_eq!(rows.len(), 2, "{rows:?}");
    }

    #[test]
    fn bad_edit_changes_nothing() {
        let conn = mem();
        let id = id_of(insert_or_merge(&conn, &text_entry("x"), 5).unwrap());
        let mut edit = set(&[("title", "ok")]);
        edit.tag_add = vec!["fine".into(), "not fine".into()];
        assert!(edit_meta(&conn, id, &edit).is_err());
        assert!(edit_meta(&conn, id, &set(&[("Bad Key", "v")])).is_err());
        assert!(edit_meta(&conn, id, &set(&[("category", "video")])).is_err());
        assert!(edit_meta(&conn, 999, &set(&[("title", "x")])).is_err());
        let m = meta_rows(&conn, id).unwrap();
        assert!(m.rows.is_empty() && m.tags.is_empty());
    }

    #[test]
    fn limits_hold() {
        let conn = mem();
        let id = id_of(insert_or_merge(&conn, &text_entry("x"), 5).unwrap());
        let tags: Vec<String> = (0..=rules::MAX_TAGS).map(|i| format!("t{i}")).collect();
        let edit = MetaEditReq {
            tag_add: tags,
            ..Default::default()
        };
        assert!(edit_meta(&conn, id, &edit).is_err());
        assert!(meta_rows(&conn, id).unwrap().tags.is_empty());
    }

    #[test]
    fn category_override_shows_and_filters() {
        let conn = mem();
        let id = id_of(insert_or_merge(&conn, &text_entry("let x = 1;"), 5).unwrap());
        edit_meta(&conn, id, &set(&[("category", "code")])).unwrap();
        assert_eq!(get(&conn, id).unwrap().category, "code");
        assert_eq!(detected_category(&conn, id).unwrap(), "text");
        let only = |cat: &str| {
            let f = ListFilter {
                category: Some(cat.into()),
                ..Default::default()
            };
            list(&conn, &f).unwrap().len()
        };
        assert_eq!(only("code"), 1);
        assert_eq!(only("text"), 0);
        // a content edit re-categorizes the stored column; the override still wins
        edit_content(&conn, id, "plain words").unwrap();
        assert_eq!(get(&conn, id).unwrap().category, "code");
    }

    #[test]
    fn search_finds_title_note_and_tag() {
        let conn = mem();
        let id =
            id_of(insert_or_merge(&conn, &text_entry("https://example.com/v?id=9"), 5).unwrap());
        insert_or_merge(&conn, &text_entry("unrelated"), 5).unwrap();
        set_fetched(&conn, id, &[("title", "Kittens compilation".into())]).unwrap();
        edit_meta(
            &conn,
            id,
            &MetaEditReq {
                set: [("note".to_string(), "watch tonight".to_string())].into(),
                tag_add: vec!["Cats".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(search(&conn, "kitt"), vec![id]);
        assert_eq!(search(&conn, "tonight"), vec![id]);
        assert_eq!(search(&conn, "cats"), vec![id]);
        // hidden fetched title is no longer searchable
        edit_meta(&conn, id, &set(&[("title", "")])).unwrap();
        assert!(search(&conn, "kitt").is_empty());
        // content search is unaffected
        assert_eq!(search(&conn, "unrel").len(), 1);
    }

    #[test]
    fn tag_filter() {
        let conn = mem();
        let a = id_of(insert_or_merge(&conn, &text_entry("a"), 5).unwrap());
        let b = id_of(insert_or_merge(&conn, &text_entry("b"), 5).unwrap());
        insert_or_merge(&conn, &text_entry("c"), 5).unwrap();
        for (id, tag) in [(a, "work"), (b, "home")] {
            let edit = MetaEditReq {
                tag_add: vec![tag.into()],
                ..Default::default()
            };
            edit_meta(&conn, id, &edit).unwrap();
        }
        let tagged = |t: &str| {
            let f = ListFilter {
                tag: Some(t.into()),
                ..Default::default()
            };
            let mut ids: Vec<i64> = list(&conn, &f).unwrap().iter().map(|e| e.id).collect();
            ids.sort();
            ids
        };
        assert_eq!(tagged("#Work"), vec![a]);
        assert_eq!(tagged("work,home"), vec![a, b]);
        assert_eq!(get(&conn, a).unwrap().tags, vec!["work".to_string()]);
    }

    #[test]
    fn recopy_keeps_metadata() {
        let conn = mem();
        let e = text_entry("same text");
        let id = id_of(insert_or_merge(&conn, &e, 5).unwrap());
        edit_meta(&conn, id, &set(&[("note", "keep me")])).unwrap();
        conn.execute("UPDATE entries SET last_used_at = last_used_at - 100", [])
            .unwrap();
        assert_eq!(id_of(insert_or_merge(&conn, &e, 5).unwrap()), id);
        assert_eq!(get(&conn, id).unwrap().meta("note"), Some("keep me"));
    }

    #[test]
    fn delete_removes_metadata_and_its_index() {
        let conn = mem();
        let id = id_of(insert_or_merge(&conn, &text_entry("gone soon"), 5).unwrap());
        let mut edit = set(&[("title", "Findable")]);
        edit.tag_add = vec!["x".into()];
        edit_meta(&conn, id, &edit).unwrap();
        delete_ids(&conn, &[get(&conn, id).unwrap()]).unwrap();
        for table in ["entry_meta", "entry_tags", "meta_fts"] {
            let n: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "{table}");
        }
        // a new row that reuses the id inherits nothing
        let again = id_of(insert_or_merge(&conn, &text_entry("new"), 5).unwrap());
        assert_eq!(again, id);
        assert!(get(&conn, again).unwrap().meta.is_empty());
        assert!(search(&conn, "findable").is_empty());
    }

    #[test]
    fn prune_keeps_annotated_entries() {
        let conn = mem();
        let mut ids = Vec::new();
        for i in 0..4 {
            ids.push(id_of(
                insert_or_merge(&conn, &text_entry(&format!("e{i}")), 5).unwrap(),
            ));
            conn.execute("UPDATE entries SET last_used_at = last_used_at - 10", [])
                .unwrap();
        }
        // ids[3] is the newest; ids[0] the oldest. Annotate the oldest two.
        edit_meta(&conn, ids[0], &set(&[("note", "keep")])).unwrap();
        let tag = MetaEditReq {
            tag_add: vec!["keep".into()],
            ..Default::default()
        };
        edit_meta(&conn, ids[1], &tag).unwrap();
        // a fetched value alone is not an annotation, and neither is a user row that only
        // hides one
        set_fetched(&conn, ids[2], &[("title", "t".into())]).unwrap();
        edit_meta(&conn, ids[2], &set(&[("title", "")])).unwrap();
        let r = crate::config::Retention {
            max_text_entries: 1,
            ..Default::default()
        };
        prune(&conn, &r).unwrap();
        let mut left: Vec<i64> = list(&conn, &ListFilter::default())
            .unwrap()
            .iter()
            .map(|e| e.id)
            .collect();
        left.sort();
        assert_eq!(left, vec![ids[0], ids[1], ids[3]]);
    }

    #[test]
    fn unknown_meta_source_is_an_error() {
        let conn = mem();
        let id = id_of(insert_or_merge(&conn, &text_entry("u"), 5).unwrap());
        // the CHECK constraint normally forbids this; bypass it to prove the reader refuses
        conn.execute_batch("PRAGMA ignore_check_constraints = ON")
            .unwrap();
        conn.execute(
            "INSERT INTO entry_meta (entry_id, key, value, source, updated_at)
             VALUES (?1, 'title', 'x', 'bogus', 0)",
            [id],
        )
        .unwrap();
        assert!(meta_rows(&conn, id).is_err());
    }

    #[test]
    fn fts_operator_words_are_literal_in_both_indexes() {
        let conn = mem();
        let a = id_of(insert_or_merge(&conn, &text_entry("salt AND pepper"), 5).unwrap());
        let b = id_of(insert_or_merge(&conn, &text_entry("plain words"), 5).unwrap());
        edit_meta(&conn, b, &set(&[("note", "this OR that NEAR star")])).unwrap();
        let hits = |q: &str| -> Vec<i64> {
            list(
                &conn,
                &ListFilter {
                    query: Some(q.into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .iter()
            .map(|e| e.id)
            .collect()
        };
        assert_eq!(hits("AND"), vec![a]);
        assert_eq!(hits("OR"), vec![b]);
        assert_eq!(hits("NEAR"), vec![b]);
        assert!(hits("NOT").is_empty());
        assert!(hits("*").is_empty());
        // quotes and `*` are punctuation to the tokenizer, never FTS syntax: no error, and
        // the word is matched as a plain prefix
        assert_eq!(hits("\"th*"), vec![b]);
    }

    #[test]
    fn delete_filter_uses_the_category_override() {
        let conn = mem();
        let a = id_of(insert_or_merge(&conn, &text_entry("alpha"), 5).unwrap());
        let b = id_of(insert_or_merge(&conn, &text_entry("beta"), 5).unwrap());
        edit_meta(&conn, a, &set(&[("category", "code")])).unwrap();
        let f = |cat: &str| DeleteFilter {
            list: ListFilter {
                category: Some(cat.into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let ids = |cat: &str| -> Vec<i64> {
            delete_candidates(&conn, &f(cat))
                .unwrap()
                .iter()
                .map(|e| e.id)
                .collect()
        };
        assert_eq!(ids("code"), vec![a]);
        assert_eq!(ids("text"), vec![b]);
    }

    #[test]
    fn fetched_values_are_cleaned() {
        let conn = mem();
        let id = id_of(insert_or_merge(&conn, &text_entry("u"), 5).unwrap());
        let long = "y".repeat(rules::MAX_VALUE_LEN + 50);
        set_fetched(
            &conn,
            id,
            &[
                ("title", "  padded\0 ".into()),
                ("Bad Key", "x".into()),
                ("description", long),
                ("site", "   ".into()),
            ],
        )
        .unwrap();
        let e = get(&conn, id).unwrap();
        assert_eq!(e.title(), Some("padded"));
        assert_eq!(e.meta("description").unwrap().len(), rules::MAX_VALUE_LEN);
        assert_eq!(e.meta.len(), 2, "{:?}", e.meta);
    }

    /// A deferred foreign-key violation passes every statement and fails only at `COMMIT`,
    /// which then leaves the transaction open. The connection must come back usable.
    #[test]
    fn a_failed_commit_is_rolled_back() {
        let conn = mem();
        let err = immediate(&conn, "a doomed write", |c| {
            c.execute_batch("PRAGMA defer_foreign_keys = ON")?;
            c.execute(
                "INSERT INTO entry_tags (entry_id, tag) VALUES (999, 'orphan')",
                [],
            )?;
            Ok(())
        })
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("finishing a doomed write"),
            "{err:#}"
        );
        assert!(conn.is_autocommit(), "transaction left open");
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM entry_tags", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        insert_or_merge(&conn, &text_entry("after"), 5).unwrap();
    }

    /// Scratch directory under the system temp dir, removed on drop.
    struct ScratchDir(std::path::PathBuf);

    impl ScratchDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("clipborg-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// `db_path = "~/clip.db"` puts the database in `$HOME`: opening it must not chmod the
    /// home directory. The database file itself is clipborg's and is still made private.
    #[test]
    fn open_leaves_a_user_chosen_parent_dir_alone() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = ScratchDir::new("db-parent");
        let home = scratch.0.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = home.join("clip.db");
        drop(open(&path).unwrap());
        assert_eq!(mode_of(&home), 0o755);
        assert_eq!(mode_of(&path), 0o600);
    }

    /// The v1 layout: a `pinned` flag instead of `pin_mode`/`expires_at`.
    fn make_v1(conn: &Connection) {
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_entries_pin_mode;
             ALTER TABLE entries DROP COLUMN pin_mode;
             ALTER TABLE entries DROP COLUMN expires_at;
             ALTER TABLE entries ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
             CREATE INDEX idx_entries_pinned ON entries(pinned);
             PRAGMA user_version = 1;",
        )
        .unwrap();
        for (i, (text, pinned)) in [("kept", 1), ("plain", 0)].into_iter().enumerate() {
            conn.execute(
                "INSERT INTO entries (hash, kind, category, content, preview, pinned,
                    created_at, modified_at, last_used_at)
                 VALUES (?1, 'text', 'text', ?2, ?2, ?3, ?4, ?4, ?4)",
                params![format!("h{i}"), text, pinned, 100 + i as i64],
            )
            .unwrap();
        }
    }

    #[test]
    fn migrates_a_version_1_database() {
        let scratch = ScratchDir::new("mig-v1");
        let path = scratch.0.join("db.sqlite3");
        make_v1(&Connection::open(&path).unwrap());
        let conn = open(&path).unwrap();
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        let mut modes: Vec<(String, String)> = list(&conn, &ListFilter::default())
            .unwrap()
            .into_iter()
            .map(|e| (e.preview, e.pin_mode))
            .collect();
        modes.sort();
        assert_eq!(
            modes,
            vec![
                ("kept".into(), "forever".into()),
                ("plain".into(), "none".into())
            ]
        );
        // the v3 tables are there too
        let id = list(&conn, &ListFilter::default()).unwrap()[0].id;
        edit_meta(&conn, id, &set(&[("title", "after")])).unwrap();
    }

    /// A database from a newer clipborg must not be opened (and possibly written) by an
    /// older one that doesn't know its schema.
    #[test]
    fn a_newer_database_is_refused() {
        let scratch = ScratchDir::new("mig-newer");
        let path = scratch.0.join("db.sqlite3");
        {
            let conn = Connection::open(&path).unwrap();
            create_all(&conn);
            conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
                .unwrap();
        }
        let err = format!("{:#}", open(&path).unwrap_err());
        assert!(err.contains("newer"), "{err}");
        let conn = Connection::open(&path).unwrap();
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION + 1);
    }

    /// The database and both WAL sidecars hold clipboard rows; all three are `0600`,
    /// including a database an older clipborg left `0644`.
    #[test]
    fn open_makes_the_database_and_sidecars_private() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = ScratchDir::new("db-modes");
        let path = scratch.0.join("db.sqlite3");
        drop(Connection::open(&path).unwrap());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let conn = open(&path).unwrap();
        insert_or_merge(&conn, &text_entry("secret-ish"), 5).unwrap();
        assert_eq!(mode_of(&path), 0o600);
        for sidecar in wal_sidecars(&path) {
            assert!(sidecar.exists(), "{}", sidecar.display());
            assert_eq!(mode_of(&sidecar), 0o600, "{}", sidecar.display());
        }
    }

    #[test]
    fn migrates_a_version_2_database() {
        let dir = std::env::temp_dir().join(format!("clipborg-meta-mig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("db.sqlite3");
        std::fs::create_dir_all(&dir).unwrap();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.pragma_update(None, "user_version", 2).unwrap();
            insert_or_merge(&conn, &text_entry("old row"), 5).unwrap();
        }
        let conn = open(&path).unwrap();
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        let rows = list(&conn, &ListFilter::default()).unwrap();
        assert_eq!(rows.len(), 1);
        edit_meta(&conn, rows[0].id, &set(&[("title", "after")])).unwrap();
        assert_eq!(search(&conn, "after"), vec![rows[0].id]);
        assert_eq!(search(&conn, "old"), vec![rows[0].id]);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_words_can_split_between_content_and_metadata() {
        let conn = mem();
        let id = id_of(insert_or_merge(&conn, &text_entry("copied from brave"), 5).unwrap());
        edit_meta(&conn, id, &set(&[("note", "watch tonight")])).unwrap();
        assert_eq!(search(&conn, "brave tonight"), vec![id]);
        assert!(search(&conn, "brave tomorrow").is_empty());
    }

    #[test]
    fn a_content_edit_drops_what_was_fetched_for_the_old_content() {
        let conn = mem();
        let id = id_of(insert_or_merge(&conn, &text_entry("https://example.com/a"), 5).unwrap());
        set_fetched(&conn, id, &[("title", "Old page".into())]).unwrap();
        edit_meta(&conn, id, &set(&[("note", "mine")])).unwrap();
        edit_content(&conn, id, "now plain text").unwrap();
        let e = get(&conn, id).unwrap();
        assert_eq!(e.title(), None);
        assert_eq!(e.meta("note"), Some("mine"));
        assert!(search(&conn, "old").is_empty());
        assert_eq!(search(&conn, "mine"), vec![id]);
    }

    #[test]
    fn fetched_rows_never_block_the_users_edits() {
        let conn = mem();
        let id = id_of(insert_or_merge(&conn, &text_entry("x"), 5).unwrap());
        let mine: Vec<(String, String)> = (0..rules::MAX_KEYS - 1)
            .map(|i| (format!("k{i}"), "v".to_string()))
            .collect();
        let edit = MetaEditReq {
            set: mine.into_iter().collect(),
            ..Default::default()
        };
        edit_meta(&conn, id, &edit).unwrap();
        let fetched: Vec<(&str, String)> = ["title", "site", "description", "subcategory"]
            .iter()
            .map(|k| (*k, "f".to_string()))
            .collect();
        set_fetched(&conn, id, &fetched).unwrap();
        // one more of the user's own still fits; the tag too
        let mut edit = set(&[("note", "last")]);
        edit.tag_add = vec!["t".into()];
        edit_meta(&conn, id, &edit).unwrap();
        assert!(edit_meta(&conn, id, &set(&[("extra", "over")])).is_err());
    }

    #[test]
    fn an_invalid_tag_filter_matches_nothing() {
        let conn = mem();
        insert_or_merge(&conn, &text_entry("a"), 5).unwrap();
        for t in ["#", ",", "a b"] {
            let f = ListFilter {
                tag: Some(t.into()),
                ..Default::default()
            };
            assert!(list(&conn, &f).unwrap().is_empty(), "{t:?}");
        }
    }

    #[test]
    fn fetched_values_carry_no_control_characters() {
        let conn = mem();
        let id = id_of(insert_or_merge(&conn, &text_entry("u"), 5).unwrap());
        set_fetched(
            &conn,
            id,
            &[("title", "\u{1b}]52;c;aGk=\u{7}Inno\ncent\t page".into())],
        )
        .unwrap();
        let t = get(&conn, id).unwrap().title().unwrap().to_string();
        assert!(!t.chars().any(char::is_control), "{t:?}");
        assert_eq!(t, "]52;c;aGk= Inno cent page");
    }

    #[test]
    fn migration_is_safe_to_meet_twice() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        // a crash left one v3 table behind with the version still 2
        conn.execute_batch(
            "CREATE TABLE entry_tags (entry_id INTEGER NOT NULL, tag TEXT NOT NULL, \
             PRIMARY KEY (entry_id, tag)); PRAGMA user_version = 2;",
        )
        .unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM entry_meta", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }
}
