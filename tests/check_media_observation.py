"""Check public IOMedia properties on a disposable disk image without mounting it."""

from contextlib import contextmanager
import errno
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys
import tempfile


@contextmanager
def image_devices(image, mode, *, partitioned):
    result = subprocess.check_output(
        ["hdiutil", "attach", "-nomount", "-plist", mode, image]
    )
    entries = plistlib.loads(result)["system-entities"]
    names = [
        entry["dev-entry"]
        for entry in entries
        if re.fullmatch(r"/dev/disk[0-9]+(?:s[0-9]+)?", entry.get("dev-entry", ""))
    ]
    whole = [name for name in names if re.fullmatch(r"/dev/disk[0-9]+", name)]
    try:
        if len(whole) != 1 or (len(names) > 1) != partitioned or any(
            name != whole[0] and not name.startswith(whole[0] + "s") for name in names
        ):
            raise RuntimeError(f"Expected one image and its partitions, got {names}")
        yield whole[0], names
    finally:
        for device in whole:
            subprocess.run(["hdiutil", "detach", device], check=True)


def observe(device, expected):
    bsd_name = Path(device).name
    result = subprocess.check_output(
        ["target/bridge", "--media-observation", bsd_name, expected], text=True
    ).strip()
    print(result, flush=True)
    return result


def check_device_open(whole, devices):
    # Ask an independent process to open only the nodes allocated to this
    # image. No reads or writes are sent to any device.
    open_only = """
import os, sys
try:
    fd = os.open(sys.argv[1], int(sys.argv[2]) | os.O_NONBLOCK)
except OSError as error:
    sys.exit(error.errno)
os.close(fd)
"""
    raw = ["/dev/r" + Path(device).name for device in devices]

    def probe():
        return {
            (device, access): subprocess.run(
                [sys.executable, "-c", open_only, device, str(flags)], timeout=10
            ).returncode
            for device in devices + raw
            for access, flags in [("read", os.O_RDONLY), ("write", os.O_RDWR)]
        }

    before = probe()
    for node in ["/dev/r" + Path(whole).name, whole]:
        for access, flags in [("read", os.O_RDONLY), ("write", os.O_RDWR)]:
            try:
                fd = os.open(node, flags | os.O_EXLOCK | os.O_NONBLOCK)
            except OSError as error:
                print(f"{node} {access} O_EXLOCK: {errno.errorcode.get(error.errno, error.errno)}",
                      flush=True)
                continue
            try:
                locked = probe()
            finally:
                os.close(fd)
            after = probe()
            print(f"{node} {access} O_EXLOCK acquired", flush=True)
            for (device, operation), outcome in before.items():
                key = (device, operation)
                results = [
                    errno.errorcode.get(code, str(code)) if code else "OK"
                    for code in (outcome, locked[key], after[key])
                ]
                print(f"{device} {operation} (before / O_EXLOCK / after): {' / '.join(results)}",
                      flush=True)
            reader = "/dev/r" + Path(next((item for item in devices if item != whole), whole)).name
            existing = os.open(reader, os.O_RDONLY | os.O_NONBLOCK)
            try:
                try:
                    exclusive = os.open(node, flags | os.O_EXLOCK | os.O_NONBLOCK)
                except OSError as error:
                    observed = errno.errorcode.get(error.errno, error.errno)
                else:
                    os.close(exclusive)
                    observed = "OK"
                print(f"{node} O_EXLOCK with existing {reader} reader: {observed}", flush=True)
            finally:
                os.close(existing)
            return
    print("Ordinary opens:", {key: errno.errorcode.get(code, code) for key, code in before.items()},
          flush=True)


def create_image(image, layout):
    subprocess.run(
        [
            "hdiutil", "create", "-size", "64m", "-layout", layout,
            "-fs", "MS-DOS", "-volname", "RUSTFSKIT", "-type", "UDIF", image,
        ],
        check=True,
    )


with tempfile.TemporaryDirectory(prefix="rustfskit-media-") as directory:
    image = Path(directory) / "evaluation.dmg"
    create_image(image, "GPTSPUD")
    with image_devices(image, "-readonly", partitioned=True) as (disk, devices):
        ids = {observe(device, "read-only").rsplit(" ", 1)[-1] for device in devices}
        assert len(ids) == 1 and all(value.isdecimal() for value in ids), ids
    observe(disk, "missing")
    with image_devices(image, "-readwrite", partitioned=True) as (disk, devices):
        for device in devices:
            observe(device, "writable")
        check_device_open(disk, devices)

    print("Checking the device lock on a separate unpartitioned image", flush=True)
    image = Path(directory) / "unpartitioned.dmg"
    create_image(image, "NONE")
    with image_devices(image, "-readwrite", partitioned=False) as (disk, devices):
        check_device_open(disk, devices)
