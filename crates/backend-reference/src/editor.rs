//! Exclusive reference-volume edits and open files.
use super::{
    CHUNK, OperationControl, SELECT, Storage, install_view, list_by_id, list_entries, lookup_entry,
    node_stat, read_chunks, sql, stat_row, upgrade, validate_with_control,
};
use fs_core::{Entry, Error, Kind, MAX_IO, Node, ROOT, Snapshot, Stat, name_key};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, config::DbConfig,
    params,
};
use std::{
    collections::HashMap,
    io::Read,
    os::fd::AsFd,
    os::unix::fs::FileExt,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

mod import;

#[derive(Debug, PartialEq, Eq)]
pub enum EditError {
    Volume(Error),
    Exists,
    NotEmpty,
    Input,
}
impl From<Error> for EditError {
    fn from(error: Error) -> Self {
        Self::Volume(error)
    }
}
type Result<T> = std::result::Result<T, EditError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileAccess {
    Read,
    Write,
    ReadWrite,
}

impl FileAccess {
    fn mode(self) -> u32 {
        match self {
            Self::Read => 0o400,
            Self::Write => 0o200,
            Self::ReadWrite => 0o600,
        }
    }
}

/// Opaque open instance. Its token is scoped to the originating editor.
#[derive(Debug)]
pub struct FileHandle {
    identity: Arc<()>,
    id: u64,
}

impl FileHandle {
    pub fn id(&self) -> u64 {
        self.id
    }
}

#[derive(Clone, Copy)]
struct OpenFile {
    node: Node,
    access: FileAccess,
}

#[derive(Clone, Copy)]
pub enum TimeUpdate {
    Now,
    Exact(i64),
}

#[derive(Default)]
pub struct AttributeChanges {
    pub size: Option<u64>,
    pub mode: Option<u32>,
    pub atime: Option<TimeUpdate>,
    pub mtime: Option<TimeUpdate>,
}

pub struct Editor {
    db: Connection,
    storage: Storage,
    stopped: bool,
    uuid: [u8; 16],
    identity: Arc<()>,
    next_handle: u64,
    handles: HashMap<u64, OpenFile>,
    open_counts: HashMap<Node, usize>,
}

impl Editor {
    pub fn get_xattr(
        &self,
        node: Node,
        namespace: super::XattrNamespace,
        name: &[u8],
    ) -> fs_core::Result<Vec<u8>> {
        if self.stopped {
            return Err(Error::Io);
        }
        self.storage.verify_path()?;
        super::xattr::get(&self.db, node, namespace, name, true)
    }

    pub fn list_xattrs(
        &self,
        node: Node,
        namespace: super::XattrNamespace,
    ) -> fs_core::Result<Vec<u8>> {
        self.list_xattrs_checked(node, namespace, &|| Ok(()))
    }

    pub fn list_xattrs_checked(
        &self,
        node: Node,
        namespace: super::XattrNamespace,
        check: &dyn Fn() -> fs_core::Result<()>,
    ) -> fs_core::Result<Vec<u8>> {
        if self.stopped {
            return Err(Error::Io);
        }
        self.storage.verify_path()?;
        super::xattr::list_checked(&self.db, node, namespace, true, check)
    }

    pub fn change_xattr(
        &mut self,
        node: Node,
        namespace: super::XattrNamespace,
        name: &[u8],
        change: super::XattrChange<'_>,
    ) -> Result<()> {
        self.edit(|db, _| {
            super::xattr::apply(db, node, namespace, name, change)?;
            sql(db.execute(
                "UPDATE nodes SET rev=rev+1,ctime_ns=? WHERE id=?",
                params![now()?, node.id],
            ))?;
            Ok(true)
        })
    }

    pub fn space(&self) -> fs_core::Result<rustix::fs::StatVfs> {
        rustix::fs::fstatvfs(&self.storage.lock).map_err(|_| Error::Io)
    }

    pub fn open(dir: impl AsFd) -> Result<Self> {
        Self::open_controlled(dir, &OperationControl::default())
    }

    pub fn open_controlled(dir: impl AsFd, control: &OperationControl) -> Result<Self> {
        control.check()?;
        let storage = Storage::open(dir)?;
        // Identify the format before letting SQLite create recovery sidecars.
        let mut header = [0; 64];
        storage
            .file
            .read_exact_at(&mut header, 0)
            .map_err(|_| Error::Io)?;
        if &header[..16] != b"SQLite format 3\0"
            || header[18..20] != [2, 2]
            || !matches!(
                u32::from_be_bytes(header[60..64].try_into().unwrap()),
                1 | 2
            )
        {
            return Err(Error::Unsupported.into());
        }
        if storage.has_sidecar("-journal")? {
            return Err(Error::Busy.into());
        }
        let had_wal = storage.has_sidecar("-wal")?;
        let had_shm = storage.has_sidecar("-shm")?;

        let mut db = sql(Connection::open_with_flags(
            &storage.path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        ))?;
        sql(db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true))?;
        storage.verify_path()?;
        sql(db.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;
            PRAGMA synchronous=FULL; PRAGMA fullfsync=ON; PRAGMA checkpoint_fullfsync=ON;
            PRAGMA wal_autocheckpoint=1024; PRAGMA cache_size=-8192;",
        ))?;
        let validated = validate_with_control(&mut db, control);
        if validated == Err(Error::Cancelled) && !had_wal && !had_shm {
            // Allow SQLite to remove any sidecars it created while opening a
            // checkpointed volume. A pending recovery WAL stays untouched.
            sql(db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false))?;
            db.close().map_err(|_| Error::Io)?;
            return Err(Error::Cancelled.into());
        }
        let (uuid, version) = validated?;
        if version == 1 {
            upgrade(&mut db)?;
        }
        install_view(&db, 2)?;
        // The exclusive lock proves there are no live handles from a prior process.
        sql(db.execute("DELETE FROM nodes WHERE orphan=1", []))?;
        Ok(Self {
            db,
            storage,
            stopped: false,
            uuid,
            identity: Arc::new(()),
            next_handle: 1,
            handles: HashMap::new(),
            open_counts: HashMap::new(),
        })
    }

    fn edit(
        &mut self,
        work: impl FnOnce(&Transaction<'_>, &HashMap<Node, usize>) -> Result<bool>,
    ) -> Result<()> {
        self.edit_controlled(&OperationControl::default(), work)
    }

    fn edit_controlled(
        &mut self,
        control: &OperationControl,
        work: impl FnOnce(&Transaction<'_>, &HashMap<Node, usize>) -> Result<bool>,
    ) -> Result<()> {
        if self.stopped {
            return Err(Error::Io.into());
        }
        control.check()?;
        self.storage.verify_path()?;
        let tx = sql(self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate))?;
        let result = work(&tx, &self.open_counts).and_then(|changed| {
            if changed {
                sql(tx.execute("UPDATE volume SET committed_seq=committed_seq+1", []))?;
            }
            control.check().map_err(EditError::from)
        });
        match result {
            Ok(()) => {
                if let Err(error) = sql(tx.commit()) {
                    self.stopped = true;
                    return Err(error.into());
                }
                Ok(())
            }
            Err(error) => {
                // SQLite can already have rolled back after SQLITE_FULL.
                if !tx.is_autocommit() && sql(tx.rollback()).is_err() {
                    self.stopped = true;
                    return Err(Error::Io.into());
                }
                Err(error)
            }
        }
    }

    /// Return the last durable commit while keeping open handles usable.
    /// Changes are serialized and SQLite syncs the WAL at each commit.
    pub fn barrier(&self) -> Result<u64> {
        if self.stopped {
            return Err(Error::Io.into());
        }
        self.storage.verify_path()?;
        Ok(sql(self.db.query_row(
            "SELECT committed_seq FROM volume",
            [],
            |r| r.get(0),
        ))?)
    }

    /// Merge committed changes into the main file so read-only clients can reopen.
    /// A failed checkpoint does not undo already committed operations.
    pub fn finish(mut self) -> Result<u64> {
        let seq = self.prepare_close()?;
        self.db.close().map_err(|_| Error::Io)?;
        Ok(seq)
    }

    pub fn prepare_close(&mut self) -> Result<u64> {
        let seq = self.barrier()?;
        // Consuming the exclusive session invalidates all its handles.
        sql(self.db.execute("DELETE FROM nodes WHERE orphan=1", []))?;
        let busy: i64 = sql(self
            .db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0)))?;
        if busy != 0 {
            return Err(Error::Busy.into());
        }
        sql(self
            .db
            .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false))?;
        Ok(seq)
    }

    /// Open a named file. The file stays available to this handle after rename
    /// or unlink until the final open instance is released. Call close_file when done.
    pub fn open_file(&mut self, path: &[u8], access: FileAccess) -> Result<FileHandle> {
        let file = target(&self.db, path, 0o100)?
            .existing
            .ok_or(Error::NoEntry)?;
        self.open_node(file.node, access)
    }

    /// Open a live node selected by an authorized adapter.
    pub fn open_node(&mut self, node: Node, access: FileAccess) -> Result<FileHandle> {
        self.open_node_with_lookup(node, access, false)
    }

    pub fn open_node_with_lookup(
        &mut self,
        node: Node,
        access: FileAccess,
        lookup_live: bool,
    ) -> Result<FileHandle> {
        if self.stopped {
            return Err(Error::Io.into());
        }
        self.storage.verify_path()?;
        let file = node_stat(&self.db, node, lookup_live)?;
        check_kind(file, Kind::File)?;
        if file.mode & access.mode() != access.mode() {
            return Err(Error::Denied.into());
        }
        let next = self.next_handle.checked_add(1).ok_or(Error::TooLarge)?;
        let count = self.open_counts.get(&node).copied().unwrap_or(0);
        let count = count.checked_add(1).ok_or(Error::TooLarge)?;
        Ok(self.record_open(node, access, next, count))
    }

    fn record_open(
        &mut self,
        node: Node,
        access: FileAccess,
        next: u64,
        count: usize,
    ) -> FileHandle {
        let id = self.next_handle;
        self.next_handle = next;
        self.open_counts.insert(node, count);
        self.handles.insert(id, OpenFile { node, access });
        FileHandle {
            identity: self.identity.clone(),
            id,
        }
    }

    fn opened(&self, handle: &FileHandle) -> Result<OpenFile> {
        if !Arc::ptr_eq(&handle.identity, &self.identity) {
            return Err(Error::Stale.into());
        }
        self.handles
            .get(&handle.id)
            .copied()
            .ok_or(Error::Stale.into())
    }

    pub fn read_file(&self, handle: &FileHandle, offset: u64, output: &mut [u8]) -> Result<usize> {
        self.read_file_checked(handle, offset, output, &|| Ok(()))
    }

    pub fn read_file_checked(
        &self,
        handle: &FileHandle,
        offset: u64,
        output: &mut [u8],
        check: &dyn Fn() -> fs_core::Result<()>,
    ) -> Result<usize> {
        check()?;
        if output.len() > MAX_IO {
            return Err(Error::TooLarge.into());
        }
        end_offset(offset, output.len())?;
        let opened = self.opened(handle)?;
        if self.stopped {
            return Err(Error::Io.into());
        }
        if opened.access == FileAccess::Write {
            return Err(Error::Denied.into());
        }
        self.storage.verify_path()?;
        let file = node_stat(&self.db, opened.node, true)?;
        let n = file.size.saturating_sub(offset).min(output.len() as u64) as usize;
        read_chunks(&self.db, opened.node, offset, &mut output[..n], check)?;
        Ok(n)
    }

    pub fn write_file(&mut self, handle: &FileHandle, offset: u64, input: &[u8]) -> Result<()> {
        let opened = self.opened(handle)?;
        if opened.access == FileAccess::Read {
            return Err(Error::Denied.into());
        }
        let end = checked_write(offset, input)?;
        self.edit(|db, _| write_range(db, node_stat(db, opened.node, true)?, offset, end, input))
    }

    pub fn truncate_file(&mut self, handle: &FileHandle, size: u64) -> Result<()> {
        self.set_file(
            handle,
            AttributeChanges {
                size: Some(size),
                ..AttributeChanges::default()
            },
        )
    }

    pub fn close_file(&mut self, handle: &FileHandle) -> Result<()> {
        self.close_file_with_lookup(handle, false)
    }

    pub fn close_file_with_lookup(&mut self, handle: &FileHandle, lookup_live: bool) -> Result<()> {
        let opened = self.opened(handle)?;
        let count = self.open_counts[&opened.node];
        if count == 1 {
            if !lookup_live {
                self.edit(|db, _| {
                    sql(db.execute(
                        "DELETE FROM nodes WHERE id=? AND gen=? AND orphan=1",
                        params![opened.node.id, opened.node.generation],
                    ))?;
                    // Reclaiming unreachable data does not change the namespace.
                    Ok(false)
                })?;
            }
            self.open_counts.remove(&opened.node);
        } else {
            self.open_counts.insert(opened.node, count - 1);
        }
        self.handles.remove(&handle.id);
        Ok(())
    }

    pub fn create_at(&mut self, parent: Node, name: &[u8], kind: Kind, mode: u32) -> Result<Entry> {
        let mut created = None;
        self.edit(|db, _| {
            let target = destination(db, parent, name)?;
            if target.existing.is_some() {
                return Err(EditError::Exists);
            }
            let (kind, mask) = match kind {
                Kind::File => ("file", 0o600),
                Kind::Directory => ("dir", 0o700),
            };
            let id = insert_node(db, kind, mode & mask)?;
            link(db, &target, id)?;
            touch(db, parent.id)?;
            created = Some(lookup_entry(db, parent, &target.key)?);
            Ok(true)
        })?;
        created.ok_or(Error::Io.into())
    }

    /// Create a regular file and grant access to the creating open instance.
    /// The stored mode applies to subsequent opens.
    pub fn create_open_at(
        &mut self,
        parent: Node,
        name: &[u8],
        mode: u32,
        access: FileAccess,
    ) -> Result<(Entry, FileHandle)> {
        let next = self.next_handle.checked_add(1).ok_or(Error::TooLarge)?;
        let entry = self.create_at(parent, name, Kind::File, mode)?;
        let handle = self.record_open(entry.stat.node, access, next, 1);
        Ok((entry, handle))
    }

    /// Detach the entry and defer reclamation until the adapter drops its refs.
    pub fn remove_at(
        &mut self,
        parent: Node,
        name: &[u8],
        kind: Kind,
        expected: Option<Node>,
    ) -> Result<Node> {
        let mut removed = None;
        self.edit(|db, _| {
            let target = destination(db, parent, name)?;
            let node = target.existing.ok_or(Error::NoEntry)?;
            check_expected(node, expected)?;
            check_kind(node, kind)?;
            detach_node(db, node, true)?;
            touch(db, parent.id)?;
            removed = Some(node.node);
            Ok(true)
        })?;
        removed.ok_or(Error::Io.into())
    }

    pub fn rename_at(
        &mut self,
        source: (Node, &[u8]),
        target: (Node, &[u8]),
        expected: Option<Node>,
        expected_target: Option<Node>,
        replace: bool,
    ) -> Result<Option<Node>> {
        let mut removed = None;
        self.edit(|db, _| {
            let src = destination(db, source.0, source.1)?;
            let dst = destination(db, target.0, target.1)?;
            let node = src.existing.ok_or(Error::NoEntry)?;
            check_expected(node, expected)?;
            if expected_target.is_some() && dst.existing.map(|entry| entry.node) != expected_target
            {
                return Err(Error::Stale.into());
            }
            removed = rename_targets(db, &src, &dst, node, replace, |_| true)?;
            #[cfg(feature = "mount-crash-injection")]
            pause_rename_for_crash_test("before-rename-commit");
            Ok(true)
        })?;
        #[cfg(feature = "mount-crash-injection")]
        pause_rename_for_crash_test("after-rename-commit");
        Ok(removed)
    }

    pub fn reclaim(&mut self, node: Node) -> Result<bool> {
        if self.open_counts.contains_key(&node) {
            return Ok(false);
        }
        self.edit(|db, _| {
            sql(db.execute(
                "DELETE FROM nodes WHERE id=? AND gen=? AND orphan=1",
                params![node.id, node.generation],
            ))?;
            Ok(false)
        })?;
        Ok(true)
    }

    /// For adapters with item-level (rather than per-descriptor) write authority.
    pub fn write_node(&mut self, node: Node, offset: u64, input: &[u8]) -> Result<()> {
        let end = checked_write(offset, input)?;
        self.edit(|db, _| {
            let file = node_stat(db, node, true)?;
            writable_file(file)?;
            write_range(db, file, offset, end, input)
        })
    }

    pub fn set_node(&mut self, node: Node, change: AttributeChanges) -> Result<()> {
        self.set_attributes(node, change, false)
    }

    /// Apply attributes through an open file, using its granted access for truncation.
    pub fn set_file(&mut self, handle: &FileHandle, change: AttributeChanges) -> Result<()> {
        let opened = self.opened(handle)?;
        if change.size.is_some() && opened.access == FileAccess::Read {
            return Err(Error::Denied.into());
        }
        self.set_attributes(opened.node, change, true)
    }

    fn set_attributes(
        &mut self,
        node: Node,
        change: AttributeChanges,
        via_open: bool,
    ) -> Result<()> {
        if let Some(n) = change.size {
            end_offset(n, 0)?;
        }
        self.edit(|db, _| {
            let stat = node_stat(db, node, true)?;
            let mut changed = false;
            if let Some(n) = change.size {
                if !via_open {
                    writable_file(stat)?;
                }
                changed = truncate_node(db, stat, n)?;
            }
            if change.mode.is_some() || change.atime.is_some() || change.mtime.is_some() {
                let mask = if stat.kind == Kind::Directory {
                    0o700
                } else {
                    0o600
                };
                let clock = now()?;
                let time = |value| match value {
                    TimeUpdate::Now => clock,
                    TimeUpdate::Exact(at) => at,
                };
                // Override truncate's implicit mtime only when explicitly requested.
                sql(db.execute(
                    "UPDATE nodes SET mode=coalesce(?1,mode),atime_ns=coalesce(?2,atime_ns),
                       mtime_ns=coalesce(?3,mtime_ns),rev=rev+1,ctime_ns=?4 WHERE id=?5",
                    params![
                        change.mode.map(|mode| mode & mask),
                        change.atime.map(time),
                        change.mtime.map(time),
                        clock,
                        node.id
                    ],
                ))?;
                changed = true;
            }
            Ok(changed)
        })
    }

    pub fn mkdir(&mut self, path: &[u8]) -> Result<()> {
        self.edit(|db, _| {
            let target = target(db, path, 0o300)?;
            if target.existing.is_some() {
                return Err(EditError::Exists);
            }
            let node = insert_node(db, "dir", 0o700)?;
            link(db, &target, node)?;
            touch(db, target.parent.node.id)?;
            Ok(true)
        })
    }

    /// Store the entire stream in one transaction. Replacing a file preserves
    /// its inode and extended attributes, so failure leaves the old file intact.
    pub fn put(&mut self, path: &[u8], mut input: impl Read) -> Result<()> {
        self.edit(|db, _| {
            let target = target(db, path, 0o100)?;
            let id = if let Some(existing) = target.existing {
                writable_file(existing)?;
                sql(db.execute("DELETE FROM chunks WHERE node=?", [existing.node.id]))?;
                existing.node.id
            } else {
                if target.parent.mode & 0o200 == 0 {
                    return Err(Error::Denied.into());
                }
                let id = insert_node(db, "file", 0o600)?;
                link(db, &target, id)?;
                touch(db, target.parent.node.id)?;
                id
            };
            let mut chunk = vec![0; CHUNK as usize];
            let mut size = 0u64;
            loop {
                let mut n = 0;
                while n < chunk.len() {
                    match input.read(&mut chunk[n..]) {
                        Ok(0) => break,
                        Ok(count) => n += count,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => return Err(EditError::Input),
                    }
                }
                if n == 0 {
                    break;
                }
                store_chunk(db, id, size / CHUNK, &chunk[..n])?;
                size = end_offset(size, n)?;
                if n < chunk.len() {
                    break;
                }
            }
            resize_node(db, id, size)?;
            Ok(true)
        })
    }

    pub fn write_at(&mut self, path: &[u8], offset: u64, input: &[u8]) -> Result<()> {
        let end = checked_write(offset, input)?;
        self.edit(|db, _| {
            let file = target(db, path, 0o100)?.existing.ok_or(Error::NoEntry)?;
            writable_file(file)?;
            write_range(db, file, offset, end, input)
        })
    }

    pub fn truncate(&mut self, path: &[u8], size: u64) -> Result<()> {
        end_offset(size, 0)?;
        self.edit(|db, _| {
            let file = target(db, path, 0o100)?.existing.ok_or(Error::NoEntry)?;
            writable_file(file)?;
            truncate_node(db, file, size)
        })
    }

    pub fn remove(&mut self, path: &[u8], kind: Kind) -> Result<()> {
        self.edit(|db, open| {
            let target = target(db, path, 0o300)?;
            let node = target.existing.ok_or(Error::NoEntry)?;
            check_kind(node, kind)?;
            detach_node(db, node, open.contains_key(&node.node))?;
            touch(db, target.parent.node.id)?;
            Ok(true)
        })
    }

    /// Rename within this volume. Replacement requires explicit opt-in.
    pub fn rename(&mut self, source: &[u8], destination: &[u8], replace: bool) -> Result<()> {
        self.edit(|db, open| {
            let src = target(db, source, 0o300)?;
            let dst = target(db, destination, 0o300)?;
            let node = src.existing.ok_or(Error::NoEntry)?;
            rename_targets(db, &src, &dst, node, replace, |key| open.contains_key(&key))?;
            Ok(true)
        })
    }
}

#[cfg(feature = "mount-crash-injection")]
fn pause_rename_for_crash_test(stage: &str) {
    if std::env::var("RUSTFSKIT_TEST_CRASH_STAGE").as_deref() == Ok(stage) {
        // The parent observes this marker and kills the FUSE server. Keep the
        // request in flight so no reply or cleanup can change the crash point.
        eprintln!("RUSTFSKIT_CRASH_READY {stage}");
        loop {
            std::thread::park();
        }
    }
}

fn rename_targets(
    db: &Connection,
    src: &Target<'_>,
    dst: &Target<'_>,
    node: Stat,
    replace: bool,
    retain: impl FnOnce(Node) -> bool,
) -> Result<Option<Node>> {
    if node.kind == Kind::Directory {
        let cycle: bool = sql(db.query_row(
            "WITH RECURSIVE ancestors(id) AS (
                    SELECT ?1 UNION ALL SELECT parent FROM entries JOIN ancestors ON child=id
                    ) SELECT EXISTS(SELECT 1 FROM ancestors WHERE id=?2)",
            params![dst.parent.node.id, node.node.id],
            |row| row.get(0),
        ))?;
        if cycle {
            return Err(Error::Invalid.into());
        }
    }
    let mut removed = None;
    if let Some(previous) = dst.existing.filter(|previous| previous.node != node.node) {
        if !replace {
            return Err(EditError::Exists);
        }
        check_kind(previous, node.kind)?;
        detach_node(db, previous, retain(previous.node))?;
        removed = Some(previous.node);
    }
    sql(db.execute(
        "UPDATE entries SET parent=?,name_key=?,display=? WHERE child=?",
        params![dst.parent.node.id, dst.key, dst.display, node.node.id],
    ))?;
    sql(db.execute(
        "UPDATE nodes SET rev=rev+1,ctime_ns=? WHERE id=?",
        params![now()?, node.node.id],
    ))?;
    touch(db, src.parent.node.id)?;
    if dst.parent.node != src.parent.node {
        touch(db, dst.parent.node.id)?;
    }
    Ok(removed)
}

fn check_expected(stat: Stat, expected: Option<Node>) -> Result<()> {
    if expected.is_some_and(|node| node != stat.node) {
        return Err(Error::Stale.into());
    }
    Ok(())
}

fn destination<'a>(db: &Connection, parent: Node, name: &'a [u8]) -> Result<Target<'a>> {
    let dir = node_stat(db, parent, false)?;
    check_kind(dir, Kind::Directory)?;
    if dir.mode & 0o300 != 0o300 {
        return Err(Error::Denied.into());
    }
    let key = name_key(name)?;
    let existing = match lookup_entry(db, parent, &key) {
        Ok(entry) => Some(entry.stat),
        Err(Error::NoEntry) => None,
        Err(error) => return Err(error.into()),
    };
    Ok(Target {
        parent: dir,
        key,
        display: name,
        existing,
    })
}

impl Snapshot for Editor {
    fn volume_id(&self) -> [u8; 16] {
        self.uuid
    }
    fn stat(&self, node: Node) -> fs_core::Result<Stat> {
        if self.stopped {
            return Err(Error::Io);
        }
        node_stat(&self.db, node, true)
    }
    fn lookup(&self, parent: Node, key: &[u8]) -> fs_core::Result<Entry> {
        lookup_entry(&self.db, parent, key)
    }
    fn list(&self, parent: Node, cookie: u64, limit: usize) -> fs_core::Result<Vec<Entry>> {
        list_entries(&self.db, parent, cookie, limit)
    }
    fn list_linux(&self, parent: Node, after: u64, limit: usize) -> fs_core::Result<Vec<Entry>> {
        list_by_id(&self.db, parent, after, limit)
    }

    fn read_exact(&self, node: Node, offset: u64, bytes: &mut [u8]) -> fs_core::Result<()> {
        self.read_exact_checked(node, offset, bytes, &|| Ok(()))
    }
    fn read_exact_checked(
        &self,
        node: Node,
        offset: u64,
        bytes: &mut [u8],
        check: &dyn Fn() -> fs_core::Result<()>,
    ) -> fs_core::Result<()> {
        self.storage.verify_path()?;
        read_chunks(&self.db, node, offset, bytes, check)
    }
    fn barrier(&self) -> fs_core::Result<u64> {
        self.barrier().map_err(|error| match error {
            EditError::Volume(e) => e,
            _ => Error::Io,
        })
    }
}

struct Target<'a> {
    parent: Stat,
    key: Vec<u8>,
    display: &'a [u8],
    existing: Option<Stat>,
}
fn target<'a>(db: &Connection, path: &'a [u8], final_mode: u32) -> Result<Target<'a>> {
    let mut parts = path.split(|&b| b == b'/').peekable();
    let mut dir = sql(db.query_row(&format!("{SELECT} AND n.id=?"), [ROOT.id], stat_row))?;
    while let Some(display) = parts.next() {
        check_kind(dir, Kind::Directory)?;
        let mode = if parts.peek().is_some() {
            0o100
        } else {
            final_mode
        };
        if dir.mode & mode != mode {
            return Err(Error::Denied.into());
        }
        let key = name_key(display)?;
        let existing = sql(sql(
            db.prepare_cached(&format!("{SELECT} AND parent=? AND name_key=?"))
        )?
        .query_row(params![dir.node.id, key], stat_row)
        .optional())?;
        if parts.peek().is_none() {
            return Ok(Target {
                parent: dir,
                key,
                display,
                existing,
            });
        }
        dir = existing.ok_or(Error::NoEntry)?;
    }
    Err(Error::Invalid.into())
}
fn check_kind(node: Stat, want: Kind) -> Result<()> {
    match (node.kind, want) {
        (Kind::Directory, Kind::File) => Err(Error::IsDir.into()),
        (Kind::File, Kind::Directory) => Err(Error::NotDir.into()),
        _ => Ok(()),
    }
}
fn writable_file(node: Stat) -> Result<()> {
    check_kind(node, Kind::File)?;
    if node.mode & 0o200 == 0 {
        return Err(Error::Denied.into());
    }
    Ok(())
}
fn end_offset(offset: u64, len: usize) -> Result<u64> {
    offset
        .checked_add(len as u64)
        .filter(|n| *n <= i64::MAX as u64)
        .ok_or(Error::TooLarge.into())
}
fn now() -> Result<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Io)?
        .as_nanos()
        .try_into()
        .map_err(|_| Error::Io.into())
}
fn insert_node(db: &Connection, kind: &str, mode: u32) -> Result<u64> {
    let mut insert = sql(db.prepare_cached(
        "INSERT INTO nodes(kind,mode,mtime_ns,ctime_ns,atime_ns) VALUES(?1,?2,?3,?3,?3)",
    ))?;
    sql(insert.execute(params![kind, mode, now()?]))?;
    db.last_insert_rowid()
        .try_into()
        .map_err(|_| Error::Io.into())
}
fn link(db: &Connection, target: &Target<'_>, id: u64) -> Result<()> {
    insert_entry(db, target.parent.node.id, &target.key, target.display, id)
}

fn insert_entry(db: &Connection, parent: u64, key: &[u8], display: &[u8], id: u64) -> Result<()> {
    let mut insert = sql(db.prepare_cached(
        "INSERT INTO entries VALUES(?,?,?,?) ON CONFLICT(parent,name_key) DO NOTHING",
    ))?;
    match sql(insert.execute(params![parent, key, display, id]))? {
        1 => Ok(()),
        _ => Err(EditError::Exists),
    }
}
fn detach_node(db: &Connection, node: Stat, keep_open: bool) -> Result<()> {
    let id = node.node.id;
    if node.kind == Kind::Directory
        && sql(db.prepare_cached("SELECT 1 FROM entries WHERE parent=?"))?
            .exists([id])
            .map_err(|_| Error::Io)?
    {
        return Err(EditError::NotEmpty);
    }
    sql(db.execute("DELETE FROM entries WHERE child=?", [id]))?;
    if keep_open {
        sql(db.execute(
            "UPDATE nodes SET orphan=1,rev=rev+1,ctime_ns=? WHERE id=?",
            params![now()?, id],
        ))?;
    } else {
        sql(db.execute("DELETE FROM nodes WHERE id=?", [id]))?;
    }
    Ok(())
}
fn touch(db: &Connection, id: u64) -> Result<()> {
    sql(db.execute(
        "UPDATE nodes SET rev=rev+1,mtime_ns=?1,ctime_ns=?1 WHERE id=?2",
        params![now()?, id],
    ))?;
    Ok(())
}
fn resize_node(db: &Connection, id: u64, size: u64) -> Result<()> {
    sql(db.execute(
        "UPDATE nodes SET size=?1,rev=rev+1,mtime_ns=?2,ctime_ns=?2 WHERE id=?3",
        params![size, now()?, id],
    ))?;
    Ok(())
}
fn store_chunk(db: &Connection, id: u64, index: u64, data: &[u8]) -> Result<()> {
    let mut insert = sql(db.prepare_cached(
        "INSERT INTO chunks VALUES(?,?,?) ON CONFLICT(node,idx) DO UPDATE SET data=excluded.data",
    ))?;
    sql(insert.execute(params![id, index, data]))?;
    Ok(())
}

fn checked_write(offset: u64, input: &[u8]) -> Result<u64> {
    if input.len() > MAX_IO {
        return Err(Error::TooLarge.into());
    }
    end_offset(offset, input.len())
}

fn write_range(db: &Connection, file: Stat, offset: u64, end: u64, input: &[u8]) -> Result<bool> {
    if input.is_empty() {
        return Ok(false);
    }
    let mut position = offset;
    let mut rest = input;
    while !rest.is_empty() {
        let index = position / CHUNK;
        let start = (position % CHUNK) as usize;
        let count = rest.len().min(CHUNK as usize - start);
        let mut chunk: Vec<u8> = sql(db
            .query_row(
                "SELECT data FROM chunks WHERE node=? AND idx=?",
                params![file.node.id, index],
                |row| row.get(0),
            )
            .optional())?
        .unwrap_or_default();
        if chunk.len() < start + count {
            chunk.resize(start + count, 0);
        }
        chunk[start..start + count].copy_from_slice(&rest[..count]);
        store_chunk(db, file.node.id, index, &chunk)?;
        rest = &rest[count..];
        position += count as u64;
    }
    resize_node(db, file.node.id, file.size.max(end))?;
    Ok(true)
}

fn truncate_node(db: &Connection, file: Stat, size: u64) -> Result<bool> {
    if size == file.size {
        return Ok(false);
    }
    if size < file.size {
        let (index, tail) = (size / CHUNK, size % CHUNK);
        sql(db.execute(
            "DELETE FROM chunks WHERE node=? AND idx>=?",
            params![file.node.id, index + u64::from(tail > 0)],
        ))?;
        if tail != 0 {
            sql(db.execute("UPDATE chunks SET data=substr(data,1,?1) WHERE node=?2 AND idx=?3 AND length(data)>?1",
                        params![tail, file.node.id, index]))?;
        }
    }
    resize_node(db, file.node.id, size)?;
    Ok(true)
}
