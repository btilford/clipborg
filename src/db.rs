use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};
use serde::Serialize;
use std::path::Path;

const SCHEMA: &str = include_str!("schema.sql");
const SCHEMA_VERSION: i64 = 2;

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
        crate::secure_fs::create_dir_private(parent)?;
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

fn migrate(conn: &Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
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
const PROTECTED_SQL: &str =
    "(pin_mode = 'forever' OR pin_mode = 'session' OR (pin_mode = 'until' AND (expires_at IS NULL OR expires_at > ?)))";

#[derive(Debug, Clone, Serialize, Default)]
pub struct Entry {
    pub id: i64,
    pub hash: String,
    pub kind: String,
    pub category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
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
    pub pin_mode: String,
    pub expires_at: Option<i64>,
    pub created_at: i64,
    pub modified_at: i64,
    pub last_used_at: i64,
    pub use_count: i64,
}

impl Entry {
    /// True if under any protection level (favorite, session, or a not-yet-expired
    /// manual pin). Convenience for call sites that only care "is this protected at all",
    /// not which mode. The one true predicate used for query filtering lives in SQL
    /// (`PROTECTED_SQL`) since expiry depends on "now" at query time, not read time.
    pub fn is_pinned(&self) -> bool {
        self.pin_mode != "none"
    }
}

const COLS: &str = "id, hash, kind, category, content, preview, image_path, image_mime, \
     app_class, window_title, source, file_path, filetype, line_range, register, \
     pin_mode, expires_at, created_at, modified_at, last_used_at, use_count";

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
    conn.execute_batch("BEGIN IMMEDIATE")
        .context("starting insert_or_merge transaction")?;
    let result = insert_or_merge_locked(conn, e, dedup_window_secs);
    conn.execute_batch(if result.is_ok() { "COMMIT" } else { "ROLLBACK" })
        .context("finishing insert_or_merge transaction")?;
    result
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
}

fn build_where(
    f: &ListFilter,
    clauses: &mut Vec<String>,
    args: &mut Vec<Box<dyn rusqlite::ToSql>>,
) {
    if let Some(q) = &f.query {
        clauses.push("id IN (SELECT rowid FROM entries_fts WHERE entries_fts MATCH ?)".into());
        args.push(Box::new(fts_query(q)));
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
            clauses.push(format!("category IN ({placeholders})"));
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
        Some("app") => format!("ORDER BY app_class COLLATE NOCASE, window_title COLLATE NOCASE, {tie}"),
        Some("title") => format!("ORDER BY window_title COLLATE NOCASE, app_class COLLATE NOCASE, {tie}"),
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
    conn.query_row(
        &format!("SELECT {COLS} FROM entries WHERE id = ?1"),
        params![id],
        row_to_entry,
    )
    .with_context(|| format!("no entry with id {id}"))
}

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
    let expires_at = if mode == PinMode::Until { expires_at } else { None };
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
    conn.execute(
        "UPDATE entries SET content=?2, preview=?3, hash=?4, category=?5, modified_at=?6
         WHERE id=?1",
        params![id, content, preview, hash, category, now()],
    )?;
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

impl DeleteFilter {
    pub fn is_unconstrained(&self) -> bool {
        self.ids.is_empty()
            && self.pattern.is_none()
            && self.list.query.is_none()
            && self.list.app.is_none()
            && self.list.category.is_none()
            && self.list.kind.is_none()
            && self.list.pin_mode.is_none()
            && self.list.expiring_before.is_none()
            && self.list.older_than_secs.is_none()
    }
}

/// Select candidate rows for deletion. Regex `pattern` is applied in Rust
/// (no REGEXP function in bundled sqlite). Protected rows (favorites, session
/// pins, not-yet-expired manual pins) are excluded unless `include_pinned`.
pub fn delete_candidates(conn: &Connection, f: &DeleteFilter) -> Result<Vec<Entry>> {
    if f.is_unconstrained() && !f.all {
        bail!("refusing unconstrained delete; pass --all to delete everything");
    }
    let mut clauses = Vec::new();
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    build_where(&f.list, &mut clauses, &mut args);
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
    if let Some(pat) = &f.pattern {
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
             WHERE kind = ? AND NOT {PROTECTED_SQL}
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

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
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
}
