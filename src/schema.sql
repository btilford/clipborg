CREATE TABLE entries (
  id            INTEGER PRIMARY KEY,
  hash          TEXT NOT NULL,
  kind          TEXT NOT NULL,               -- 'text' | 'image' | 'files'
  category      TEXT NOT NULL,               -- 'url'|'color'|'file-path'|'email'|'code'|'text'|'image'|'files'
  content       TEXT,                        -- text / uri-list body; NULL for images
  preview       TEXT NOT NULL,
  image_path    TEXT,
  image_mime    TEXT,
  app_class     TEXT NOT NULL DEFAULT '',
  window_title  TEXT NOT NULL DEFAULT '',
  source        TEXT NOT NULL DEFAULT 'clipboard',  -- 'clipboard' | 'nvim'
  file_path     TEXT,
  filetype      TEXT,
  line_range    TEXT,
  register      TEXT,
  pin_mode      TEXT NOT NULL DEFAULT 'none', -- 'none'|'session'|'until'|'forever'
  expires_at    INTEGER,                      -- set when pin_mode = 'until'
  created_at    INTEGER NOT NULL,
  modified_at   INTEGER NOT NULL,
  last_used_at  INTEGER NOT NULL,
  use_count     INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX idx_entries_hash     ON entries(hash);
CREATE INDEX idx_entries_kind     ON entries(kind, last_used_at DESC);
CREATE INDEX idx_entries_app      ON entries(app_class);
CREATE INDEX idx_entries_created  ON entries(created_at);
CREATE INDEX idx_entries_pin_mode ON entries(pin_mode);

CREATE VIRTUAL TABLE entries_fts USING fts5(
  content, app_class, window_title, file_path,
  content='entries', content_rowid='id',
  tokenize="unicode61 tokenchars '_-./#'"
);

CREATE TRIGGER entries_ai AFTER INSERT ON entries BEGIN
  INSERT INTO entries_fts(rowid, content, app_class, window_title, file_path)
  VALUES (new.id, new.content, new.app_class, new.window_title, new.file_path);
END;

CREATE TRIGGER entries_ad AFTER DELETE ON entries BEGIN
  INSERT INTO entries_fts(entries_fts, rowid, content, app_class, window_title, file_path)
  VALUES ('delete', old.id, old.content, old.app_class, old.window_title, old.file_path);
END;

CREATE TRIGGER entries_au AFTER UPDATE ON entries BEGIN
  INSERT INTO entries_fts(entries_fts, rowid, content, app_class, window_title, file_path)
  VALUES ('delete', old.id, old.content, old.app_class, old.window_title, old.file_path);
  INSERT INTO entries_fts(rowid, content, app_class, window_title, file_path)
  VALUES (new.id, new.content, new.app_class, new.window_title, new.file_path);
END;
