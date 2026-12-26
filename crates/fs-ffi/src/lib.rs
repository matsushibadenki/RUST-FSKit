//! # Safety
//! All exports follow include/fs_core.h. The caller supplies live aligned,
//! non-overlapping buffers of the declared lengths and a live session until
//! close. Close is exclusive. Calls may overlap otherwise. No pointer escapes.
#![allow(clippy::missing_safety_doc)]
mod offload;
mod read_control;
use backend_reference::Reference;
use fs_core::{Entry, Error, Kind, MAX_IO, Node, PAGE, Result, Session, Stat};
use std::{
    os::fd::BorrowedFd,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr, slice,
    sync::Mutex,
};

type Core = Session<writable::Volume>;
pub struct Handle(Mutex<Core>);
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Key {
    id: u64,
    generation: u64,
}
impl From<Key> for Node {
    fn from(n: Key) -> Self {
        Self {
            id: n.id,
            generation: n.generation,
        }
    }
}
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Request {
    hi: u64,
    lo: u64,
    id: u64,
}
#[repr(C)]
pub struct Info {
    node: Key,
    size: u64,
    version: u64,
    mode: u32,
    kind: u32,
}
impl From<Stat> for Info {
    fn from(s: Stat) -> Self {
        Self {
            node: Key {
                id: s.node.id,
                generation: s.node.generation,
            },
            size: s.size,
            version: s.version,
            mode: s.mode,
            kind: match s.kind {
                Kind::File => 1,
                Kind::Directory => 2,
            },
        }
    }
}
#[repr(C)]
pub struct Record {
    stat: Info,
    parent: u64,
    mtime_ns: i64,
    ctime_ns: i64,
    name_len: u32,
    name: [u8; 255],
}
impl From<Entry> for Record {
    fn from(e: Entry) -> Self {
        let s = e.stat;
        let mut name = [0; 255];
        name[..e.name.len()].copy_from_slice(&e.name);
        Self {
            stat: s.into(),
            parent: s.parent,
            mtime_ns: s.mtime_ns,
            ctime_ns: s.ctime_ns,
            name_len: e.name.len() as u32,
            name,
        }
    }
}
#[repr(C)]
pub struct RecordV2 {
    entry: Record,
    atime_ns: i64,
}
impl From<Entry> for RecordV2 {
    fn from(entry: Entry) -> Self {
        Self {
            atime_ns: entry.stat.atime_ns,
            entry: entry.into(),
        }
    }
}

fn guard(op: impl FnOnce() -> Result<()>) -> i32 {
    match catch_unwind(AssertUnwindSafe(op)) {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => e as i32,
        Err(_) => Error::Io as i32,
    }
}
// A panic while processing a request poisons this session's mutex.
unsafe fn call(p: *mut Handle, r: Request, op: impl FnOnce(&mut Core) -> Result<()>) -> Result<()> {
    let mut s = unsafe { p.as_ref() }
        .ok_or(Error::Invalid)?
        .0
        .lock()
        .map_err(|_| Error::Io)?;
    s.validate([r.hi, r.lo], r.id)?;
    op(&mut s)
}
// Used only with C POD output types whose all-zero bit pattern is valid.
unsafe fn clear<T>(p: *mut T) {
    if !p.is_null() {
        unsafe { p.write_bytes(0, 1) };
    }
}
unsafe fn output<T>(p: *mut T, f: impl FnOnce() -> Result<T>) -> Result<()> {
    unsafe { clear(p) };
    if p.is_null() {
        return Err(Error::Invalid);
    }
    unsafe { p.write(f()?) };
    Ok(())
}
#[unsafe(no_mangle)]
pub extern "C" fn fs_abi_version() -> u32 {
    0x10007
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_probe_volume_id_v1(fd: i32, id: *mut [u8; 16]) -> i32 {
    guard(|| unsafe {
        output(id, || {
            if fd < 0 {
                return Err(Error::Invalid);
            }
            backend_reference::probe(BorrowedFd::borrow_raw(fd))
        })
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_open_reference_v1(
    fd: i32,
    ro: u32,
    out: *mut *mut Handle,
    identity: *mut Request,
) -> i32 {
    guard(|| unsafe {
        clear(out);
        clear(identity);
        if fd < 0 || out.is_null() || identity.is_null() || ro > 1 {
            return Err(Error::Invalid);
        }
        let dir = BorrowedFd::borrow_raw(fd);
        let volume = if ro == 0 {
            writable::open(dir)?
        } else {
            writable::Volume::ReadOnly(Reference::open(dir)?)
        };
        let session = Core::new(volume)?;
        let [hi, lo] = session.identity;
        out.write(Box::into_raw(Box::new(Handle(Mutex::new(session)))));
        identity.write(Request { hi, lo, id: 0 });
        Ok(())
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_close_v1(slot: *mut *mut Handle) -> i32 {
    guard(|| unsafe {
        let slot = slot.as_mut().ok_or(Error::Invalid)?;
        let h = slot.as_ref().ok_or(Error::Invalid)?;
        {
            let mut s = h.0.lock().map_err(|_| Error::Io)?;
            if !s.can_close() {
                return Err(Error::Busy);
            }
            s.backend_mut().prepare_close()?;
        }
        drop(Box::from_raw(*slot));
        *slot = ptr::null_mut();
        Ok(())
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_abort_read_only_v1(slot: *mut *mut Handle) -> i32 {
    unsafe { fs_abandon_v1(slot) }
}

/// Uses normal SQLite rollback/recovery after a drained session is abandoned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_abandon_v1(slot: *mut *mut Handle) -> i32 {
    guard(|| unsafe {
        let slot = slot.as_mut().ok_or(Error::Invalid)?;
        let handle = std::mem::replace(slot, ptr::null_mut());
        if !handle.is_null() {
            // Dropping the mutex releases the connection even if poisoned.
            // A writable connection leaves its WAL for the next opener.
            drop(Box::from_raw(handle));
        }
        Ok(())
    })
}
macro_rules! record_call {
    ($fn:ident,$out:ty,($($arg:ident:$ty:ty),*),$s:ident,$body:expr) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $fn(p:*mut Handle,r:Request,$($arg:$ty,)*out:*mut $out)->i32 {
            guard(||unsafe {
                clear(out);
                call(p,r,|$s|output(out,||$body))
            })
        }
    }
}
record_call!(fs_barrier_v1, u64, (), s, s.barrier());
record_call!(fs_volume_id_v1, [u8; 16], (), s, Ok(s.volume_id()));
record_call!(fs_stat_node_v1,Info,(node:Key),s,Ok(s.stat(node.into())?.into()));
record_call!(fs_stat_entry_v1,Record,(node:Key),s,Ok(Entry{stat:s.stat(node.into())?,name:Vec::new()}.into()));
record_call!(fs_stat_entry_v2,RecordV2,(node:Key),s,Ok(Entry{stat:s.stat(node.into())?,name:Vec::new()}.into()));
unsafe fn lookup(s: &mut Core, parent: Key, name: *const u8, len: u32) -> Result<Entry> {
    unsafe { lookup_checked(s, parent, name, len, &|| Ok(())) }
}

unsafe fn lookup_checked(
    s: &mut Core,
    parent: Key,
    name: *const u8,
    len: u32,
    check: &dyn Fn() -> Result<()>,
) -> Result<Entry> {
    if name.is_null() || !(1..=255).contains(&len) {
        return Err(Error::Invalid);
    }
    s.lookup_checked(
        parent.into(),
        unsafe { slice::from_raw_parts(name, len as usize) },
        check,
    )
}
record_call!(fs_lookup_v1,Info,(parent:Key,name:*const u8,len:u32),s,Ok(lookup(s,parent,name,len)?.stat.into()));
record_call!(fs_lookup_entry_v1,Record,(parent:Key,name:*const u8,len:u32),s,Ok(lookup(s,parent,name,len)?.into()));
record_call!(fs_lookup_entry_v2,RecordV2,(parent:Key,name:*const u8,len:u32),s,Ok(lookup(s,parent,name,len)?.into()));
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_forget_v1(p: *mut Handle, r: Request, node: Key, refs: u64) -> i32 {
    guard(|| unsafe {
        call(p, r, |s| {
            let key = node.into();
            s.forget(key, refs)?;
            writable::reclaim(s, key);
            Ok(())
        })
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_read_at_v1(
    p: *mut Handle,
    r: Request,
    node: Key,
    offset: u64,
    dst: *mut u8,
    cap: u32,
    count: *mut u32,
) -> i32 {
    guard(|| unsafe {
        clear(count);
        call(p, r, |s| {
            output(count, || {
                if cap as usize > MAX_IO {
                    return Err(Error::TooLarge);
                }
                if cap != 0 && dst.is_null() {
                    return Err(Error::Invalid);
                }
                let buf = if cap == 0 {
                    &mut []
                } else {
                    dst.write_bytes(0, cap as usize);
                    slice::from_raw_parts_mut(dst, cap as usize)
                };
                Ok(s.read(node.into(), offset, buf)? as u32)
            })
        })
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_list_v1(
    p: *mut Handle,
    r: Request,
    parent: Key,
    cookie: u64,
    verifier: u64,
    dst: *mut Record,
    cap: u32,
    count: *mut u32,
    version: *mut u64,
) -> i32 {
    unsafe {
        list_page(
            p, r, parent, cookie, verifier, dst, cap, count, version, false,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_list_retain_v1(
    p: *mut Handle,
    r: Request,
    parent: Key,
    cookie: u64,
    verifier: u64,
    dst: *mut Record,
    cap: u32,
    count: *mut u32,
    version: *mut u64,
) -> i32 {
    unsafe {
        list_page(
            p, r, parent, cookie, verifier, dst, cap, count, version, true,
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn list_page(
    p: *mut Handle,
    r: Request,
    parent: Key,
    cookie: u64,
    verifier: u64,
    dst: *mut Record,
    cap: u32,
    count: *mut u32,
    version: *mut u64,
    retain: bool,
) -> i32 {
    guard(|| unsafe {
        clear(count);
        clear(version);
        if dst.is_null()
            || count.is_null()
            || version.is_null()
            || !(1..=PAGE).contains(&(cap as usize))
        {
            return Err(Error::Invalid);
        }
        call(p, r, |s| {
            let (v, batch) = if retain {
                s.list_retained(parent.into(), cookie, verifier, cap as usize)?
            } else {
                s.list(parent.into(), cookie, verifier, cap as usize)?
            };
            let n = batch.len();
            for (i, e) in batch.into_iter().enumerate() {
                dst.add(i).write(e.into());
            }
            count.write(n as u32);
            version.write(v);
            Ok(())
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_list_v2(
    p: *mut Handle,
    r: Request,
    parent: Key,
    cookie: u64,
    verifier: u64,
    dst: *mut RecordV2,
    cap: u32,
    count: *mut u32,
    version: *mut u64,
) -> i32 {
    guard(|| unsafe {
        clear(count);
        clear(version);
        if version.is_null() {
            return Err(Error::Invalid);
        }
        output(count, || {
            if dst.is_null() {
                return Err(Error::Invalid);
            }
            let mut n = 0;
            call(p, r, |s| {
                let (v, entries) = s.list(parent.into(), cookie, verifier, cap as usize)?;
                n = write_page(dst, entries);
                version.write(v);
                Ok(())
            })?;
            Ok(n)
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_list_linux_v2(
    p: *mut Handle,
    r: Request,
    parent: Key,
    after: u64,
    retain: u32,
    dst: *mut RecordV2,
    cap: u32,
    count: *mut u32,
) -> i32 {
    guard(|| unsafe {
        output(count, || {
            if dst.is_null() || retain > 1 {
                return Err(Error::Invalid);
            }
            let mut n = 0;
            call(p, r, |s| {
                let entries = s.list_linux(parent.into(), after, cap as usize, retain == 1)?;
                n = write_page(dst, entries);
                Ok(())
            })?;
            Ok(n)
        })
    })
}

unsafe fn write_page(dst: *mut RecordV2, entries: Vec<Entry>) -> u32 {
    let count = entries.len() as u32;
    for (i, entry) in entries.into_iter().enumerate() {
        unsafe {
            dst.add(i).write(entry.into());
        }
    }
    count
}

mod writable;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    #[test]
    fn trapped_panic_stops_the_session() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("test");
        backend_reference::create_demo(&path).unwrap();
        let s = Core::new(writable::Volume::ReadOnly(
            Reference::open(File::open(&path).unwrap()).unwrap(),
        ))
        .unwrap();
        let [hi, lo] = s.identity;
        let request = Request { hi, lo, id: 1 };
        let mut handle = Box::into_raw(Box::new(Handle(Mutex::new(s))));
        let rc = guard(|| unsafe { call(handle, request, |_| panic!("test fault")) });
        assert_eq!(rc, Error::Io as i32);
        let mut seq = 42;
        assert_eq!(
            unsafe { fs_barrier_v1(handle, request, &mut seq) },
            Error::Io as i32
        );
        assert_eq!(seq, 0);
        assert_eq!(unsafe { fs_close_v1(&mut handle) }, Error::Io as i32);
        assert_eq!(unsafe { fs_abort_read_only_v1(&mut handle) }, 0);
        assert!(handle.is_null());
        assert!(Reference::open(File::open(path).unwrap()).is_ok());
    }
}
