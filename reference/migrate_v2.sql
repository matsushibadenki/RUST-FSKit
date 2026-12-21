ALTER TABLE nodes ADD COLUMN atime_ns INTEGER NOT NULL DEFAULT 0;
UPDATE nodes SET atime_ns=mtime_ns;
CREATE INDEX entries_parent_child ON entries(parent,child);
PRAGMA user_version=2;
