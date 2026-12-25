"""Exercise FSKit's shared probe and checker on private regular image files."""

import hashlib
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

SECTOR = 512


def format_fat(path, fat_type, sectors, sectors_per_cluster):
    with path.open("wb") as image:
        image.truncate(sectors * SECTOR)
    subprocess.run(
        [
            "/sbin/newfs_msdos", "-F", str(fat_type), "-S", str(SECTOR),
            "-c", str(sectors_per_cluster), "-h", "16", "-u", "63", "-s", str(sectors), path,
        ],
        check=True,
    )


def boot_geometry(image):
    boot = image.read(SECTOR)
    sector = struct.unpack_from("<H", boot, 11)[0]
    fat_start = struct.unpack_from("<H", boot, 14)[0] * sector
    fat_size = struct.unpack_from("<H", boot, 22)[0] * sector
    return boot, fat_start, fat_size


def root_file(image, slot, name, cluster):
    image.seek(0)
    boot, fat_start, fat_size = boot_geometry(image)
    for copy in range(boot[16]):
        image.seek(fat_start + copy * fat_size + cluster * 2)
        image.write(struct.pack("<H", 0xffff))
    root = fat_start + boot[16] * fat_size
    entry = bytearray(32)
    entry[:11] = name
    entry[11] = 0x20
    sector_size = struct.unpack_from("<H", boot, 11)[0]
    struct.pack_into("<HI", entry, 26, cluster, boot[13] * sector_size)
    image.seek(root + slot * 32)
    image.write(entry)


def assert_case(path, expected):
    before = hashlib.sha256(path.read_bytes()).digest()
    subprocess.run(["target/bridge", "--fat16-image", path, expected], check=True)
    assert hashlib.sha256(path.read_bytes()).digest() == before, f"{path.name} was modified"


with tempfile.TemporaryDirectory(prefix="rustfskit-fat16-check-") as directory:
    root = Path(directory)
    fat16 = root / "fat16.img"
    format_fat(fat16, 16, 65_536, 4)
    # Make a sector-aligned, complete cluster so successful load also tests
    # that a technically offloadable file still takes the normal I/O route.
    with fat16.open("r+b") as image:
        root_file(image, 0, b"FILE    BIN", 2)
    assert_case(fat16, "usable")

    for fat_type, sectors in [(12, 2880), (32, 131_072)]:
        path = root / f"fat{fat_type}.img"
        format_fat(path, fat_type, sectors, 1)
        assert_case(path, "unrecognized")

    misleading = root / "fat12-labelled-fat16.img"
    shutil.copyfile(root / "fat12.img", misleading)
    with misleading.open("r+b") as image:
        image.seek(54)
        image.write(b"FAT16   ")
    assert_case(misleading, "unrecognized")

    mbr = root / "mbr.img"
    boot = bytearray(SECTOR)
    boot[54:62] = b"FAT16   "
    boot[510:512] = bytes([0x55, 0xaa])
    mbr.write_bytes(boot)
    assert_case(mbr, "unrecognized")

    mirror = root / "fat-mirror-mismatch.img"
    shutil.copyfile(fat16, mirror)
    with mirror.open("r+b") as image:
        boot, fat_start, fat_size = boot_geometry(image)
        assert boot[16] == 2
        image.seek(fat_start + fat_size + 4)
        image.write(bytes(2))
    assert_case(mirror, "corrupt")

    cross_link = root / "fat-cross-link.img"
    shutil.copyfile(fat16, cross_link)
    with cross_link.open("r+b") as image:
        root_file(image, 1, b"OTHER   BIN", 2)
    assert_case(cross_link, "corrupt")

    alias = root / "fat-case-alias.img"
    shutil.copyfile(fat16, alias)
    with alias.open("r+b") as image:
        root_file(image, 1, b"file    bin", 3)
    assert_case(alias, "corrupt")

    overrun = root / "fat-volume-overrun.img"
    shutil.copyfile(fat16, overrun)
    with overrun.open("r+b") as image:
        image.seek(19)
        image.write(bytes(2))
        image.seek(32)
        image.write(struct.pack("<I", 65_537))
    assert_case(overrun, "corrupt")

    subdirectory = root / "fat-subdirectory.img"
    shutil.copyfile(fat16, subdirectory)
    with subdirectory.open("r+b") as image:
        root_file(image, 1, b"SUBDIR     ", 3)
        image.seek(0)
        boot, fat_start, fat_size = boot_geometry(image)
        image.seek(fat_start + boot[16] * fat_size + 32 + 11)
        image.write(bytes([0x10]))
        image.seek(fat_start + boot[16] * fat_size + 32 + 28)
        image.write(bytes(4))
    assert_case(subdirectory, "unsupported")
