//! Offline, owner-private reference volumes. Never run the DDL during open.
#![forbid(unsafe_code)]
use fs_core::{Entry, Error, Kind, Node, Result, Snapshot, Stat, name_key};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use rustix::fs::{self, Mode, OFlags};
use std::{
    fs::File,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        io::AsFd,
    },
    path::Path,
};

const DATABASE: &str = "volume.sqlite";
const CHUNK: u64 = 65536;
const SCHEMA: &str = include_str!("../../../reference/schema.sql");
pub const SAMPLE: &[u8] = b"Hello from Rust-FSKit!\n";

fn sql<T>(r: rusqlite::Result<T>) -> Result<T> {
    use rusqlite::ErrorCode::*;
    r.map_err(|e| match e.sqlite_error_code() {
        Some(DiskFull) => Error::NoSpace,
        Some(DatabaseBusy | DatabaseLocked) => Error::Busy,
        Some(PermissionDenied | AuthorizationForStatementDenied) => Error::Denied,
        Some(ReadOnly) => Error::ReadOnly,
        _ => Error::Io,
    })
}

/// Explicit fixture creation. Refuse even an empty pre-existing directory.
pub fn create_demo(path: &Path) -> Result<()> {
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                Error::Busy
            } else {
                Error::Io
            }
        })?;
    // Resolve platform aliases such as /var through the newly opened directory.
    let dir = openat(fs::CWD, path, OFlags::DIRECTORY)?;
    dir.try_lock().map_err(|_| Error::Busy)?;
    let db_path = database_path(&dir)?;
    let _file = fs::openat(
        &dir,
        DATABASE,
        OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|_| Error::Io)?;
    let mut db = sql(Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ))?;
    sql(db.execute_batch("PRAGMA fullfsync=ON;"))?;
    sql(db.execute_batch(SCHEMA))?;
    let tx = sql(db.transaction())?;
    sql(tx.execute(
        "INSERT INTO nodes(kind,mode,size) VALUES('file',384,?)",
        [SAMPLE.len()],
    ))?;
    let id = tx.last_insert_rowid();
    sql(tx.execute(
        "INSERT INTO entries VALUES(1,?1,?1,?2)",
        params![b"hello.txt".as_slice(), id],
    ))?;
    sql(tx.execute("INSERT INTO chunks VALUES(?,0,?)", params![id, SAMPLE]))?;
    sql(tx.execute_batch(
        "UPDATE nodes SET rev=rev+1 WHERE id=1; UPDATE volume SET committed_seq=1;",
    ))?;
    sql(tx.commit())?;
    db.close().map_err(|_| Error::Io)
}

pub struct Reference {
    db: Connection,
    uuid: [u8; 16],
    _lock: File,
}

fn openat(dir: impl AsFd, name: impl rustix::path::Arg, flags: OFlags) -> Result<File> {
    fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | flags,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(|e| match e {
        rustix::io::Errno::NOENT => Error::NoEntry,
        rustix::io::Errno::NOTDIR => Error::NotDir,
        _ => Error::Denied,
    })
}

fn database_path(dir: &File) -> Result<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let path = fs::getpath(dir).map_err(|_| Error::Io)?;
        Ok(Path::new(OsStr::from_bytes(path.to_bytes())).join(DATABASE))
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        Ok(
            std::fs::read_link(format!("/proc/self/fd/{}", dir.as_raw_fd()))
                .map_err(|_| Error::Io)?
                .join(DATABASE),
        )
    }
}

impl Reference {
    pub fn open(dir: impl AsFd) -> Result<Self> {
        let lock = openat(dir, ".", OFlags::DIRECTORY)?;
        let owner = rustix::process::geteuid().as_raw();
        let m = lock.metadata().map_err(|_| Error::Io)?;
        if m.uid() != owner || m.mode() & 0o077 != 0 {
            return Err(Error::Denied);
        }
        lock.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => Error::Busy,
            _ => Error::Io,
        })?;
        let file = openat(&lock, DATABASE, OFlags::empty())?;
        let meta = file.metadata().map_err(|_| Error::Io)?;
        if !meta.is_file() || meta.uid() != owner || meta.nlink() != 1 || meta.mode() & 0o022 != 0 {
            return Err(Error::Denied);
        }
        // immutable ignores WAL. Never serve the older main file if recovery is needed.
        for suffix in ["-wal", "-journal", "-shm"] {
            match openat(&lock, format!("{DATABASE}{suffix}"), OFlags::empty()) {
                Err(Error::NoEntry) => (),
                Err(e) => return Err(e),
                Ok(_) => return Err(Error::Busy),
            }
        }
        let path = database_path(&lock)?;
        let check_path = || {
            let m = std::fs::symlink_metadata(&path).map_err(|_| Error::Io)?;
            if (meta.dev(), meta.ino()) != (m.dev(), m.ino()) {
                return Err(Error::Denied);
            }
            Ok(())
        };
        check_path()?;
        let mut uri = String::from("file:");
        for &b in path.as_os_str().as_encoded_bytes() {
            if b == b'/' || b.is_ascii_alphanumeric() {
                uri.push(b as char);
            } else {
                uri.push_str(&format!("%{b:02x}"));
            }
        }
        uri.push_str("?immutable=1");
        let db = sql(Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        ))?;
        check_path()?;
        sql(db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA cache_size=-8192;"))?;
        let uuid = validate(&db)?;
        Ok(Self {
            db,
            uuid,
            _lock: lock,
        })
    }
}

fn validate(db: &Connection) -> Result<[u8; 16]> {
    let version: i64 = sql(db.query_row("PRAGMA user_version", [], |r| r.get(0)))?;
    if version != 1 || rusqlite::version_number() < 3051003 {
        return Err(Error::Unsupported);
    }
    // Reject foreign schemas, including views masquerading as reference tables.
    let expected = sql(Connection::open_in_memory())?;
    sql(expected.execute_batch(SCHEMA))?;
    let schema = |conn: &Connection| -> Result<Vec<String>> {
        let mut s=sql(conn.prepare("SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY name"))?;
        sql(sql(s.query_map([], |r| r.get(0)))?.collect())
    };
    if schema(db)? != schema(&expected)? {
        return Err(Error::Unsupported);
    }
    let integrity: String = sql(db.query_row("PRAGMA integrity_check", [], |r| r.get(0)))?;
    if integrity != "ok"
        || sql(db.prepare("PRAGMA foreign_key_check"))?
            .exists([])
            .map_err(|_| Error::Io)?
    {
        return Err(Error::Io);
    }
    let uuid: [u8; 16] = sql(
        db.query_row("SELECT uuid FROM volume WHERE singleton=1", [], |r| {
            r.get(0)
        }),
    )?;
    // Every non-root has at most one incoming edge. UNION also terminates on corrupt graphs.
    let bad: bool = sql(db.query_row(
        "
        WITH RECURSIVE reachable(id) AS (
          SELECT id FROM nodes WHERE id=1 AND gen=1
          UNION SELECT child FROM entries JOIN reachable ON parent=reachable.id
        )
        SELECT NOT EXISTS(SELECT 1 FROM reachable)
        OR EXISTS(SELECT 1 FROM nodes WHERE id<1 OR (orphan=0 AND id NOT IN reachable))
        OR EXISTS(SELECT 1 FROM entries e JOIN nodes p ON p.id=e.parent JOIN nodes n ON n.id=e.child
                  WHERE p.kind!='dir' OR p.orphan OR n.orphan)
        OR EXISTS(SELECT 1 FROM chunks c JOIN nodes n ON n.id=c.node
                  WHERE n.kind!='file' OR length(data)>size OR idx>(size-length(data))/65536)",
        [],
        |r| r.get(0),
    ))?;
    if bad {
        return Err(Error::Io);
    }
    let mut stmt = sql(db.prepare("SELECT name_key,display FROM entries"))?;
    let mut rows = sql(stmt.query([]))?;
    while let Some(row) = sql(rows.next())? {
        let display: Vec<u8> = sql(row.get(1))?;
        if name_key(&display).map_err(|_| Error::Io)? != sql(row.get::<_, Vec<u8>>(0))? {
            return Err(Error::Io);
        }
    }
    Ok(uuid)
}

const SELECT: &str =
    "SELECT n.id,gen,size,rev,mode,kind,coalesce(parent,1),mtime_ns,ctime_ns,display
    FROM nodes n LEFT JOIN entries e ON n.id=e.child WHERE orphan=0 ";
fn stat_row(r: &Row<'_>) -> rusqlite::Result<Stat> {
    Ok(Stat {
        node: Node {
            id: r.get(0)?,
            generation: r.get(1)?,
        },
        size: r.get(2)?,
        version: r.get(3)?,
        mode: r.get(4)?,
        kind: if r.get::<_, String>(5)? == "file" {
            Kind::File
        } else {
            Kind::Directory
        },
        parent: r.get(6)?,
        mtime_ns: r.get(7)?,
        ctime_ns: r.get(8)?,
    })
}
fn entry(r: &Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        stat: stat_row(r)?,
        name: r.get(9)?,
    })
}
impl Snapshot for Reference {
    fn volume_id(&self) -> [u8; 16] {
        self.uuid
    }
    fn stat(&self, node: Node) -> Result<Stat> {
        sql(sql(self
            .db
            .prepare_cached(&format!("{SELECT} AND n.id=? AND gen=?")))?
        .query_row(params![node.id, node.generation], stat_row)
        .optional())?
        .ok_or(Error::Stale)
    }
    fn lookup(&self, parent: Node, key: &[u8]) -> Result<Entry> {
        sql(sql(self
            .db
            .prepare_cached(&format!("{SELECT} AND parent=? AND name_key=?")))?
        .query_row(params![parent.id, key], entry)
        .optional())?
        .ok_or(Error::NoEntry)
    }
    fn list(&self, parent: Node, cookie: u64, limit: usize) -> Result<Vec<Entry>> {
        let after: Vec<u8> = if cookie == 0 {
            Vec::new()
        } else {
            sql(self
                .db
                .query_row(
                    "SELECT name_key FROM entries WHERE parent=? AND child=?",
                    params![parent.id, cookie],
                    |r| r.get(0),
                )
                .optional())?
            .ok_or(Error::Stale)?
        };
        let mut stmt = sql(self.db.prepare_cached(&format!(
            "{SELECT} AND parent=? AND name_key>? ORDER BY name_key LIMIT ?"
        )))?;
        sql(sql(stmt.query_map(params![parent.id, after, limit], entry))?.collect())
    }
    fn read_exact(&self, node: Node, offset: u64, bytes: &mut [u8]) -> Result<()> {
        let end = offset
            .checked_add(bytes.len() as u64)
            .ok_or(Error::TooLarge)?;
        if end == offset {
            return Ok(());
        }
        bytes.fill(0);
        let mut stmt = sql(self
            .db
            .prepare_cached("SELECT idx,data FROM chunks WHERE node=? AND idx BETWEEN ? AND ?"))?;
        let mut rows = sql(stmt.query(params![node.id, offset / CHUNK, (end - 1) / CHUNK]))?;
        while let Some(r) = sql(rows.next())? {
            let base = sql(r.get::<_, u64>(0))? * CHUNK;
            let data = sql(r.get_ref(1))?.as_blob().map_err(|_| Error::Io)?;
            let start = offset.max(base);
            let stop = end.min(base + data.len() as u64);
            if start < stop {
                bytes[(start - offset) as usize..(stop - offset) as usize]
                    .copy_from_slice(&data[(start - base) as usize..(stop - base) as usize]);
            }
        }
        Ok(())
    }
    fn barrier(&self) -> Result<u64> {
        sql(self
            .db
            .query_row("SELECT committed_seq FROM volume", [], |r| r.get(0)))
    }
}
