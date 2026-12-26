"""Exercise both clients against the same offline demo without mounting."""
from pathlib import Path
import subprocess
import tempfile

with tempfile.TemporaryDirectory() as tmp:
    volume = Path(tmp) / "参照 Volume"
    cli = "target/debug/backend-reference"
    subprocess.run([cli, "demo", volume], check=True)
    db = volume / "volume.sqlite"
    original = db.read_bytes()
    for program in ["target/abi", "target/bridge"]:
        subprocess.run([program, volume], check=True)
    assert subprocess.check_output([cli, "cat", volume, "hello.txt"]) == b"Hello from Rust-FSKit!\n"
    assert list(volume.iterdir()) == [db] and original == db.read_bytes()

    writable = Path(tmp) / "Writable"
    subprocess.run([cli, "demo", writable], check=True)
    subprocess.run(["target/bridge", writable, "--write"], check=True)
    subprocess.run(["target/abi", writable, "--write"], check=True)
    assert subprocess.check_output([cli, "cat", writable, "hello.txt"]) == b"replace"
