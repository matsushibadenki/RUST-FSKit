"""Exercise deadlines, kernel interrupts and shutdown on disposable Linux mounts."""
import errno
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import time

CLIENT = """
import errno
import mmap
import os
from pathlib import Path
import signal
import sys

def on_signal(_signal, _frame):
    raise InterruptedError(errno.EINTR, 'test interruption')

signal.signal(signal.SIGUSR1, on_signal)
root = Path(sys.argv[1])
try:
    if sys.argv[2] == 'read':
        # Buffered reads can become kernel read-ahead requests which have no
        # requesting task to interrupt. Use a foreground direct read here.
        fd = os.open(root / 'hello.txt', os.O_RDONLY | os.O_DIRECT)
        try:
            with mmap.mmap(-1, 4096) as page:
                size = os.readv(fd, [page])
                assert page[:size] == b'Hello from Rust-FSKit!\\n'
        finally:
            os.close(fd)
    elif sys.argv[2] in ('readdir', 'readdirplus'):
        assert 'hello.txt' in os.listdir(root)
    elif sys.argv[2] == 'lookup':
        assert (root / 'hello.txt').stat().st_size == 23
    elif sys.argv[2] == 'getattr':
        fd = os.open(root / 'hello.txt', os.O_RDONLY)
        try:
            assert os.fstat(fd).st_size == 23
        finally:
            os.close(fd)
    elif sys.argv[2] == 'getxattr':
        assert os.getxattr(root / 'attrs' / 'fixture', 'user.rustfs.test') == bytes([0, 255]) + b'test'
    elif sys.argv[2] == 'listxattr':
        assert os.listxattr(root / 'attrs' / 'fixture') == ['user.rustfs.test']
    else:
        raise AssertionError(sys.argv[2])
except OSError as error:
    print(error.errno)
else:
    print(0)
"""


def wait_mount(process, mountpoint):
    # Detect readiness without issuing a root GETATTR to the adapter.
    end = time.monotonic() + 8
    while time.monotonic() < end:
        with open('/proc/self/mountinfo') as mounts:
            if any(line.split()[4] == str(mountpoint) for line in mounts):
                return
        assert process.poll() is None, 'mount process exited during setup'
        time.sleep(0.02)
    raise AssertionError('FUSE mount did not appear')


def marker(server, expected):
    end = time.monotonic() + 8
    lines = []
    while time.monotonic() < end:
        if not select.select([server.stderr], [], [], max(0, end - time.monotonic()))[0]:
            break
        line = server.stderr.readline().decode().strip()
        if not line:
            break
        lines.append(line)
        if line == expected:
            return
    raise AssertionError((expected, lines, server.poll()))


def check(root, operation, action):
    volume, mount = root / 'volume', root / 'mount'
    mount.mkdir()
    cli = 'target/debug/backend-reference'
    subprocess.run([cli, 'demo', volume], check=True, capture_output=True)
    if operation in ('getxattr', 'listxattr'):
        source = root / 'source'
        source.mkdir()
        fixture = source / 'fixture'
        fixture.write_bytes(b'fixture')
        os.setxattr(fixture, 'user.rustfs.test', b'\x00\xfftest')
        subprocess.run([cli, 'import', volume, source, 'attrs'], check=True, capture_output=True)
    limit = '350' if action == 'deadline' else '8000'
    # A zero attribute cache timeout forces fstat to request GETATTR.
    mode = ['--experimental-write'] if action == 'shutdown' or operation == 'getattr' else []
    server = subprocess.Popen(
        ['target/rustfs-read-control', *mode, '--request-timeout-ms', limit, volume, mount],
        env={**os.environ, 'RUSTFS_TEST_PAUSE': operation}, stderr=subprocess.PIPE, bufsize=0,
    )
    client = None
    try:
        wait_mount(server, mount)
        client = subprocess.Popen([sys.executable, '-c', CLIENT, str(mount), operation],
                                  stdout=subprocess.PIPE, text=True)
        marker(server, f'paused {operation}')
        if action == 'interrupt':
            client.send_signal(signal.SIGUSR1)
        elif action == 'shutdown':
            server.send_signal(signal.SIGTERM)
        expected = errno.ETIMEDOUT if action == 'deadline' else errno.ECANCELED
        marker(server, f'stopped {operation} {expected}')
        if operation == 'lookup':
            marker(server, 'lookup refs 0')
        output, _ = client.communicate(timeout=8)
        assert client.returncode == 0, client.returncode
        observed = int(output)
        if action == 'deadline':
            assert observed == errno.ETIMEDOUT, observed
        elif action == 'interrupt':
            assert observed == errno.EINTR, observed
        else:
            assert observed in (errno.EINTR, errno.EIO, errno.ENOTCONN), observed
        if action != 'shutdown':
            retry = subprocess.run([sys.executable, '-c', CLIENT, str(mount), operation],
                                   check=True, capture_output=True, text=True, timeout=8)
            assert retry.stdout.strip() == '0', retry
            subprocess.run(['fusermount3', '-u', mount], check=True, timeout=8)
        assert server.wait(timeout=8) == 0, server.stderr.read()
        assert not os.path.ismount(mount)
        assert len(list(volume.iterdir())) == 1, list(volume.iterdir())
        subprocess.run([cli, 'check', volume], capture_output=True, check=True, timeout=8)
        print(f'{operation}: {action}, unmounted and reopened', flush=True)
    finally:
        if client is not None and client.poll() is None:
            client.kill()
            client.wait(timeout=8)
        if server.poll() is None:
            server.kill()
            server.wait(timeout=8)
        if os.path.ismount(mount):
            subprocess.run(['fusermount3', '-uz', mount], check=True, timeout=8)


if __name__ == '__main__':
    for operation, action in [('read', 'interrupt'), ('readdir', 'deadline'),
                              ('readdirplus', 'interrupt'), ('read', 'shutdown'),
                              ('lookup', 'interrupt'), ('lookup', 'shutdown'),
                              ('getattr', 'deadline'), ('getxattr', 'interrupt'),
                              ('listxattr', 'deadline')]:
        with tempfile.TemporaryDirectory(prefix='rustfskit-control-') as temp:
            check(Path(temp), operation, action)
