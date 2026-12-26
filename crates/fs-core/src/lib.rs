//! Session, lookup references and read operations for a reference volume.
#![forbid(unsafe_code)]

pub mod offload;
pub mod routing;
use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;

pub const MAX_IO: usize = 1 << 20;
pub const PAGE: usize = 128;
pub const ROOT: Node = Node {
    id: 1,
    generation: 1,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum Error {
    NoEntry = 1,
    Stale,
    Denied,
    Io,
    Invalid,
    ReadOnly,
    Busy,
    Unsupported,
    NoSpace,
    Cancelled,
    TooLarge,
    NotDir,
    IsDir,
    Exists,
    NotEmpty,
    NoAttribute,
    Range,
    TimedOut,
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Node {
    pub id: u64,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Directory,
}

#[derive(Clone, Copy, Debug)]
pub struct Stat {
    pub node: Node,
    pub size: u64,
    pub version: u64,
    pub mode: u32,
    pub kind: Kind,
    pub parent: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub atime_ns: i64,
}
#[derive(Debug)]
pub struct Entry {
    pub name: Vec<u8>,
    pub stat: Stat,
}

pub fn name_key(name: &[u8]) -> Result<Vec<u8>> {
    if name.len() > 255
        || matches!(name, b"" | b"." | b"..")
        || name.contains(&0)
        || name.contains(&b'/')
    {
        return Err(Error::Invalid);
    }
    let key = std::str::from_utf8(name)
        .map_err(|_| Error::Invalid)?
        .nfc()
        .collect::<String>();
    if key.len() > 255 {
        return Err(Error::Invalid);
    }
    Ok(key.into_bytes())
}

/// A consistent view of a volume. The session serializes mutations with reads.
/// Only OS-authorized callers enter this interface.
pub trait Snapshot {
    fn volume_id(&self) -> [u8; 16];
    fn stat(&self, node: Node) -> Result<Stat>;
    fn lookup(&self, parent: Node, key: &[u8]) -> Result<Entry>;
    /// The cookie is the last packed child's ID. Zero starts a new scan.
    fn list(&self, parent: Node, cookie: u64, limit: usize) -> Result<Vec<Entry>>;
    fn list_linux(&self, parent: Node, after: u64, limit: usize) -> Result<Vec<Entry>> {
        self.list(parent, after, limit)
    }
    fn read_exact(&self, node: Node, offset: u64, bytes: &mut [u8]) -> Result<()>;
    fn read_exact_checked(
        &self,
        node: Node,
        offset: u64,
        bytes: &mut [u8],
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        check()?;
        self.read_exact(node, offset, bytes)?;
        check()
    }
    fn barrier(&self) -> Result<u64>;
}

pub struct Session<S> {
    pub identity: [u64; 2],
    volume: S,
    lookups: HashMap<Node, u64>,
    synced: bool,
}
impl<S: Snapshot> Session<S> {
    pub fn new(volume: S) -> Result<Self> {
        let identity = [
            getrandom::u64().map_err(|_| Error::Io)?,
            getrandom::u64().map_err(|_| Error::Io)?,
        ];
        Ok(Self {
            identity,
            volume,
            lookups: HashMap::new(),
            synced: false,
        })
    }
    pub fn backend_mut(&mut self) -> &mut S {
        &mut self.volume
    }
    pub fn invalidate_sync(&mut self) {
        self.synced = false;
    }
    pub fn has_lookup(&self, node: Node) -> bool {
        self.lookups.contains_key(&node)
    }
    pub fn validate(&self, identity: [u64; 2], request_id: u64) -> Result<()> {
        if self.identity != identity {
            return Err(Error::Stale);
        }
        if request_id == 0 {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    pub fn volume_id(&self) -> [u8; 16] {
        self.volume.volume_id()
    }
    pub fn stat(&self, node: Node) -> Result<Stat> {
        if node.id == 0
            || node.id > i64::MAX as u64
            || node.generation == 0
            || node.generation > i64::MAX as u64
        {
            return Err(Error::Stale);
        }
        self.volume.stat(node)
    }
    fn directory(&self, node: Node, mode: u32) -> Result<Stat> {
        let stat = self.stat(node)?;
        if stat.kind != Kind::Directory {
            return Err(Error::NotDir);
        }
        if stat.mode & mode != mode {
            return Err(Error::Denied);
        }
        Ok(stat)
    }
    pub fn lookup(&mut self, parent: Node, name: &[u8]) -> Result<Entry> {
        self.lookup_checked(parent, name, &|| Ok(()))
    }

    pub fn lookup_checked(
        &mut self,
        parent: Node,
        name: &[u8],
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Entry> {
        check()?;
        self.directory(parent, 0o100)?;
        let entry = self.volume.lookup(parent, &name_key(name)?)?;
        // Commit the reference only after the last interruptible step.
        check()?;
        self.retain(entry.stat.node)?;
        Ok(entry)
    }
    pub fn retain(&mut self, node: Node) -> Result<()> {
        let refs = self.lookups.entry(node).or_default();
        *refs = refs.checked_add(1).ok_or(Error::TooLarge)?;
        Ok(())
    }
    pub fn forget(&mut self, node: Node, count: u64) -> Result<()> {
        let refs = self.lookups.get_mut(&node).ok_or(Error::Stale)?;
        if count == 0 || count > *refs {
            return Err(Error::Invalid);
        }
        *refs -= count;
        if *refs == 0 {
            self.lookups.remove(&node);
        }
        Ok(())
    }
    pub fn list(
        &self,
        parent: Node,
        cookie: u64,
        verifier: u64,
        limit: usize,
    ) -> Result<(u64, Vec<Entry>)> {
        let version = self.directory(parent, 0o500)?.version;
        if verifier != 0 && verifier != version {
            return Err(Error::Stale);
        }
        if cookie > i64::MAX as u64 || !(1..=PAGE).contains(&limit) {
            return Err(Error::Invalid);
        }
        Ok((version, self.volume.list(parent, cookie, limit)?))
    }
    pub fn list_linux(
        &mut self,
        parent: Node,
        after: u64,
        limit: usize,
        retain: bool,
    ) -> Result<Vec<Entry>> {
        self.list_linux_checked(parent, after, limit, retain, &|| Ok(()))
    }

    pub fn list_linux_checked(
        &mut self,
        parent: Node,
        after: u64,
        limit: usize,
        retain: bool,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Vec<Entry>> {
        check()?;
        self.directory(parent, 0o500)?;
        if after > i64::MAX as u64 || !(1..=PAGE).contains(&limit) {
            return Err(Error::Invalid);
        }
        let entries = self.volume.list_linux(parent, after, limit)?;
        // A cancelled page has never transferred lookup references.
        check()?;
        if retain {
            self.retain_entries(&entries)?;
        }
        Ok(entries)
    }

    /// Acquire a lookup reference for every entry returned in the page.
    /// The adapter returns references for entries it cannot deliver.
    pub fn list_retained(
        &mut self,
        parent: Node,
        cookie: u64,
        verifier: u64,
        limit: usize,
    ) -> Result<(u64, Vec<Entry>)> {
        let (version, entries) = self.list(parent, cookie, verifier, limit)?;
        self.retain_entries(&entries)?;
        Ok((version, entries))
    }

    fn retain_entries(&mut self, entries: &[Entry]) -> Result<()> {
        // Account for the whole page before changing any counters.
        let mut increments = HashMap::<Node, u64>::new();
        for entry in entries {
            *increments.entry(entry.stat.node).or_default() += 1;
        }
        for (node, count) in &increments {
            let refs = self.lookups.get(node).copied().unwrap_or_default();
            refs.checked_add(*count).ok_or(Error::TooLarge)?;
        }
        for (node, count) in increments {
            *self.lookups.entry(node).or_default() += count;
        }
        Ok(())
    }

    pub fn read(&self, node: Node, offset: u64, dst: &mut [u8]) -> Result<usize> {
        self.read_checked(node, offset, dst, &|| Ok(()))
    }

    pub fn read_checked(
        &self,
        node: Node,
        offset: u64,
        dst: &mut [u8],
        check: &dyn Fn() -> Result<()>,
    ) -> Result<usize> {
        check()?;
        if dst.len() > MAX_IO || offset > (i64::MAX as u64) - dst.len() as u64 {
            return Err(Error::TooLarge);
        }
        let stat = self.stat(node)?;
        if stat.kind != Kind::File {
            return Err(Error::IsDir);
        }
        if stat.mode & 0o400 == 0 {
            return Err(Error::Denied);
        }
        let n = stat.size.saturating_sub(offset).min(dst.len() as u64) as usize;
        if n > 0 {
            self.volume
                .read_exact_checked(node, offset, &mut dst[..n], check)?;
        }
        check()?;
        Ok(n)
    }
    pub fn barrier(&mut self) -> Result<u64> {
        self.synced = false;
        let seq = self.volume.barrier()?;
        self.synced = true;
        Ok(seq)
    }
    pub fn can_close(&self) -> bool {
        self.synced && self.lookups.is_empty()
    }
}
