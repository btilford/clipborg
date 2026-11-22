-- Metadata on entries: user-written (title, note, category override, …) and fetched (a URL's
-- page title, site, description). One row per (entry, key, source): a user row wins over a
-- fetched one when reading, and a refetch only replaces fetched rows.
CREATE TABLE IF NOT EXISTS entry_meta (
  entry_id    INTEGER NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
  key         TEXT NOT NULL,
  value       TEXT NOT NULL,
  source      TEXT NOT NULL CHECK (source IN ('user', 'fetched')),
  updated_at  INTEGER NOT NULL,
  PRIMARY KEY (entry_id, key, source)
);

CREATE TABLE IF NOT EXISTS entry_tags (
  entry_id    INTEGER NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
  tag         TEXT NOT NULL,
  PRIMARY KEY (entry_id, tag)
);

CREATE INDEX IF NOT EXISTS idx_entry_tags_tag ON entry_tags(tag);

-- Search text from metadata and tags, one row per entry (rowid = entry id). Kept by the
-- daemon (`db::refresh_meta_fts`) rather than triggers: what it holds is the *effective* value
-- of each key, which a trigger on one row can't see. No backfill is needed: this schema
-- arrives together with the first metadata, so no entry has any when it is created.
CREATE VIRTUAL TABLE IF NOT EXISTS meta_fts USING fts5(
  text,
  tokenize="unicode61 tokenchars '_-./#'"
);

CREATE TRIGGER IF NOT EXISTS entries_ad_meta AFTER DELETE ON entries BEGIN
  DELETE FROM meta_fts WHERE rowid = old.id;
END;
