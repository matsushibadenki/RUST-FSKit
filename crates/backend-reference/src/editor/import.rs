use super::{
    CHUNK, EditError, Editor, Result, insert_entry, insert_node, link, sql, store_chunk, target,
    touch,
};
use crate::{OperationControl, openat, xattr};
use fs_core::{Error, name_key};
use rusqlite::{Connection, params};
use rustix::{
    fs::{self, AtFlags, Dir, FileType, OFlags, SeekFrom, Stat},
    io::Errno,
};
use std::{fs::File, os::fd::AsFd, os::unix::fs::FileExt};

struct Directory {
    entries: Dir,
    source: Stat,
    node: u64,
}

impl Editor {
    /// Copy a host directory to a new path in one edit transaction.
    pub fn import_tree(&mut self, source: impl AsFd, destination: &[u8]) -> Result<()> {
        self.import_tree_controlled(source, destination, &OperationControl::default())
    }

    pub fn import_tree_controlled(
        &mut self,
        source: impl AsFd,
        destination: &[u8],
        control: &OperationControl,
    ) -> Result<()> {
        control.check()?;
        let storage = fs::fstat(&self.storage.lock).map_err(|_| Error::Io)?;
        // Opening a directory stream can update atime before iteration begins.
        let root = fs::fstat(&source).map_err(|_| EditError::Input)?;
        if same_node(&root, &storage) {
            return Err(Error::Invalid.into());
        }
        let source = Dir::read_from(source).map_err(|_| Error::NotDir)?;

        self.edit_controlled(control, |db, _| {
            let target = target(db, destination, 0o300)?;
            if target.existing.is_some() {
                return Err(EditError::Exists);
            }
            let node = insert_node(db, "dir", permissions(&root))?;
            link(db, &target, node)?;
            copy_tree(
                db,
                &storage,
                Directory {
                    entries: source,
                    source: root,
                    node,
                },
                control,
            )?;
            touch(db, target.parent.node.id)?;
            Ok(true)
        })
    }
}

fn copy_tree(
    db: &Connection,
    storage: &Stat,
    root: Directory,
    control: &OperationControl,
) -> Result<()> {
    let mut pending = vec![root];
    let mut buffer = vec![0; CHUNK as usize];
    while let Some(dir) = pending.last_mut() {
        control.check()?;
        let Some(entry) = dir.entries.next() else {
            let fd = dir.entries.fd().map_err(|_| EditError::Input)?;
            xattr::import_from_host(db, dir.node, fd, control)?;
            verify_unchanged(&dir.source, &fs::fstat(fd).map_err(|_| EditError::Input)?)?;
            save_metadata(db, dir.node, 0, &dir.source)?;
            pending.pop();
            continue;
        };
        let entry = entry.map_err(|_| EditError::Input)?;
        let name = entry.file_name();
        let display = name.to_bytes();
        if matches!(display, b"." | b"..") {
            continue;
        }
        let key = name_key(display)?;
        let dir_fd = dir.entries.fd().map_err(|_| EditError::Input)?;
        let source =
            fs::statat(dir_fd, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| EditError::Input)?;
        let (kind, flags) = match FileType::from_raw_mode(source.st_mode) {
            FileType::Directory => ("dir", OFlags::DIRECTORY),
            FileType::RegularFile => ("file", OFlags::empty()),
            _ => return Err(Error::Unsupported.into()),
        };
        let file = openat(dir_fd, name, flags)?;
        verify_unchanged(&source, &fs::fstat(&file).map_err(|_| Error::Io)?)?;
        let node = insert_node(db, kind, permissions(&source))?;
        insert_entry(db, dir.node, &key, display, node)?;

        if flags.contains(OFlags::DIRECTORY) {
            if same_node(&source, storage)
                || pending.iter().any(|dir| same_node(&source, &dir.source))
            {
                return Err(Error::Invalid.into());
            }
            let entries = Dir::new(file).map_err(|_| EditError::Input)?;
            pending.push(Directory {
                entries,
                source,
                node,
            });
        } else {
            let size = u64::try_from(source.st_size).map_err(|_| Error::TooLarge)?;
            copy_file(db, node, &file, size, &mut buffer, control)?;
            xattr::import_from_host(db, node, file.as_fd(), control)?;
            verify_unchanged(&source, &fs::fstat(&file).map_err(|_| Error::Io)?)?;
            save_metadata(db, node, size, &source)?;
        }
    }
    Ok(())
}

fn copy_file(
    db: &Connection,
    node: u64,
    file: &File,
    size: u64,
    buffer: &mut [u8],
    control: &OperationControl,
) -> Result<()> {
    let mut offset = 0;
    let mut seek_data = true;
    while offset < size {
        control.check()?;
        if seek_data {
            match fs::seek(file, SeekFrom::Data(offset)) {
                // Read the whole chunk containing the next data range.
                Ok(data) if (offset..size).contains(&data) => offset = data / CHUNK * CHUNK,
                Ok(_) => return Err(EditError::Input),
                Err(Errno::NXIO) => break,
                Err(Errno::INVAL | Errno::NOTSUP | Errno::NOSYS) => seek_data = false,
                Err(_) => return Err(EditError::Input),
            }
        }
        let bytes = &mut buffer[..(size - offset).min(CHUNK) as usize];
        file.read_exact_at(bytes, offset)
            .map_err(|_| EditError::Input)?;
        if bytes.iter().any(|&byte| byte != 0) {
            store_chunk(db, node, offset / CHUNK, bytes)?;
        }
        offset += bytes.len() as u64;
    }
    Ok(())
}

fn same_node(a: &Stat, b: &Stat) -> bool {
    (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino)
}

fn verify_unchanged(before: &Stat, after: &Stat) -> Result<()> {
    if !same_node(before, after)
        || before.st_mode != after.st_mode
        || before.st_size != after.st_size
        || (before.st_mtime, before.st_mtime_nsec) != (after.st_mtime, after.st_mtime_nsec)
        || (before.st_ctime, before.st_ctime_nsec) != (after.st_ctime, after.st_ctime_nsec)
    {
        return Err(Error::Busy.into());
    }
    Ok(())
}

fn permissions(source: &Stat) -> u32 {
    (u64::from(source.st_mode) & 0o777) as u32
}

fn save_metadata(db: &Connection, node: u64, size: u64, source: &Stat) -> Result<()> {
    let to_ns = |seconds: i128, nanos: i128| -> Result<i64> {
        i64::try_from(seconds * 1_000_000_000 + nanos).map_err(|_| Error::TooLarge.into())
    };
    let atime = to_ns(source.st_atime.into(), source.st_atime_nsec.into())?;
    let mtime = to_ns(source.st_mtime.into(), source.st_mtime_nsec.into())?;
    let mut update =
        sql(db.prepare_cached("UPDATE nodes SET size=?,atime_ns=?,mtime_ns=? WHERE id=?"))?;
    sql(update.execute(params![size, atime, mtime, node]))?;
    Ok(())
}
