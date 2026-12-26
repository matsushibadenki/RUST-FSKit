use super::{CHUNK, ORDERED_CHUNKS, OperationControl, Reference, openat, sql, xattr};
use fs_core::{Entry, Error, Kind, PAGE, Result, Snapshot, Stat};
use rustix::fs::{self, AtFlags, OFlags, RenameFlags, Timespec, Timestamps};
use std::{
    fs::{self as host, DirBuilder, File, OpenOptions, Permissions},
    io,
    os::fd::AsFd,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    vec,
};

struct Directory {
    path: PathBuf,
    stat: Stat,
    cookie: u64,
    entries: vec::IntoIter<Entry>,
}

impl Directory {
    fn create(path: PathBuf, stat: Stat) -> Result<Self> {
        if stat.mode & 0o500 != 0o500 {
            return Err(Error::Denied);
        }
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(host_error)?;
        host::set_permissions(&path, Permissions::from_mode(0o700)).map_err(host_error)?;
        Ok(Self {
            path,
            stat,
            cookie: 0,
            entries: Vec::new().into_iter(),
        })
    }

    fn next(&mut self, volume: &Reference) -> Result<Option<Entry>> {
        if self.entries.len() == 0 {
            self.entries = volume.list(self.stat.node, self.cookie, PAGE)?.into_iter();
        }
        Ok(self
            .entries
            .next()
            .inspect(|entry| self.cookie = entry.stat.node.id))
    }
}

impl Reference {
    /// Export a checkpointed directory into a new host directory.
    pub fn export_tree(&self, source: &[u8], destination: &Path) -> Result<()> {
        self.export_tree_controlled(source, destination, &OperationControl::default())
    }

    pub fn export_tree_controlled(
        &self,
        source: &[u8],
        destination: &Path,
        control: &OperationControl,
    ) -> Result<()> {
        let root = self.directory_at(source, control)?;
        let name = destination.file_name().ok_or(Error::Invalid)?;
        let parent_path = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent_path = host::canonicalize(parent_path).map_err(host_error)?;
        let parent = openat(fs::CWD, &parent_path, OFlags::DIRECTORY)?;
        match fs::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => return Err(Error::Exists),
            Err(rustix::io::Errno::NOENT) => (),
            Err(error) => return Err(host_error(error.into())),
        }

        let staging = tempfile::Builder::new()
            .prefix(".rustfs-export-")
            .tempdir_in(&parent_path)
            .map_err(host_error)?;
        let stage_name = staging.path().file_name().ok_or(Error::Io)?;
        let stage = openat(&parent, stage_name, OFlags::DIRECTORY)?;
        let tree = staging.path().join("tree");
        let outcome = self.write_tree(&tree, root, control).and_then(|()| {
            control.check()?;
            fs::renameat_with(&stage, "tree", &parent, name, RenameFlags::NOREPLACE)
                .map_err(|error| host_error(error.into()))
        });
        if outcome.is_err() {
            restore_directory_access(&tree);
            staging.close().map_err(host_error)?;
        }
        outcome
    }

    fn write_tree(&self, path: &Path, root: Stat, control: &OperationControl) -> Result<()> {
        control.check()?;
        let mut pending = vec![Directory::create(path.to_owned(), root)?];
        while let Some(directory) = pending.last_mut() {
            control.check()?;
            let Some(entry) = directory.next(self)? else {
                let fd = openat(fs::CWD, &directory.path, OFlags::DIRECTORY)?;
                xattr::export_to_host(self, directory.stat.node, fd.as_fd(), control)?;
                set_metadata(&fd, directory.stat)?;
                pending.pop();
                continue;
            };
            let path = directory
                .path
                .join(std::ffi::OsStr::from_bytes(&entry.name));
            match entry.stat.kind {
                Kind::Directory => pending.push(Directory::create(path, entry.stat)?),
                Kind::File => self.write_file(&path, entry.stat, control)?,
            }
        }
        Ok(())
    }

    fn write_file(&self, path: &Path, stat: Stat, control: &OperationControl) -> Result<()> {
        if stat.mode & 0o400 == 0 {
            return Err(Error::Denied);
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(host_error)?;
        let mut query = sql(self.db.prepare_cached(ORDERED_CHUNKS))?;
        let mut rows = sql(query.query([stat.node.id]))?;
        while let Some(row) = sql(rows.next())? {
            control.check()?;
            let index = sql(row.get::<_, u64>(0))?;
            let bytes = sql(row.get_ref(1))?.as_blob().map_err(|_| Error::Io)?;
            if let Some(first) = bytes.iter().position(|&byte| byte != 0) {
                let end = bytes.len() - bytes.iter().rev().take_while(|&&byte| byte == 0).count();
                file.write_all_at(&bytes[first..end], index * CHUNK + first as u64)
                    .map_err(host_error)?;
            }
        }
        file.set_len(stat.size).map_err(host_error)?;
        xattr::export_to_host(self, stat.node, file.as_fd(), control)?;
        set_metadata(&file, stat)
    }
}

fn set_metadata(file: &File, stat: Stat) -> Result<()> {
    const NANOS: i64 = 1_000_000_000;
    let timespec = |nanos: i64| Timespec {
        tv_sec: nanos.div_euclid(NANOS),
        tv_nsec: nanos.rem_euclid(NANOS) as _,
    };
    file.set_permissions(Permissions::from_mode(stat.mode))
        .map_err(host_error)?;
    fs::futimens(
        file,
        &Timestamps {
            last_access: timespec(stat.atime_ns),
            last_modification: timespec(stat.mtime_ns),
        },
    )
    .map_err(|error| host_error(error.into()))?;
    let actual = file.metadata().map_err(host_error)?;
    let atime = (actual.atime(), actual.atime_nsec());
    let mtime = (actual.mtime(), actual.mtime_nsec());
    if actual.mode() & 0o777 != stat.mode
        || atime
            != (
                stat.atime_ns.div_euclid(NANOS),
                stat.atime_ns.rem_euclid(NANOS),
            )
        || mtime
            != (
                stat.mtime_ns.div_euclid(NANOS),
                stat.mtime_ns.rem_euclid(NANOS),
            )
    {
        return Err(Error::Unsupported);
    }
    Ok(())
}

// Already completed directories may have a read-only mode. Make them
// removable inside the private staging tree before TempDir cleans it up.
fn restore_directory_access(root: &Path) {
    let mut pending = vec![root.to_owned()];
    while let Some(path) = pending.pop() {
        if host::set_permissions(&path, Permissions::from_mode(0o700)).is_ok()
            && let Ok(entries) = host::read_dir(&path)
        {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    pending.push(entry.path());
                }
            }
        }
    }
}

fn host_error(error: io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::AlreadyExists => Error::Exists,
        io::ErrorKind::PermissionDenied => Error::Denied,
        io::ErrorKind::NotFound => Error::NoEntry,
        io::ErrorKind::NotADirectory => Error::NotDir,
        io::ErrorKind::StorageFull => Error::NoSpace,
        io::ErrorKind::Unsupported => Error::Unsupported,
        _ => Error::Io,
    }
}
