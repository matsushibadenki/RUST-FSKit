"""Exercise save, rename and WAL recovery through a real Linux FUSE mount."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import random
import signal
import subprocess
import sys
import tempfile
from threading import Event
import time

from mount_linux import save, sync_dir, wait_mount


STAGES = (
    "before-file-sync",
    "after-file-sync",
    "before-rename-commit",
    "after-rename-commit",
    "after-directory-sync",
)
RENAME_GATES = {"before-rename-commit", "after-rename-commit"}
NEW_VISIBLE = {"after-rename-commit", "after-directory-sync"}
PAYLOAD_SIZES = (1, 4095, 4096, 65535, 65536, 65537, 131073)
TIMEOUT = 15


def require(condition, message):
    if not condition:
        raise AssertionError(message)


class FuseSession:
    def __init__(self, source, mountpoint, stage=None):
        self.source = source
        self.mountpoint = mountpoint
        self.stage = stage
        self.log = mountpoint.parent / "server.log"
        self.process = None

    def __enter__(self):
        env = os.environ.copy()
        env.pop("RUSTFSKIT_TEST_CRASH_STAGE", None)
        binary = "target/rustfs"
        if self.stage in RENAME_GATES:
            binary = "target/rustfs-crash-test"
            env["RUSTFSKIT_TEST_CRASH_STAGE"] = self.stage
        with self.log.open("wb") as log:
            self.process = subprocess.Popen(
                [binary, "--experimental-write", self.source, self.mountpoint],
                env=env, stderr=log,
            )
        try:
            wait_mount(self.process, self.mountpoint)
            # The temp mount path contains no spaces or mountinfo escapes.
            for line in Path("/proc/self/mountinfo").read_text().splitlines():
                fields, _, fs = line.partition(" - ")
                if fields.split()[4] == str(self.mountpoint):
                    self.filesystem_type = fs.split()[0]
                    require(self.filesystem_type.split(".")[0] == "fuse", line)
                    return self
            raise RuntimeError("FUSE mount missing in mountinfo")
        except BaseException:
            self.__exit__(*sys.exc_info())
            raise

    def crash(self):
        require(self.process.poll() is None, "server exited before fault injection")
        self.process.kill()
        require(self.process.wait(timeout=TIMEOUT) == -signal.SIGKILL, "expected SIGKILL")

    def wait_for_commit_gate(self, client):
        marker = f"RUSTFSKIT_CRASH_READY {self.stage}\n"
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            if marker in self.log.read_text():
                return
            require(self.process.poll() is None, "server exited before the commit gate")
            require(client.poll() is None, "rename returned before the commit gate")
            time.sleep(0.004)
        raise TimeoutError("server did not reach the rename commit gate")

    def __exit__(self, exc_type, exc, traceback):
        process = self.process
        if process is None:
            return
        try:
            if exc_type is not None:
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=TIMEOUT)
                with self.log.open() as log:
                    print(log.read(), file=sys.stderr, end="")
                # A failed run still owns this mountpoint inside its temp dir.
                subprocess.run(["fusermount3", "-uz", self.mountpoint],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                               timeout=TIMEOUT)
            else:
                already_dead = process.poll() is not None
                if already_dead:
                    require(process.returncode == -signal.SIGKILL, "unexpected server termination")
                subprocess.run(["fusermount3", "-u", self.mountpoint], check=True, timeout=TIMEOUT)
                if not already_dead:
                    require(process.wait(timeout=TIMEOUT) == 0, "normal unmount failed")
                require(not os.path.ismount(self.mountpoint), "mountpoint still mounted")
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=TIMEOUT)
                subprocess.run(["fusermount3", "-uz", self.mountpoint],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                               timeout=TIMEOUT)
            self.process = None


def replace_with_reader(pending, document, old, new):
    """Observe the pathname during replacement and keep a pre-rename fd open."""
    entered = Event()
    stop = Event()

    def read_path():
        while not stop.is_set():
            require(document.read_bytes() in (old, new), "reader saw torn replacement")
            entered.set()

    with document.open("rb") as old_fd, ThreadPoolExecutor(max_workers=1) as executor:
        reader = executor.submit(read_path)
        try:
            if not entered.wait(timeout=TIMEOUT):
                if reader.done():
                    reader.result()
                raise TimeoutError("concurrent reader did not start")
            os.replace(pending, document)
            require(document.read_bytes() == new, "new pathname returned the wrong bytes")
            require(old_fd.read() == old, "previously open fd lost its contents")
            require(os.fstat(old_fd.fileno()).st_nlink == 0, "old inode still has a name")
        finally:
            stop.set()
            reader.result(timeout=TIMEOUT)


def crash_while_renaming(session, pending, document):
    client = subprocess.Popen(
        [sys.executable, "-c", "import os, sys; os.replace(sys.argv[1], sys.argv[2])",
         pending, document],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        session.wait_for_commit_gate(client)
        session.crash()
        require(client.wait(timeout=TIMEOUT) != 0, "crashed server acknowledged rename")
    finally:
        if client.poll() is None:
            client.kill()
            client.wait(timeout=TIMEOUT)


def verify_names(directory, expected):
    require(set(os.listdir(directory)) == expected, "unexpected directory contents")


def cycle(source, mountpoint, stage, directory, old, new):
    document, pending = directory / "document", directory / "pending"
    with FuseSession(source, mountpoint, stage) as session:
        require(document.read_bytes() == old, "starting version changed")
        verify_names(directory, {"document"})
        if stage == "before-file-sync":
            pending.write_bytes(new)
            session.crash()
        else:
            save(pending, new)
            sync_dir(directory)
            if stage in RENAME_GATES:
                crash_while_renaming(session, pending, document)
            else:
                if stage == "after-directory-sync":
                    replace_with_reader(pending, document, old, new)
                    sync_dir(directory)
                session.crash()

    require((source / "volume.sqlite-wal").is_file(), "crash left no WAL to recover")
    with FuseSession(source, mountpoint):
        if stage in NEW_VISIBLE:
            verify_names(directory, {"document"})
            require(document.read_bytes() == new, "committed replacement lost on recovery")
        else:
            require(document.read_bytes() == old, "uncommitted replacement changed destination")
            if stage == "before-file-sync":
                # An unsynced temp file may be absent or a prefix.
                if pending.exists():
                    require(new.startswith(pending.read_bytes()), "unsynced file contains alien bytes")
                    pending.unlink()
                save(pending, new)
            else:
                verify_names(directory, {"document", "pending"})
                require(pending.read_bytes() == new, "synced temporary file lost on recovery")
            replace_with_reader(pending, document, old, new)
            sync_dir(directory)
        verify_names(directory, {"document"})
        require(document.read_bytes() == new, "incorrect final version")
    require(not (source / "volume.sqlite-wal").exists(), "normal unmount did not checkpoint WAL")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cycles", type=int, default=1000)
    args = parser.parse_args()
    if args.cycles < 1:
        parser.error("--cycles must be positive")
    started = datetime.now(timezone.utc)
    start = time.monotonic()
    counts = Counter()
    print(f"START {started.isoformat()} cycles={args.cycles} uid={os.geteuid()} kernel={os.uname().release}", flush=True)
    with tempfile.TemporaryDirectory(prefix="rustfskit-a06-") as tmp:
        root = Path(tmp)
        source, mountpoint = root / "volume", root / "mnt"
        mountpoint.mkdir(mode=0o700)
        subprocess.run(["target/debug/backend-reference", "demo", source], check=True, timeout=TIMEOUT)
        directory = mountpoint / "workspace"
        old = b"starting document"
        with FuseSession(source, mountpoint) as session:
            filesystem_type = session.filesystem_type
            directory.mkdir()
            save(directory / "document", old)
            sync_dir(directory)
        for index in range(args.cycles):
            stage = STAGES[index % len(STAGES)]
            new = random.Random(index).randbytes(PAYLOAD_SIZES[index % len(PAYLOAD_SIZES)])
            try:
                cycle(source, mountpoint, stage, directory, old, new)
            except Exception as error:
                raise RuntimeError(f"cycle {index+1}/{args.cycles} ({stage}) failed") from error
            counts[stage] += 1
            old = new
            if (index + 1) % 50 == 0 or index + 1 == args.cycles:
                print(f"PASS {index+1}/{args.cycles} elapsed={time.monotonic()-start:.1f}s", flush=True)
        final = subprocess.check_output(
            ["target/debug/backend-reference", "cat", source, "workspace/document"], timeout=TIMEOUT,
        )
        require(final == old, "last version differs when opened directly after clean unmount")
    report = {
        "requested": args.cycles,
        "passed": sum(counts.values()),
        "failed": 0,
        "sigkill": sum(counts.values()),
        "successful_mounts": 1 + 2 * sum(counts.values()),
        "stages": dict(counts),
        "seconds": round(time.monotonic() - start, 2),
        "started_utc": started.isoformat(),
        "kernel": os.uname().release,
        "machine": os.uname().machine,
        "uid": os.geteuid(),
        "mount_type": filesystem_type,
    }
    print(json.dumps(report, sort_keys=True), flush=True)


if __name__ == "__main__":
    main()
