//! Owner-private reference volumes with a versioned SQLite format.
#![forbid(unsafe_code)]
mod compare;
mod editor;
mod export;
mod operation;
mod xattr;
pub use compare::{compare, compare_at, compare_at_controlled};
pub use editor::{AttributeChanges, EditError, Editor, FileAccess, FileHandle, TimeUpdate};
pub use operation::OperationControl;
pub use xattr::{XATTR_LIMIT, XattrChange, XattrNamespace};

use fs_core::{Entry, Error, Kind, Node, ROOT, Result, Snapshot, Stat, name_key};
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
const ORDERED_CHUNKS: &str = "SELECT idx,data FROM chunks WHERE node=? ORDER BY idx";
const MIGRATE_V2: &str = include_str!("../../../reference/migrate_v2.sql");
const SCHEMA: &str = include_str!("../../../reference/schema.sql");
pub const SAMPLE: &[u8] = b"Hello from Rust-FSKit!\n";

fn sql<T>(r: rusqlite::Result<T>) -> Result<T> {
    use rusqlite::ErrorCode::*;
    r.map_err(|e| match e.sqlite_error_code() {
        Some(DiskFull) => Error::NoSpace,
        Some(DatabaseBusy | DatabaseLocked) => Error::Busy,
        Some(PermissionDenied | AuthorizationForStatementDenied) => Error::Denied,
        Some(ReadOnly) => Error::ReadOnly,
        Some(OperationInterrupted) => Error::Cancelled,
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
    let dir = VolumeLock::acquire(dir)?;
    let db_path = database_path(&dir.0)?;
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
    upgrade(&mut db)?;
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
    version: i64,
    _lock: VolumeLock,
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

struct VolumeLock(File);

impl VolumeLock {
    fn acquire(dir: File) -> Result<Self> {
        dir.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => Error::Busy,
            _ => Error::Io,
        })?;
        Ok(Self(dir))
    }
}

impl AsFd for VolumeLock {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl Drop for VolumeLock {
    fn drop(&mut self) {
        // A concurrent child may briefly inherit the open description before
        // exec closes CLOEXEC descriptors. Release the lock explicitly.
        let _ = self.0.unlock();
    }
}

struct Storage {
    lock: VolumeLock,
    file: File,
    path: std::path::PathBuf,
}

impl Storage {
    fn open(dir: impl AsFd) -> Result<Self> {
        let lock = openat(dir, ".", OFlags::DIRECTORY)?;
        let owner = rustix::process::geteuid().as_raw();
        let m = lock.metadata().map_err(|_| Error::Io)?;
        if m.uid() != owner || m.mode() & 0o077 != 0 {
            return Err(Error::Denied);
        }
        let lock = VolumeLock::acquire(lock)?;
        let file = openat(&lock, DATABASE, OFlags::empty())?;
        let meta = file.metadata().map_err(|_| Error::Io)?;
        if !meta.is_file() || meta.uid() != owner || meta.nlink() != 1 || meta.mode() & 0o022 != 0 {
            return Err(Error::Denied);
        }
        let path = database_path(&lock.0)?;
        let storage = Self { lock, file, path };
        storage.verify_path()?;
        Ok(storage)
    }

    fn verify_path(&self) -> Result<()> {
        let expected = self.file.metadata().map_err(|_| Error::Io)?;
        let actual = std::fs::symlink_metadata(&self.path).map_err(|_| Error::Io)?;
        if (expected.dev(), expected.ino()) != (actual.dev(), actual.ino()) {
            return Err(Error::Denied);
        }
        Ok(())
    }

    fn has_sidecar(&self, suffix: &str) -> Result<bool> {
        let file = match openat(&self.lock, format!("{DATABASE}{suffix}"), OFlags::empty()) {
            Err(Error::NoEntry) => return Ok(false),
            Err(e) => return Err(e),
            Ok(file) => file,
        };
        let meta = file.metadata().map_err(|_| Error::Io)?;
        if !meta.is_file()
            || meta.uid() != rustix::process::geteuid().as_raw()
            || meta.nlink() != 1
            || meta.mode() & 0o022 != 0
        {
            return Err(Error::Denied);
        }
        Ok(true)
    }
}

impl Reference {
    fn directory_at(&self, path: &[u8], control: &OperationControl) -> Result<Stat> {
        control.check()?;
        let mut stat = self.stat(ROOT)?;
        if path != b"." {
            for name in path.split(|&byte| byte == b'/') {
                control.check()?;
                if stat.kind != Kind::Directory {
                    return Err(Error::NotDir);
                }
                if stat.mode & 0o100 == 0 {
                    return Err(Error::Denied);
                }
                stat = self.lookup(stat.node, &name_key(name)?)?.stat;
            }
        }
        if stat.kind != Kind::Directory {
            return Err(Error::NotDir);
        }
        Ok(stat)
    }

    pub fn get_xattr(&self, node: Node, namespace: XattrNamespace, name: &[u8]) -> Result<Vec<u8>> {
        xattr::get(&self.db, node, namespace, name, false)
    }

    pub fn list_xattrs(&self, node: Node, namespace: XattrNamespace) -> Result<Vec<u8>> {
        xattr::list(&self.db, node, namespace, false)
    }

    pub fn list_xattrs_checked(
        &self,
        node: Node,
        namespace: XattrNamespace,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Vec<u8>> {
        xattr::list_checked(&self.db, node, namespace, false, check)
    }

    pub fn space(&self) -> Result<fs::StatVfs> {
        fs::fstatvfs(&self._lock).map_err(|_| Error::Io)
    }

    pub fn open(dir: impl AsFd) -> Result<Self> {
        Self::open_controlled(dir, &OperationControl::default())
    }

    pub fn open_controlled(dir: impl AsFd, control: &OperationControl) -> Result<Self> {
        control.check()?;
        let storage = Storage::open(dir)?;
        // immutable ignores WAL. Never serve the older main file if recovery is needed.
        for suffix in ["-wal", "-journal", "-shm"] {
            if storage.has_sidecar(suffix)? {
                return Err(Error::Busy);
            }
        }
        let mut db = immutable_connection(&storage)?;
        let (uuid, version) = validate_with_control(&mut db, control)?;
        install_view(&db, version)?;
        sql(db.execute_batch("PRAGMA query_only=ON;"))?;
        Ok(Self {
            db,
            uuid,
            version,
            _lock: storage.lock,
        })
    }
}

/// Identify the checkpointed format without creating or replaying sidecars.
/// The volume ID is immutable after explicit initialization.
pub fn probe(dir: impl AsFd) -> Result<[u8; 16]> {
    let storage = Storage::open(dir)?;
    let db = immutable_connection(&storage)?;
    validate_schema(&db)?;
    volume_uuid(&db)
}

fn immutable_connection(storage: &Storage) -> Result<Connection> {
    let mut uri = String::from("file:");
    for &b in storage.path.as_os_str().as_encoded_bytes() {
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
    storage.verify_path()?;
    sql(db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA cache_size=-8192;",
    ))?;
    Ok(db)
}

fn validate_schema(db: &Connection) -> Result<i64> {
    let version: i64 = sql(db.query_row("PRAGMA user_version", [], |r| r.get(0)))?;
    if !matches!(version, 1 | 2) || rusqlite::version_number() < 3051003 {
        return Err(Error::Unsupported);
    }
    // Reject foreign schemas, including views masquerading as reference tables.
    let expected = sql(Connection::open_in_memory())?;
    sql(expected.execute_batch(SCHEMA))?;
    if version == 2 {
        sql(expected.execute_batch(MIGRATE_V2))?;
    }
    let schema = |conn: &Connection| -> Result<Vec<String>> {
        let mut s=sql(conn.prepare("SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL AND name NOT GLOB 'sqlite_*' ORDER BY name"))?;
        sql(sql(s.query_map([], |r| r.get(0)))?.collect())
    };
    if schema(db)? != schema(&expected)? {
        return Err(Error::Unsupported);
    }
    Ok(version)
}

fn upgrade(db: &mut Connection) -> Result<()> {
    let tx = sql(db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate))?;
    sql(tx.execute_batch(MIGRATE_V2))?;
    sql(tx.commit())
}

fn install_view(db: &Connection, version: i64) -> Result<()> {
    // TEMP keeps legacy read-only volumes unchanged and lets readers use one query shape.
    let query = if version == 1 {
        "CREATE TEMP VIEW node_metadata AS SELECT nodes.*, mtime_ns AS atime_ns FROM main.nodes;"
    } else {
        "CREATE TEMP VIEW node_metadata AS SELECT * FROM main.nodes;"
    };
    sql(db.execute_batch(query))
}

fn volume_uuid(db: &Connection) -> Result<[u8; 16]> {
    sql(
        db.query_row("SELECT uuid FROM volume WHERE singleton=1", [], |r| {
            r.get(0)
        }),
    )
}

fn validate_with_control(
    db: &mut Connection,
    control: &OperationControl,
) -> Result<([u8; 16], i64)> {
    if !control.enabled() {
        return validate(db);
    }
    control.check()?;
    let progress = control.clone();
    sql(db.progress_handler(1024, Some(move || progress.check().is_err())))?;
    let result = validate(db);
    // Never let an expired deadline interrupt rollback or checkpoint cleanup.
    sql(db.progress_handler(0, None::<fn() -> bool>))?;
    let validated = result?;
    control.check()?;
    Ok(validated)
}

fn validate(db: &Connection) -> Result<([u8; 16], i64)> {
    let version = validate_schema(db)?;
    let integrity: String = sql(db.query_row("PRAGMA integrity_check", [], |r| r.get(0)))?;
    if integrity != "ok" || sql(sql(db.prepare("PRAGMA foreign_key_check"))?.exists([]))? {
        return Err(Error::Io);
    }
    let uuid = volume_uuid(db)?;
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
    Ok((uuid, version))
}

macro_rules! stat_select {
    () => {
        "SELECT n.id,gen,size,rev,mode,kind,CASE WHEN orphan=1 THEN 0 ELSE coalesce(parent,1) END,mtime_ns,ctime_ns,display,atime_ns
        FROM temp.node_metadata n LEFT JOIN entries e ON n.id=e.child"
    };
}
const STAT_SELECT: &str = stat_select!();
const SELECT: &str = concat!(stat_select!(), " WHERE orphan=0 ");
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
        atime_ns: r.get(10)?,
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
        node_stat(&self.db, node, false)
    }
    fn lookup(&self, parent: Node, key: &[u8]) -> Result<Entry> {
        lookup_entry(&self.db, parent, key)
    }
    fn list(&self, parent: Node, cookie: u64, limit: usize) -> Result<Vec<Entry>> {
        list_entries(&self.db, parent, cookie, limit)
    }
    fn list_linux(&self, parent: Node, after: u64, limit: usize) -> Result<Vec<Entry>> {
        if self.version == 1 {
            // Legacy read-only directories are immutable, so their name cursor is stable.
            list_entries(&self.db, parent, after, limit)
        } else {
            list_by_id(&self.db, parent, after, limit)
        }
    }

    fn read_exact(&self, node: Node, offset: u64, bytes: &mut [u8]) -> Result<()> {
        self.read_exact_checked(node, offset, bytes, &|| Ok(()))
    }
    fn read_exact_checked(
        &self,
        node: Node,
        offset: u64,
        bytes: &mut [u8],
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        read_chunks(&self.db, node, offset, bytes, check)
    }
    fn barrier(&self) -> Result<u64> {
        sql(self
            .db
            .query_row("SELECT committed_seq FROM volume", [], |r| r.get(0)))
    }
}
fn lookup_entry(db: &Connection, parent: Node, key: &[u8]) -> Result<Entry> {
    sql(
        sql(db.prepare_cached(&format!("{SELECT} AND parent=? AND name_key=?")))?
            .query_row(params![parent.id, key], entry)
            .optional(),
    )?
    .ok_or(Error::NoEntry)
}
fn list_entries(db: &Connection, parent: Node, cookie: u64, limit: usize) -> Result<Vec<Entry>> {
    let after: Vec<u8> = if cookie == 0 {
        Vec::new()
    } else {
        sql(db
            .query_row(
                "SELECT name_key FROM entries WHERE parent=? AND child=?",
                params![parent.id, cookie],
                |r| r.get(0),
            )
            .optional())?
        .ok_or(Error::Stale)?
    };
    let mut stmt = sql(db.prepare_cached(&format!(
        "{SELECT} AND parent=? AND name_key>? ORDER BY name_key LIMIT ?"
    )))?;
    sql(sql(stmt.query_map(params![parent.id, after, limit], entry))?.collect())
}

fn list_by_id(db: &Connection, parent: Node, after: u64, limit: usize) -> Result<Vec<Entry>> {
    // Anchor on a monotonically allocated inode ID, even if that inode is deleted.
    // The parent/child index drives the range scan. The view expands to a PK lookup.
    let mut query = sql(db.prepare_cached(
        "SELECT n.id,gen,size,rev,mode,kind,e.parent,mtime_ns,ctime_ns,display,atime_ns
         FROM entries e INDEXED BY entries_parent_child
         CROSS JOIN temp.node_metadata n ON n.id=e.child
         WHERE e.parent=?1 AND e.child>?2 AND n.orphan=0 ORDER BY e.child LIMIT ?3",
    ))?;
    sql(sql(query.query_map(params![parent.id, after, limit], entry))?.collect())
}

fn read_chunks(
    db: &Connection,
    node: Node,
    offset: u64,
    bytes: &mut [u8],
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    check()?;
    let end = offset
        .checked_add(bytes.len() as u64)
        .ok_or(Error::TooLarge)?;
    if end == offset {
        return Ok(());
    }
    bytes.fill(0);
    let mut stmt =
        sql(db.prepare_cached("SELECT idx,data FROM chunks WHERE node=? AND idx BETWEEN ? AND ?"))?;
    let mut rows = sql(stmt.query(params![node.id, offset / CHUNK, (end - 1) / CHUNK]))?;
    while let Some(r) = sql(rows.next())? {
        check()?;
        let base = sql(r.get::<_, u64>(0))? * CHUNK;
        let data = sql(r.get_ref(1))?.as_blob().map_err(|_| Error::Io)?;
        let start = offset.max(base);
        let stop = end.min(base + data.len() as u64);
        if start < stop {
            bytes[(start - offset) as usize..(stop - offset) as usize]
                .copy_from_slice(&data[(start - base) as usize..(stop - base) as usize]);
        }
    }
    check()
}

fn node_stat(db: &Connection, node: Node, include_unlinked: bool) -> Result<Stat> {
    if node.id == 0
        || node.id > i64::MAX as u64
        || node.generation == 0
        || node.generation > i64::MAX as u64
    {
        return Err(Error::Stale);
    }
    let base = if include_unlinked {
        STAT_SELECT
    } else {
        SELECT
    };
    let predicate = if include_unlinked { "WHERE" } else { "AND" };
    let mut stmt = sql(db.prepare_cached(&format!("{base} {predicate} n.id=? AND gen=?")))?;
    sql(stmt
        .query_row(params![node.id, node.generation], stat_row)
        .optional())?
    .ok_or(Error::Stale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_lock_releases_while_a_duplicate_descriptor_is_alive() {
        let tmp = tempfile::tempdir().unwrap();
        let lock = VolumeLock::acquire(File::open(tmp.path()).unwrap()).unwrap();
        // A child can temporarily inherit the open file description at spawn.
        let duplicate = lock.0.try_clone().unwrap();
        assert!(matches!(
            VolumeLock::acquire(File::open(tmp.path()).unwrap()),
            Err(Error::Busy)
        ));
        drop(lock);
        let lock = VolumeLock::acquire(File::open(tmp.path()).unwrap()).unwrap();
        assert!(duplicate.metadata().unwrap().is_dir());
        drop(lock);
    }
}
