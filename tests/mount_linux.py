"""Test import and P2 through the Linux kernel on a disposable reference volume."""
import ctypes
import errno
import os
import random
import struct
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import subprocess
import tempfile
from threading import Barrier
import time


def wait_mount(process, mountpoint):
    for _ in range(150):
        if os.path.ismount(mountpoint):
            return
        if process.poll() is not None:
            raise RuntimeError(f"mount exited with status {process.returncode}")
        time.sleep(0.02)
    raise RuntimeError("FUSE mount did not appear")


def save(path, data):
    with path.open("xb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())


def sync_dir(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def expect_errno(expected, operation, *args):
    try:
        operation(*args)
    except OSError as error:
        assert error.errno == expected, (error.errno, expected)
    else:
        raise AssertionError(f"{operation} unexpectedly succeeded")


def check_xattr_buffers(path, name, value):
    libc = ctypes.CDLL(None, use_errno=True)
    getxattr = libc.getxattr
    getxattr.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t)
    getxattr.restype = ctypes.c_ssize_t
    listxattr = libc.listxattr
    listxattr.argtypes = (ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t)
    listxattr.restype = ctypes.c_ssize_t
    encoded = os.fsencode(path)
    tiny = ctypes.create_string_buffer(1)
    assert getxattr(encoded, name, None, 0) == len(value)
    assert getxattr(encoded, name, tiny, 1) == -1 and ctypes.get_errno() == errno.ERANGE
    assert listxattr(encoded, None, 0) == len(name) + 1
    assert listxattr(encoded, tiny, 1) == -1 and ctypes.get_errno() == errno.ERANGE


class Timespec(ctypes.Structure):
    _fields_ = [("seconds", ctypes.c_long), ("nanos", ctypes.c_long)]


def change_time(path, atime, mtime):
    libc = ctypes.CDLL(None, use_errno=True)
    utimensat = libc.utimensat
    utimensat.argtypes = (
        ctypes.c_int, ctypes.c_char_p, ctypes.POINTER(Timespec), ctypes.c_int
    )
    utimensat.restype = ctypes.c_int
    times = (Timespec * 2)(Timespec(*atime), Timespec(*mtime))
    if utimensat(-100, os.fsencode(path), times, 0) != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), path)


def timestamp_smoke(path):
    save(path, b"timestamp fixture")
    first_atime, exact_mtime = -123_456_789, 1_701_234_567_987_654_321
    os.utime(path, ns=(first_atime, exact_mtime))
    st = path.stat()
    assert (st.st_atime_ns, st.st_mtime_ns) == (first_atime, exact_mtime)
    omit, now = (0, (1 << 30) - 2), (0, (1 << 30) - 1)
    change_time(path, omit, (1_700_000_000, 123))
    st = path.stat()
    assert (st.st_atime_ns, st.st_mtime_ns) == (first_atime, 1_700_000_000_000_000_123)
    before = time.time_ns()
    change_time(path, now, omit)
    after = time.time_ns()
    st = path.stat()
    assert before <= st.st_atime_ns <= after
    assert st.st_mtime_ns == 1_700_000_000_000_000_123
    # Reading data must not silently change an explicitly stored access time.
    assert path.read_bytes() == b"timestamp fixture"
    assert path.stat().st_atime_ns == st.st_atime_ns
    with path.open("rb") as stream:
        os.fsync(stream.fileno())
    return st.st_atime_ns, st.st_mtime_ns


def get_page(fd):
    libc = ctypes.CDLL(None, use_errno=True)
    getdents = libc.getdents64
    getdents.argtypes = (ctypes.c_int, ctypes.c_void_p, ctypes.c_size_t)
    getdents.restype = ctypes.c_ssize_t
    buf = ctypes.create_string_buffer(512)
    count = getdents(fd, buf, len(buf))
    if count < 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))
    entries = []
    position = 0
    entry_header = struct.Struct("=QqHB")
    while position < count:
        inode, cookie, length, _ = entry_header.unpack_from(buf, position)
        assert entry_header.size < length <= count - position
        name = buf[position + entry_header.size:position + length].split(b"\0", 1)[0]
        if name not in (b".", b".."):
            entries.append((inode, cookie, os.fsdecode(name)))
        position += length
    return count, entries


def concurrent_directory_smoke(directory):
    directory.mkdir()
    names = [f"file-{index:04d}-{'x' * 56}" for index in range(410)]
    shuffled = names[:]
    random.Random(42).shuffle(shuffled)
    for name in shuffled:
        save(directory / name, b"listing fixture")

    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
    try:
        _, prefix = get_page(fd)
        assert len(prefix) >= 2 and len(prefix) < len(names)
        _, cookie, cursor_name = prefix[-1]
        previously_seen = prefix[0][2]
        prefix_names = {item[2] for item in prefix}
        unseen = [name for name in names if name not in prefix_names]
        later_removed, later_renamed = unseen[:2]

        def mutate():
            # Remove the exact resume anchor, rename already returned and
            # not-yet-returned items, and add a new inode in this stream.
            (directory / cursor_name).unlink()
            (directory / previously_seen).rename(directory / "zzz-already-enumerated")
            (directory / later_removed).unlink()
            (directory / later_renamed).rename(directory / "aaa-renamed-before-enumeration")
            save(directory / "created-between-pages", b"new")

        with ThreadPoolExecutor(max_workers=1) as pool:
            pool.submit(mutate).result(timeout=10)
        assert os.lseek(fd, cookie, os.SEEK_SET) == cookie
        entries = prefix.copy()
        while True:
            used, page = get_page(fd)
            if not used:
                break
            entries.extend(page)
        inodes = [item[0] for item in entries]
        observed_names = [item[2] for item in entries]
        assert len(inodes) == len(set(inodes)), "an inode appeared twice"
        assert len(observed_names) == len(set(observed_names)), "a name appeared twice"
        expected = set(names) - {later_removed, later_renamed}
        expected |= {"aaa-renamed-before-enumeration", "created-between-pages"}
        assert set(observed_names) == expected, (expected - set(observed_names), set(observed_names) - expected)
        assert set(os.listdir(directory)) == expected - {
            cursor_name, previously_seen
        } | {"zzz-already-enumerated"}
    finally:
        os.close(fd)


def descriptor_smoke(directory):
    directory.mkdir()
    original = directory / "private"
    renamed = directory.with_name("renamed")
    fd = os.open(original, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o000)
    try:
        assert os.fstat(fd).st_mode & 0o777 == 0
        expect_errno(errno.EACCES, os.open, original, os.O_RDONLY)
        assert os.write(fd, b"before truncate") == 15
        directory.rename(renamed)
        old_path = renamed / original.name
        old_path.unlink()
        save(old_path, b"new inode")
        assert os.fstat(fd).st_nlink == 0
        assert os.fstat(fd).st_ino != old_path.stat().st_ino
        os.ftruncate(fd, 3)
        os.ftruncate(fd, 8)
        assert os.pread(fd, 8, 0) == b"bef" + b"\0" * 5
        assert old_path.read_bytes() == b"new inode"
    finally:
        os.close(fd)

    path = renamed / "chmod-after-open"
    save(path, b"abcdef")
    with path.open("r+b", buffering=0) as opened:
        path.chmod(0o400)
        expect_errno(errno.EACCES, os.truncate, path, 1)
        opened.truncate(2)
        opened.truncate(6)
    assert path.read_bytes() == b"ab" + b"\0" * 4

    path = renamed / "exclusive"
    start = Barrier(2, timeout=10)

    def try_create(content):
        start.wait()
        try:
            save(path, content)
        except FileExistsError:
            return None
        return content

    with ThreadPoolExecutor(max_workers=2) as pool:
        winners = [value for value in pool.map(try_create, (b"first", b"second")) if value]
    assert len(winners) == 1 and path.read_bytes() == winners[0]


def main():
    with tempfile.TemporaryDirectory(prefix="rustfskit-p2-") as tmp:
        root = Path(tmp)
        source, mountpoint = root / "volume", root / "mount"
        mountpoint.mkdir(mode=0o700)
        subprocess.run(["target/debug/backend-reference", "demo", source], check=True)
        fixture = root / "fixture"
        fixture.mkdir()
        name = "カ\u3099📁"
        sparse = fixture / name
        sparse_offset = (1 << 32) + 65535
        with sparse.open("wb") as stream:
            stream.seek(sparse_offset)
            stream.write(b"imported")
            stream.truncate(sparse_offset + 12)
        imported_tag = b"user.rustfskit.imported"
        os.setxattr(fixture, imported_tag, b"")
        os.setxattr(sparse, imported_tag, b"import\0\xff\x80")
        imported_times = (1_700_000_000_123_456_789, 1_700_000_100_987_654_321)
        os.utime(sparse, ns=imported_times)
        subprocess.run(
            ["target/debug/backend-reference", "import", source, fixture, "captured"],
            check=True,
        )
        process = None

        def mount(writable=True):
            nonlocal process
            options = ["--experimental-write"] if writable else []
            process = subprocess.Popen(["target/rustfs", *options, source, mountpoint])
            wait_mount(process, mountpoint)

        def eject(crash=False):
            nonlocal process
            if crash:
                process.kill()
                assert process.wait(timeout=10) < 0
            subprocess.run(["fusermount3", "-u", mountpoint], check=True)
            if not crash:
                assert process.wait(timeout=10) == 0
            process = None

        try:
            mount()
            assert os.statvfs(mountpoint).f_bavail > 0
            imported = mountpoint / "captured" / "ガ📁"
            assert os.listdir(imported.parent) == [name]
            st = imported.stat()
            assert st.st_size == sparse_offset + 12
            assert (st.st_atime_ns, st.st_mtime_ns) == imported_times
            assert os.getxattr(imported.parent, imported_tag) == b""
            assert os.getxattr(imported, imported_tag) == b"import\0\xff\x80"
            with imported.open("rb") as stream:
                stream.seek(sparse_offset - 1)
                assert stream.read() == b"\0imported\0\0\0\0"
            timestamp_path = mountpoint / "timestamps"
            expected_times = timestamp_smoke(timestamp_path)
            concurrent_directory_smoke(mountpoint / "concurrent")
            descriptor_smoke(mountpoint / "descriptor")
            directory = mountpoint / "workspace"
            directory.mkdir()
            current, pending = directory / "document", directory / "pending"
            save(current, b"original")
            save(pending, b"replacement")
            tag = b"user.rustfskit.test"
            old_tag = b"old\0\xff"
            new_tag = b"new\0\x80"
            os.setxattr(current, tag, old_tag, os.XATTR_CREATE)
            os.setxattr(pending, tag, b"", os.XATTR_CREATE)
            assert os.getxattr(pending, tag) == b""
            expect_errno(errno.EEXIST, os.setxattr, pending, tag, b"x", os.XATTR_CREATE)
            expect_errno(errno.ENODATA, os.setxattr, pending, b"user.absent", b"x", os.XATTR_REPLACE)
            expect_errno(errno.EOPNOTSUPP, os.setxattr, pending, b"other.test", b"x")
            os.setxattr(pending, tag, new_tag, os.XATTR_REPLACE)
            assert os.listxattr(pending) == [tag.decode()]
            check_xattr_buffers(pending, tag, new_tag)
            os.setxattr(directory, tag, b"directory")
            with current.open("r+b", buffering=0) as old:
                os.replace(pending, current)
                sync_dir(directory)
                assert current.read_bytes() == b"replacement"
                assert old.read() == b"original"
                assert os.getxattr(old.fileno(), tag) == old_tag
                assert os.getxattr(current, tag) == new_tag
                assert os.fstat(old.fileno()).st_nlink == 0
                old.seek(0)
                old.write(b"changed!")
                os.fsync(old.fileno())
                assert current.read_bytes() == b"replacement"
            with current.open("r+b", buffering=0) as current_fd:
                current_fd.truncate(3)
                current_fd.truncate(6)
                os.fsync(current_fd.fileno())
            assert current.read_bytes() == b"rep\0\0\0"
            # A saved temporary file survives. The destination is unchanged before rename.
            save(pending, b"durable replacement")
            final_tag = bytes(range(256)) * 256
            os.setxattr(pending, tag, final_tag)
            with pending.open("rb") as pending_fd:
                os.fsync(pending_fd.fileno())
            eject(crash=True)
            assert (source / "volume.sqlite-wal").is_file()
            mount()
            assert current.read_bytes() == b"rep\0\0\0"
            assert pending.read_bytes() == b"durable replacement"
            assert os.getxattr(pending, tag) == final_tag
            assert os.getxattr(current, tag) == new_tag
            os.replace(pending, current)
            sync_dir(directory)
            eject(crash=True)
            assert (source / "volume.sqlite-wal").is_file()
            mount()
            assert current.read_bytes() == b"durable replacement"
            assert not pending.exists()
            assert os.getxattr(current, tag) == final_tag
            assert os.getxattr(directory, tag) == b"directory"
            os.removexattr(directory, tag)
            expect_errno(errno.ENODATA, os.getxattr, directory, tag)
            expect_errno(errno.ENODATA, os.removexattr, directory, tag)
            assert os.listxattr(directory) == []
            eject()
            mount(writable=False)
            assert (mountpoint / "renamed" / "chmod-after-open").read_bytes() == b"ab" + b"\0" * 4
            times = timestamp_path.stat()
            assert (times.st_atime_ns, times.st_mtime_ns) == expected_times
            expect_errno(errno.EROFS, os.utime, timestamp_path, (0, 0))
            assert os.getxattr(current, tag) == final_tag
            assert os.listxattr(current) == [tag.decode()]
            assert os.listxattr(directory) == []
            expect_errno(errno.EROFS, os.setxattr, current, tag, b"blocked")
            expect_errno(errno.EROFS, os.removexattr, current, tag)
            eject()
            assert not (source / "volume.sqlite-wal").exists()
            data = subprocess.check_output(
                ["target/debug/backend-reference", "cat", source, "workspace/document"]
            )
            assert data == b"durable replacement"
            print("Kernel FUSE save, replacement, retained handle, persistent xattrs and two SIGKILL recoveries OK")
            print("Kernel FUSE nanosecond times and concurrent directory resume OK")
            print("Kernel FUSE exclusive create, retained descriptor and truncate after chmod OK")
        finally:
            if process is not None:
                if os.path.ismount(mountpoint):
                    subprocess.run(["fusermount3", "-uz", mountpoint], check=False)
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=10)


if __name__ == "__main__":
    main()
