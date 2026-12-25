use super::{Key, guard, output};
use backend_fat16::{File, Image, parse_at};
use fs_core::{
    Error, Result,
    offload::{
        self, Completion, CompletionResult, CompletionStatus, MapAccess, MapRequest, MediumId,
        OperationKey, PackDecision, Session, SessionId,
    },
    routing::{Capabilities, Route},
};
use std::{collections::HashSet, ffi::c_void, io, ptr, slice};

pub struct Handle {
    session: Session,
    id: SessionId,
    medium: MediumId,
    geometry: Geometry,
    files: Vec<File>,
    draining: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Geometry {
    byte_len: u64,
    block_size: u64,
    physical_block_size: u64,
}

#[repr(C)]
pub struct FileInfo {
    node: Key,
    size: u64,
    kernel_read: u32,
    short_name: [u8; 11],
}

#[repr(C)]
pub struct Progress {
    next_offset: u64,
    remaining: u64,
}

type ReadAt = unsafe extern "C" fn(*mut c_void, u64, *mut u8, usize) -> i32;
type Pack = unsafe extern "C" fn(*mut c_void, u64, u64, u32) -> u32;

fn error(error: offload::Error) -> Error {
    use offload::Error as E;
    match error {
        E::ReadOnly => Error::ReadOnly,
        E::UserSpaceOnly => Error::Unsupported,
        E::PackerFull | E::TooManyOperations | E::NotDraining => Error::Busy,
        E::Draining
        | E::Closed
        | E::WrongSession
        | E::WrongMedium
        | E::UnknownItem
        | E::UnknownOperation
        | E::AlreadyCompleted => Error::Stale,
        E::InvalidRange | E::BeyondMedium | E::ArithmeticOverflow => Error::Range,
        _ => Error::Invalid,
    }
}

impl Handle {
    fn key(&self, item: Key, operation: u64) -> OperationKey {
        OperationKey {
            session: self.id,
            medium: self.medium,
            item: item.into(),
            id: operation,
        }
    }
}

unsafe fn read(
    callback: ReadAt,
    context: *mut c_void,
    offset: u64,
    buffer: &mut [u8],
) -> io::Result<()> {
    if unsafe { callback(context, offset, buffer.as_mut_ptr(), buffer.len()) } == 0 {
        Ok(())
    } else {
        Err(io::ErrorKind::UnexpectedEof.into())
    }
}

fn read_image(
    geometry: Geometry,
    medium: MediumId,
    read_at: ReadAt,
    context: *mut c_void,
) -> Result<Image> {
    let image = parse_at(
        geometry.byte_len,
        medium,
        geometry.block_size,
        geometry.physical_block_size,
        |offset, buffer| unsafe { read(read_at, context, offset, buffer) },
    )
    .map_err(|err| match err {
        backend_fat16::Error::Io(_) => Error::Io,
        backend_fat16::Error::Unrecognized | backend_fat16::Error::UnsupportedFatType => {
            Error::NoEntry
        }
        backend_fat16::Error::DirectoryUnsupported => Error::Unsupported,
        _ => Error::Invalid,
    })?;

    // The FSKit evaluation volume exposes the on-disk short names as
    // case-insensitive ASCII. Check that the same catalog can be published
    // during inspection and load.
    let mut names = HashSet::new();
    for file in &image.files {
        let name = file.short_name;
        let base = name[..8].trim_ascii_end();
        let extension = name[8..].trim_ascii_end();
        if base.is_empty()
            || name[base.len()..8].iter().any(|&byte| byte != b' ')
            || name[8 + extension.len()..].iter().any(|&byte| byte != b' ')
            || base
                .iter()
                .chain(extension)
                .any(|byte| !(33..=126).contains(byte) || b"\"*+,./:;<=>?[\\]|".contains(byte))
        {
            return Err(Error::Unsupported);
        }
        if !names.insert(name.map(|byte| byte.to_ascii_uppercase())) {
            return Err(Error::Invalid);
        }
    }
    Ok(image)
}

#[unsafe(no_mangle)]
pub extern "C" fn fs_fat16_inspect_v1(
    geometry: Geometry,
    read_at: Option<ReadAt>,
    context: *mut c_void,
) -> i32 {
    guard(|| {
        let read_at = read_at.ok_or(Error::Invalid)?;
        // The layout is discarded. There is no mount or persistent identity.
        read_image(geometry, [1; 16], read_at, context)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_offload_open_v1(
    geometry: Geometry,
    medium: *const [u8; 16],
    session_hi: u64,
    session_lo: u64,
    kernel_read: u32,
    read_at: Option<ReadAt>,
    context: *mut c_void,
    out: *mut *mut Handle,
    file_count: *mut u32,
) -> i32 {
    guard(|| unsafe {
        super::clear(file_count);
        output(out, || {
            let medium = *medium.as_ref().ok_or(Error::Invalid)?;
            let read_at = read_at.ok_or(Error::Invalid)?;
            if kernel_read > 1 || file_count.is_null() {
                return Err(Error::Invalid);
            }
            let Image { layout, files } = read_image(geometry, medium, read_at, context)?;
            let id = [session_hi, session_lo];
            let mut session = Session::new(id, layout, 65_536).map_err(error)?;
            let accepted = kernel_read == 1;
            let caps = Capabilities {
                handlers_supported: true,
                block_device: true,
                exclusive: accepted,
                read_only: true,
                verified_immutable_allocation: true,
                raw_bytes: true,
                passed_acceptance: accepted,
            };
            for file in &files {
                session
                    .bind_item(file.node, file.size, caps)
                    .map_err(error)?;
            }
            file_count.write(files.len() as u32);
            Ok(Box::into_raw(Box::new(Handle {
                session,
                id,
                medium,
                geometry,
                files,
                draining: false,
            })))
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_offload_verify_v1(
    handle: *mut Handle,
    read_at: Option<ReadAt>,
    context: *mut c_void,
) -> i32 {
    guard(|| {
        let handle = unsafe { handle.as_ref() }.ok_or(Error::Invalid)?;
        if handle.draining {
            return Err(Error::Stale);
        }
        let read_at = read_at.ok_or(Error::Invalid)?;
        let image = read_image(handle.geometry, handle.medium, read_at, context)?;
        if image.files != handle.files {
            return Err(Error::Stale);
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_offload_file_v1(
    handle: *mut Handle,
    index: u32,
    out: *mut FileInfo,
) -> i32 {
    guard(|| unsafe {
        output(out, || {
            let handle = handle.as_ref().ok_or(Error::Invalid)?;
            let file = handle.files.get(index as usize).ok_or(Error::NoEntry)?;
            Ok(FileInfo {
                node: Key {
                    id: file.node.id,
                    generation: file.node.generation,
                },
                size: file.size,
                kernel_read: u32::from(
                    handle.session.route(file.node).map_err(error)? == Route::KernelRead,
                ),
                short_name: file.short_name,
            })
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_offload_read_v1(
    handle: *mut Handle,
    node: Key,
    offset: u64,
    dst: *mut u8,
    length: usize,
    read_at: Option<ReadAt>,
    context: *mut c_void,
    out: *mut usize,
) -> i32 {
    guard(|| unsafe {
        output(out, || {
            let handle = handle.as_ref().ok_or(Error::Invalid)?;
            if handle.draining {
                return Err(Error::Stale);
            }
            let read_at = read_at.ok_or(Error::Invalid)?;
            let index = handle
                .files
                .binary_search_by_key(&node.id, |file| file.node.id)
                .map_err(|_| Error::Stale)?;
            let file = &handle.files[index];
            if file.node.generation != node.generation {
                return Err(Error::Stale);
            }
            if length == 0 {
                return Ok(0);
            }
            if dst.is_null() || length > fs_core::MAX_IO {
                return Err(Error::Invalid);
            }
            file.read(
                offset,
                slice::from_raw_parts_mut(dst, length),
                |offset, buffer| read(read_at, context, offset, buffer),
            )
            .map_err(|_| Error::Io)
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_offload_map_v1(
    handle: *mut Handle,
    node: Key,
    operation: u64,
    offset: i64,
    length: u64,
    pack: Option<Pack>,
    context: *mut c_void,
    out: *mut Progress,
) -> i32 {
    guard(|| unsafe {
        output(out, || {
            let handle = handle.as_mut().ok_or(Error::Invalid)?;
            let pack = pack.ok_or(Error::Invalid)?;
            let request = MapRequest {
                key: handle.key(node, operation),
                access: MapAccess::Read,
                offset,
                length,
            };
            let progress = handle
                .session
                .map(request, |extent| {
                    match pack(
                        context,
                        extent.logical_start(),
                        extent.physical_start(),
                        extent.length(),
                    ) {
                        1 => PackDecision::Accepted,
                        2 => PackDecision::AcceptedLast,
                        _ => PackDecision::Full,
                    }
                })
                .map_err(error)?;
            Ok(Progress {
                next_offset: progress.next_offset,
                remaining: progress.remaining,
            })
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_offload_complete_v1(
    handle: *mut Handle,
    node: Key,
    operation: u64,
    offset: i64,
    length: u64,
    status: i32,
    out: *mut u32,
) -> i32 {
    guard(|| unsafe {
        output(out, || {
            let handle = handle.as_mut().ok_or(Error::Invalid)?;
            let key = handle.key(node, operation);
            let status = if status == 0 {
                CompletionStatus::Success
            } else {
                CompletionStatus::Failed(status)
            };
            let completed = handle
                .session
                .complete(
                    key,
                    Completion {
                        offset,
                        length,
                        status,
                    },
                )
                .map_err(error)?;
            Ok(match completed {
                CompletionResult::Released => 1,
                CompletionResult::Duplicate => 2,
                CompletionResult::Untracked => 3,
            })
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_offload_drain_v1(handle: *mut Handle) -> i32 {
    guard(|| unsafe {
        let handle = handle.as_mut().ok_or(Error::Invalid)?;
        handle.session.begin_draining().map_err(error)?;
        handle.draining = true;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fs_offload_finish_v1(handle: *mut *mut Handle, out: *mut u64) -> i32 {
    guard(|| unsafe {
        output(out, || {
            let stored = handle.as_mut().ok_or(Error::Invalid)?;
            let session = stored.as_mut().ok_or(Error::Invalid)?;
            let count = session
                .session
                .confirm_os_quiesced(session.id, session.medium)
                .map_err(error)?;
            drop(Box::from_raw(*stored));
            *stored = ptr::null_mut();
            Ok(count as u64)
        })
    })
}
