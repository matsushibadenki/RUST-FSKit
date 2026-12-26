use crate::*;
use backend_reference::{
    AttributeChanges, EditError, Editor, FileAccess, FileHandle, TimeUpdate, XATTR_LIMIT,
    XattrChange, XattrNamespace,
};
use fs_core::Snapshot;
use std::collections::{HashMap, HashSet};

pub(crate) enum Volume {
    ReadOnly(Reference),
    Writable(Box<Writer>),
}

pub(crate) struct Writer {
    editor: Editor,
    files: HashMap<u64, (Node, FileHandle)>,
    detached: HashSet<Node>,
}

impl Writer {
    pub(crate) fn new(editor: Editor) -> Self {
        Self {
            editor,
            files: HashMap::new(),
            detached: HashSet::new(),
        }
    }

    fn file(&self, node: Node, fh: u64) -> Result<&FileHandle> {
        match self.files.get(&fh) {
            Some((key, file)) if *key == node => Ok(file),
            _ => Err(Error::Stale),
        }
    }
}

fn edit_error(error: EditError) -> Error {
    match error {
        EditError::Volume(e) => e,
        EditError::Exists => Error::Exists,
        EditError::NotEmpty => Error::NotEmpty,
        EditError::Input => Error::Io,
    }
}

impl Volume {
    fn snapshot(&self) -> &dyn Snapshot {
        match self {
            Self::ReadOnly(volume) => volume,
            Self::Writable(volume) => &volume.editor,
        }
    }

    pub(crate) fn writer(&mut self) -> Result<&mut Writer> {
        match self {
            Self::ReadOnly(_) => Err(Error::ReadOnly),
            Self::Writable(writer) => Ok(writer),
        }
    }

    pub(crate) fn prepare_close(&mut self) -> Result<()> {
        if let Self::Writable(writer) = self {
            if !writer.files.is_empty() {
                return Err(Error::Busy);
            }
            writer.editor.prepare_close().map_err(edit_error)?;
        }
        Ok(())
    }
}

impl Snapshot for Volume {
    fn volume_id(&self) -> [u8; 16] {
        self.snapshot().volume_id()
    }
    fn stat(&self, node: Node) -> Result<Stat> {
        self.snapshot().stat(node)
    }
    fn lookup(&self, parent: Node, key: &[u8]) -> Result<Entry> {
        self.snapshot().lookup(parent, key)
    }
    fn list(&self, parent: Node, cookie: u64, limit: usize) -> Result<Vec<Entry>> {
        self.snapshot().list(parent, cookie, limit)
    }
    fn list_linux(&self, parent: Node, after: u64, limit: usize) -> Result<Vec<Entry>> {
        self.snapshot().list_linux(parent, after, limit)
    }
    fn read_exact(&self, node: Node, offset: u64, bytes: &mut [u8]) -> Result<()> {
        self.snapshot().read_exact(node, offset, bytes)
    }
    fn read_exact_checked(
        &self,
        node: Node,
        offset: u64,
        bytes: &mut [u8],
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        self.snapshot()
            .read_exact_checked(node, offset, bytes, check)
    }
    fn barrier(&self) -> Result<u64> {
        self.snapshot().barrier()
    }
}

pub(crate) fn open(fd: BorrowedFd<'_>) -> Result<Volume> {
    Ok(Volume::Writable(Box::new(Writer::new(
        Editor::open(fd).map_err(edit_error)?,
    ))))
}

pub(crate) fn reclaim(s: &mut Core, node: Node) {
    if s.has_lookup(node) {
        return;
    }
    let Ok(writer) = s.backend_mut().writer() else {
        return;
    };
    if writer.detached.remove(&node) && !matches!(writer.editor.reclaim(node), Ok(true)) {
        writer.detached.insert(node);
    }
}
fn detached(s: &mut Core, node: Node) -> Result<()> {
    s.backend_mut().writer()?.detached.insert(node);
    reclaim(s, node);
    Ok(())
}

unsafe fn name<'a>(p: *const u8, len: u32) -> Result<&'a [u8]> {
    if p.is_null() || !(1..=255).contains(&len) {
        return Err(Error::Invalid);
    }
    // Used only inside the synchronous borrowing call.
    Ok(unsafe { slice::from_raw_parts(p, len as usize) })
}

fn kind(raw: u32) -> Result<Kind> {
    match raw {
        1 => Ok(Kind::File),
        2 => Ok(Kind::Directory),
        _ => Err(Error::Invalid),
    }
}

fn expected(key: Key) -> Option<Node> {
    (key.id != 0).then(|| key.into())
}

fn create(s: &mut Core, parent: Node, name: &[u8], kind: Kind, mode: u32) -> Result<Entry> {
    let entry = s
        .backend_mut()
        .writer()?
        .editor
        .create_at(parent, name, kind, mode)
        .map_err(edit_error)?;
    s.invalidate_sync();
    s.retain(entry.stat.node)?;
    Ok(entry)
}
record_call!(fs_create_v1,Record,(parent:Key,p:*const u8,len:u32,raw:u32,mode:u32),s,
    Ok(create(s,parent.into(),name(p,len)?,kind(raw)?,mode)?.into()));
record_call!(fs_create_v2,RecordV2,(parent:Key,p:*const u8,len:u32,raw:u32,mode:u32),s,
    Ok(create(s,parent.into(),name(p,len)?,kind(raw)?,mode)?.into()));

fn file_access(access: u32) -> Result<FileAccess> {
    match access {
        1 => Ok(FileAccess::Read),
        2 => Ok(FileAccess::Write),
        3 => Ok(FileAccess::ReadWrite),
        _ => Err(Error::Invalid),
    }
}

#[repr(C)]
pub struct OpenedEntry {
    entry: RecordV2,
    fh: u64,
}

record_call!(fs_create_open_v1,OpenedEntry,(parent:Key,p:*const u8,len:u32,mode:u32,access:u32),s,{
    let writer = s.backend_mut().writer()?;
    let (entry, file) = writer.editor
        .create_open_at(parent.into(), name(p,len)?, mode, file_access(access)?)
        .map_err(edit_error)?;
    let node = entry.stat.node;
    let fh = file.id();
    writer.files.insert(fh, (node, file));
    s.invalidate_sync();
    s.retain(node)?;
    Ok(OpenedEntry { entry: entry.into(), fh })
});

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_remove_v1(
    handle: *mut Handle,
    r: Request,
    parent: Key,
    p: *const u8,
    len: u32,
    raw: u32,
    want: Key,
) -> i32 {
    guard(|| unsafe {
        call(handle, r, |s| {
            let node = s
                .backend_mut()
                .writer()?
                .editor
                .remove_at(parent.into(), name(p, len)?, kind(raw)?, expected(want))
                .map_err(edit_error)?;
            s.invalidate_sync();
            detached(s, node)
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_rename_v1(
    handle: *mut Handle,
    r: Request,
    from: Key,
    src: *const u8,
    src_len: u32,
    to: Key,
    dst: *const u8,
    dst_len: u32,
    want: Key,
    want_target: Key,
    replace: u32,
) -> i32 {
    guard(|| unsafe {
        call(handle, r, |s| {
            if replace > 1 {
                return Err(Error::Invalid);
            }
            let node = s
                .backend_mut()
                .writer()?
                .editor
                .rename_at(
                    (from.into(), name(src, src_len)?),
                    (to.into(), name(dst, dst_len)?),
                    expected(want),
                    expected(want_target),
                    replace == 1,
                )
                .map_err(edit_error)?;
            s.invalidate_sync();
            if let Some(node) = node {
                detached(s, node)?;
            }
            Ok(())
        })
    })
}

record_call!(fs_open_file_v1,u64,(key:Key,access:u32),s,{
    let mode=file_access(access)?;
    let node=key.into();
    let retained=s.has_lookup(node);
    let writer=s.backend_mut().writer()?;
    let file=writer.editor.open_node_with_lookup(node,mode,retained).map_err(edit_error)?;
    let id=file.id();
    writer.files.insert(id,(node,file));
    Ok(id)
});

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_release_file_v1(
    handle: *mut Handle,
    r: Request,
    key: Key,
    fh: u64,
) -> i32 {
    guard(|| unsafe { call(handle, r, |s| release_file(s, key.into(), fh)) })
}

fn release_file(s: &mut Core, node: Node, fh: u64) -> Result<()> {
    let retained = s.has_lookup(node);
    let writer = s.backend_mut().writer()?;
    let (stored, file) = writer.files.remove(&fh).ok_or(Error::Stale)?;
    if stored != node {
        writer.files.insert(fh, (stored, file));
        return Err(Error::Stale);
    }
    if let Err(error) = writer.editor.close_file_with_lookup(&file, retained) {
        writer.files.insert(fh, (node, file));
        return Err(edit_error(error));
    }
    reclaim(s, node);
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_drain_open_files_v1(handle: *mut Handle, r: Request) -> i32 {
    guard(|| unsafe {
        call(handle, r, |s| {
            while let Volume::Writable(writer) = s.backend_mut() {
                let Some((&fh, &(node, _))) = writer.files.iter().next() else {
                    break;
                };
                release_file(s, node, fh)?;
            }
            Ok(())
        })
    })
}

record_call!(fs_read_file_v1,u32,(key:Key,fh:u64,offset:u64,dst:*mut u8,cap:u32),s,{
    if cap as usize>MAX_IO || (cap!=0 && dst.is_null()) { return Err(Error::Invalid); }
    let data=if cap==0 { &mut [] } else {
        dst.write_bytes(0,cap as usize);
        slice::from_raw_parts_mut(dst,cap as usize)
    };
    let writer=s.backend_mut().writer()?;
    writer.editor.read_file(writer.file(key.into(),fh)?,offset,data).map(|n|n as u32).map_err(edit_error)
});

pub(crate) fn read_file_checked(
    s: &mut Core,
    key: Key,
    fh: u64,
    offset: u64,
    data: &mut [u8],
    check: &dyn Fn() -> Result<()>,
) -> Result<usize> {
    let writer = s.backend_mut().writer()?;
    writer
        .editor
        .read_file_checked(writer.file(key.into(), fh)?, offset, data, check)
        .map_err(edit_error)
}

fn write(s: &mut Core, node: Node, fh: u64, offset: u64, data: &[u8]) -> Result<Entry> {
    let writer = s.backend_mut().writer()?;
    if fh == 0 {
        writer
            .editor
            .write_node(node, offset, data)
            .map_err(edit_error)?;
    } else {
        let (found, file) = writer.files.get(&fh).ok_or(Error::Stale)?;
        if *found != node {
            return Err(Error::Stale);
        }
        writer
            .editor
            .write_file(file, offset, data)
            .map_err(edit_error)?;
    }
    s.invalidate_sync();
    Ok(Entry {
        stat: s.stat(node)?,
        name: Vec::new(),
    })
}

unsafe fn write_data<'a>(src: *const u8, len: u32) -> Result<&'a [u8]> {
    if len as usize > MAX_IO || (len != 0 && src.is_null()) {
        return Err(Error::Invalid);
    }
    Ok(if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(src, len as usize) }
    })
}
record_call!(fs_write_v1,Record,(key:Key,fh:u64,offset:u64,src:*const u8,len:u32),s,
    Ok(write(s,key.into(),fh,offset,write_data(src,len)?)?.into()));
record_call!(fs_write_v2,RecordV2,(key:Key,fh:u64,offset:u64,src:*const u8,len:u32),s,
    Ok(write(s,key.into(),fh,offset,write_data(src,len)?)?.into()));

fn set_attributes(s: &mut Core, node: Node, fh: u64, change: AttributeChanges) -> Result<Entry> {
    let writer = s.backend_mut().writer()?;
    if fh == 0 {
        writer.editor.set_node(node, change).map_err(edit_error)?;
    } else {
        let (stored, file) = writer.files.get(&fh).ok_or(Error::Stale)?;
        if *stored != node {
            return Err(Error::Stale);
        }
        writer.editor.set_file(file, change).map_err(edit_error)?;
    }
    s.invalidate_sync();
    Ok(Entry {
        stat: s.stat(node)?,
        name: Vec::new(),
    })
}
record_call!(fs_set_v1,Record,(key:Key,flags:u32,size:u64,mode:u32),s,{
    if flags & !3 != 0 { return Err(Error::Unsupported); }
    let change=AttributeChanges{size:(flags&1!=0).then_some(size),mode:(flags&2!=0).then_some(mode),..AttributeChanges::default()};
    Ok(set_attributes(s,key.into(),0,change)?.into())
});

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Time {
    seconds: i64,
    nanos: u32,
}
impl Time {
    fn select(self, flag: u32) -> Result<Option<TimeUpdate>> {
        match flag {
            0 => Ok(None),
            1 => {
                if self.nanos >= 1_000_000_000 {
                    return Err(Error::Invalid);
                }
                let ns = (self.seconds as i128) * 1_000_000_000 + self.nanos as i128;
                Ok(Some(TimeUpdate::Exact(
                    i64::try_from(ns).map_err(|_| Error::TooLarge)?,
                )))
            }
            2 => Ok(Some(TimeUpdate::Now)),
            _ => Err(Error::Invalid),
        }
    }
}

fn attribute_changes(
    flags: u32,
    size: u64,
    mode: u32,
    atime: Time,
    mtime: Time,
) -> Result<AttributeChanges> {
    if flags & !63 != 0 {
        return Err(Error::Unsupported);
    }
    Ok(AttributeChanges {
        size: (flags & 1 != 0).then_some(size),
        mode: (flags & 2 != 0).then_some(mode),
        atime: atime.select((flags >> 2) & 3)?,
        mtime: mtime.select((flags >> 4) & 3)?,
    })
}

record_call!(fs_set_v2,RecordV2,(key:Key,flags:u32,size:u64,mode:u32,atime:Time,mtime:Time),s,{
    Ok(set_attributes(s,key.into(),0,attribute_changes(flags,size,mode,atime,mtime)?)?.into())
});
record_call!(fs_set_v3,RecordV2,(key:Key,fh:u64,flags:u32,size:u64,mode:u32,atime:Time,mtime:Time),s,{
    Ok(set_attributes(s,key.into(),fh,attribute_changes(flags,size,mode,atime,mtime)?)?.into())
});

#[repr(C)]
pub struct Space {
    fragment: u64,
    blocks: u64,
    free: u64,
    available: u64,
    files: u64,
    free_files: u64,
}
record_call!(fs_space_v1, Space, (), s, {
    let stats = match s.backend_mut() {
        Volume::ReadOnly(reference) => reference.space()?,
        Volume::Writable(writer) => writer.editor.space()?,
    };
    Ok(Space {
        fragment: stats.f_frsize,
        blocks: stats.f_blocks,
        free: stats.f_bfree,
        available: stats.f_bavail,
        files: stats.f_files,
        free_files: stats.f_ffree,
    })
});

fn namespace(raw: u32) -> Result<XattrNamespace> {
    match raw {
        1 => Ok(XattrNamespace::LinuxUser),
        2 => Ok(XattrNamespace::Darwin),
        _ => Err(Error::Invalid),
    }
}

unsafe fn copy_xattr(bytes: &[u8], dst: *mut u8, capacity: u32) -> Result<u32> {
    if capacity != 0 {
        if dst.is_null() {
            return Err(Error::Invalid);
        }
        if (capacity as usize) < bytes.len() {
            return Err(Error::Range);
        }
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        }
    }
    Ok(bytes.len() as u32)
}

impl Volume {
    fn get_xattr(&self, node: Node, ns: XattrNamespace, name: &[u8]) -> Result<Vec<u8>> {
        match self {
            Self::ReadOnly(volume) => volume.get_xattr(node, ns, name),
            Self::Writable(volume) => volume.editor.get_xattr(node, ns, name),
        }
    }

    fn list_xattrs_checked(
        &self,
        node: Node,
        ns: XattrNamespace,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Vec<u8>> {
        match self {
            Self::ReadOnly(volume) => volume.list_xattrs_checked(node, ns, check),
            Self::Writable(volume) => volume.editor.list_xattrs_checked(node, ns, check),
        }
    }
}

record_call!(fs_get_xattr_v1,u32,(node:Key,ns:u32,p:*const u8,len:u32,dst:*mut u8,cap:u32),s,{
    let value = s.backend_mut().get_xattr(node.into(),namespace(ns)?,name(p,len)?)?;
    copy_xattr(&value,dst,cap)
});

record_call!(fs_list_xattrs_v1,u32,(node:Key,ns:u32,dst:*mut u8,cap:u32),s,{
    let names = s.backend_mut().list_xattrs_checked(node.into(),namespace(ns)?,&|| Ok(()))?;
    copy_xattr(&names,dst,cap)
});

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_get_xattr_controlled_v1(
    handle: *mut Handle,
    request: Request,
    node: Key,
    ns: u32,
    attr: *const u8,
    len: u32,
    dst: *mut u8,
    cap: u32,
    count: *mut u32,
    control: read_control::ReadControl,
) -> i32 {
    guard(|| unsafe {
        clear(count);
        control.check()?;
        call(handle, request, |s| {
            output(count, || {
                control.check()?;
                let value =
                    s.backend_mut()
                        .get_xattr(node.into(), namespace(ns)?, name(attr, len)?)?;
                control.check()?;
                copy_xattr(&value, dst, cap)
            })
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_list_xattrs_controlled_v1(
    handle: *mut Handle,
    request: Request,
    node: Key,
    ns: u32,
    dst: *mut u8,
    cap: u32,
    count: *mut u32,
    control: read_control::ReadControl,
) -> i32 {
    guard(|| unsafe {
        clear(count);
        control.check()?;
        call(handle, request, |s| {
            output(count, || {
                let names =
                    s.backend_mut()
                        .list_xattrs_checked(node.into(), namespace(ns)?, &|| control.check())?;
                copy_xattr(&names, dst, cap)
            })
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_set_xattr_v1(
    handle: *mut Handle,
    request: Request,
    node: Key,
    ns: u32,
    attr: *const u8,
    name_len: u32,
    data: *const u8,
    value_len: u32,
    policy: u32,
) -> i32 {
    guard(|| unsafe {
        call(handle, request, |session| {
            let writer = session.backend_mut().writer()?;
            if value_len as usize > XATTR_LIMIT {
                return Err(Error::TooLarge);
            }
            if (value_len != 0 && data.is_null()) || (policy == 3 && value_len != 0) {
                return Err(Error::Invalid);
            }
            let value = if value_len == 0 {
                &[]
            } else {
                slice::from_raw_parts(data, value_len as usize)
            };
            let change = match policy {
                0 => XattrChange::Set(value),
                1 => XattrChange::Create(value),
                2 => XattrChange::Replace(value),
                3 => XattrChange::Remove,
                _ => return Err(Error::Invalid),
            };
            writer
                .editor
                .change_xattr(node.into(), namespace(ns)?, name(attr, name_len)?, change)
                .map_err(edit_error)?;
            session.invalidate_sync();
            Ok(())
        })
    })
}
