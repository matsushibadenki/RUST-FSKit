-- /reference/schema.sql
-- New empty evaluation volume only. Never apply on mount.
PRAGMA foreign_keys=ON;
PRAGMA journal_mode=WAL;
PRAGMA synchronous=FULL;
BEGIN IMMEDIATE;
PRAGMA user_version=1;
CREATE TABLE volume(
 singleton INTEGER PRIMARY KEY CHECK(singleton=1),
 uuid BLOB NOT NULL CHECK(length(uuid)=16),
 committed_seq INTEGER NOT NULL CHECK(committed_seq>=0)
) STRICT;
CREATE TABLE nodes(
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 kind TEXT NOT NULL CHECK(kind IN('file','dir')),
 gen INTEGER NOT NULL DEFAULT 1 CHECK(gen>0),
 rev INTEGER NOT NULL DEFAULT 1 CHECK(rev>0),
 size INTEGER NOT NULL DEFAULT 0 CHECK(size>=0),
 mode INTEGER NOT NULL CHECK(mode BETWEEN 0 AND 511),
 mtime_ns INTEGER NOT NULL DEFAULT 0,
 ctime_ns INTEGER NOT NULL DEFAULT 0,
 orphan INTEGER NOT NULL DEFAULT 0 CHECK(orphan IN(0,1)),
 CHECK(kind='file' OR size=0),
 CHECK(id<>1 OR (kind='dir' AND orphan=0))
) STRICT;
CREATE TABLE entries(
 parent INTEGER NOT NULL REFERENCES nodes(id),
 name_key BLOB NOT NULL CHECK(length(name_key) BETWEEN 1 AND 255),
 display BLOB NOT NULL CHECK(length(display) BETWEEN 1 AND 255),
 child INTEGER NOT NULL UNIQUE REFERENCES nodes(id) CHECK(child<>1),
 PRIMARY KEY(parent,name_key), CHECK(parent<>child)
) STRICT;
CREATE TABLE chunks(
 node INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
 idx INTEGER NOT NULL CHECK(idx>=0),
 data BLOB NOT NULL CHECK(length(data) BETWEEN 1 AND 65536),
 PRIMARY KEY(node,idx)
) STRICT;
CREATE TABLE xattrs(
 node INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
 name BLOB NOT NULL CHECK(length(name)>0), value BLOB NOT NULL,
 PRIMARY KEY(node,name)
) STRICT;
INSERT INTO volume VALUES(1,randomblob(16),0);
INSERT INTO nodes(id,kind,mode) VALUES(1,'dir',448);
COMMIT;
