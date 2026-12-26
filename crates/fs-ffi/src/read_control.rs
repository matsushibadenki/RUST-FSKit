use super::*;
use std::ffi::c_void;

#[repr(C)]
pub struct ReadControl {
    check: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
    context: *mut c_void,
}

impl ReadControl {
    pub(crate) unsafe fn check(&self) -> Result<()> {
        let Some(check) = self.check else {
            return Ok(());
        };
        match unsafe { check(self.context) } {
            0 => Ok(()),
            code if code == Error::Cancelled as i32 => Err(Error::Cancelled),
            code if code == Error::TimedOut as i32 => Err(Error::TimedOut),
            _ => Err(Error::Invalid),
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_lookup_controlled_v1(
    p: *mut Handle,
    r: Request,
    parent: Key,
    name: *const u8,
    len: u32,
    out: *mut RecordV2,
    control: ReadControl,
) -> i32 {
    guard(|| unsafe {
        clear(out);
        control.check()?;
        call(p, r, |s| {
            output(out, || {
                Ok(lookup_checked(s, parent, name, len, &|| control.check())?.into())
            })
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_stat_controlled_v1(
    p: *mut Handle,
    r: Request,
    node: Key,
    out: *mut RecordV2,
    control: ReadControl,
) -> i32 {
    guard(|| unsafe {
        clear(out);
        control.check()?;
        call(p, r, |s| {
            output(out, || {
                control.check()?;
                let stat = s.stat(node.into())?;
                control.check()?;
                Ok(Entry {
                    stat,
                    name: Vec::new(),
                }
                .into())
            })
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_read_controlled_v1(
    p: *mut Handle,
    r: Request,
    key: Key,
    fh: u64,
    offset: u64,
    dst: *mut u8,
    cap: u32,
    count: *mut u32,
    control: ReadControl,
) -> i32 {
    guard(|| unsafe {
        clear(count);
        control.check()?;
        call(p, r, |s| {
            output(count, || {
                if cap as usize > MAX_IO || (cap != 0 && dst.is_null()) {
                    return Err(Error::Invalid);
                }
                let data = if cap == 0 {
                    &mut []
                } else {
                    dst.write_bytes(0, cap as usize);
                    slice::from_raw_parts_mut(dst, cap as usize)
                };
                let check = || control.check();
                let n = if fh == 0 {
                    s.read_checked(key.into(), offset, data, &check)?
                } else {
                    writable::read_file_checked(s, key, fh, offset, data, &check)?
                };
                Ok(n as u32)
            })
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_list_controlled_v1(
    p: *mut Handle,
    r: Request,
    parent: Key,
    cookie: u64,
    verifier: u64,
    dst: *mut RecordV2,
    cap: u32,
    count: *mut u32,
    version: *mut u64,
    control: ReadControl,
) -> i32 {
    guard(|| unsafe {
        clear(count);
        clear(version);
        if dst.is_null() || count.is_null() || version.is_null() {
            return Err(Error::Invalid);
        }
        control.check()?;
        call(p, r, |s| {
            control.check()?;
            let (v, entries) = s.list(parent.into(), cookie, verifier, cap as usize)?;
            control.check()?;
            count.write(write_page(dst, entries));
            version.write(v);
            Ok(())
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_list_linux_controlled_v1(
    p: *mut Handle,
    r: Request,
    parent: Key,
    after: u64,
    retain: u32,
    dst: *mut RecordV2,
    cap: u32,
    count: *mut u32,
    control: ReadControl,
) -> i32 {
    guard(|| unsafe {
        clear(count);
        if dst.is_null() || count.is_null() || retain > 1 {
            return Err(Error::Invalid);
        }
        control.check()?;
        call(p, r, |s| {
            let entries =
                s.list_linux_checked(parent.into(), after, cap as usize, retain == 1, &|| {
                    control.check()
                })?;
            // After this point the caller owns any returned references.
            count.write(write_page(dst, entries));
            Ok(())
        })
    })
}
