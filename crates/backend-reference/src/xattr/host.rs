use super::{XATTR_LIMIT, XattrNamespace, names};
use crate::{OperationControl, Reference, sql};
use fs_core::{Error, Node, Result};
use rusqlite::{Connection, params};
use rustix::{
    fs::{self, XattrFlags},
    io::Errno,
};
use std::os::fd::BorrowedFd;

#[cfg(target_os = "linux")]
const HOST_NAMESPACE: XattrNamespace = XattrNamespace::LinuxUser;
#[cfg(target_os = "macos")]
const HOST_NAMESPACE: XattrNamespace = XattrNamespace::Darwin;

/// Insert attributes into a newly created node inside the import transaction.
/// Its final mode may be read-only, so the ordinary edit permission check does not apply.
pub(crate) fn import_from_host(
    db: &Connection,
    node: u64,
    fd: BorrowedFd<'_>,
    control: &OperationControl,
) -> Result<()> {
    control.check()?;
    let size = match fs::flistxattr_query(fd).map_err(host_error) {
        Ok(0) | Err(Error::Unsupported) => return Ok(()),
        result => result?,
    };
    if size > XATTR_LIMIT {
        return Err(Error::TooLarge);
    }
    let mut list = vec![0; size];
    if fs::flistxattr(fd, list.as_mut_slice()).map_err(read_error)? != size {
        return Err(Error::Busy);
    }
    let list = list.strip_suffix(&[0]).ok_or(Error::Io)?;
    let mut insert = sql(db.prepare_cached("INSERT INTO xattrs(node,name,value) VALUES(?,?,?)"))?;
    let mut value = Vec::new();
    for name in list.split(|&byte| byte == 0) {
        control.check()?;
        match HOST_NAMESPACE.validate(name) {
            Ok(()) => (),
            Err(Error::Unsupported) => continue,
            Err(error) => return Err(error),
        }
        let bytes = read_value(fd, name, &mut value).map_err(|error| match error {
            Error::NoAttribute => Error::Busy,
            error => error,
        })?;
        sql(insert.execute(params![node, name, bytes]))?;
    }
    Ok(())
}

pub(crate) fn export_to_host(
    volume: &Reference,
    node: Node,
    fd: BorrowedFd<'_>,
    control: &OperationControl,
) -> Result<()> {
    control.check()?;
    // Enumerate the full reference namespace so Darwin-only attributes cannot
    // silently disappear when exporting to a Linux host.
    let namespace = XattrNamespace::Darwin;
    let list = volume.list_xattrs(node, namespace)?;
    let mut actual = Vec::new();
    for name in names(&list) {
        control.check()?;
        HOST_NAMESPACE.validate(name)?;
        let value = volume.get_xattr(node, namespace, name)?;
        fs::fsetxattr(fd, name, &value, XattrFlags::CREATE).map_err(host_error)?;
        if read_value(fd, name, &mut actual)? != value {
            return Err(Error::Unsupported);
        }
    }
    Ok(())
}

fn read_value<'a>(fd: BorrowedFd<'_>, name: &[u8], buffer: &'a mut Vec<u8>) -> Result<&'a [u8]> {
    let size = fs::fgetxattr_query(fd, name).map_err(host_error)?;
    if size > XATTR_LIMIT {
        return Err(Error::TooLarge);
    }
    // A zero-length buffer would query the size again, even for an empty value.
    buffer.resize(size.max(1), 0);
    if fs::fgetxattr(fd, name, buffer.as_mut_slice()).map_err(read_error)? != size {
        return Err(Error::Busy);
    }
    Ok(&buffer[..size])
}

fn read_error(error: Errno) -> Error {
    match error {
        Errno::RANGE => Error::Busy,
        error => host_error(error),
    }
}

fn host_error(error: Errno) -> Error {
    match error {
        Errno::ACCESS | Errno::PERM => Error::Denied,
        Errno::EXIST => Error::Exists,
        Errno::INVAL => Error::Invalid,
        Errno::NOSPC | Errno::DQUOT => Error::NoSpace,
        Errno::RANGE | Errno::TOOBIG => Error::TooLarge,
        Errno::NOTSUP | Errno::NOSYS => Error::Unsupported,
        #[cfg(target_os = "macos")]
        Errno::OPNOTSUPP => Error::Unsupported,
        #[cfg(target_os = "macos")]
        Errno::NOATTR => Error::NoAttribute,
        #[cfg(target_os = "linux")]
        Errno::NODATA => Error::NoAttribute,
        _ => Error::Io,
    }
}
