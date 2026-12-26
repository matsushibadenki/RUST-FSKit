use backend_reference::{Reference, create_demo};
use fs_core::{Error, Kind, ROOT, Snapshot};
use std::{
    fs::{self, File, FileTimes, Permissions},
    os::unix::fs::{FileExt, PermissionsExt, symlink},
    path::Path,
    process::{Command, Output},
    time::{Duration, UNIX_EPOCH},
};

fn import(volume: &Path, source: &Path, destination: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_backend-reference"))
        .arg("import")
        .args([volume, source])
        .arg(destination)
        .output()
        .unwrap()
}

#[test]
fn imports_nested_unicode_and_sparse_bytes_in_one_commit() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let volume = temp.path().join("volume");
    let nested = source.join("カ\u{3099}📁");
    fs::create_dir_all(&nested).unwrap();
    fs::set_permissions(&nested, Permissions::from_mode(0o751)).unwrap();
    File::create_new(nested.join("empty")).unwrap();
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(nested.join("sparse"))
        .unwrap();
    let edge = (1u64 << 32) + 65_535;
    file.set_len(edge + 17).unwrap();
    file.write_all_at(b"start", 0).unwrap();
    file.write_all_at(&[4, 0, 5], edge).unwrap();
    file.set_permissions(Permissions::from_mode(0o640)).unwrap();
    let atime = Duration::new(1_700_000_000, 345_678_123);
    let mtime = Duration::new(1_700_000_100, 123_456_789);
    file.set_times(
        FileTimes::new()
            .set_accessed(UNIX_EPOCH + atime)
            .set_modified(UNIX_EPOCH + mtime),
    )
    .unwrap();
    create_demo(&volume).unwrap();

    let output = import(&volume, &source, "capture");
    assert!(output.status.success(), "{output:?}");
    let reference = Reference::open(File::open(&volume).unwrap()).unwrap();
    assert_eq!(reference.barrier().unwrap(), 2);
    let capture = reference.lookup(ROOT, b"capture").unwrap().stat;
    let nested = reference
        .lookup(capture.node, "ガ📁".as_bytes())
        .unwrap()
        .stat;
    assert_eq!((nested.kind, nested.mode), (Kind::Directory, 0o751));
    assert_eq!(
        reference.lookup(nested.node, b"empty").unwrap().stat.size,
        0
    );
    let sparse = reference.lookup(nested.node, b"sparse").unwrap().stat;
    assert_eq!((sparse.mode, sparse.size), (0o640, edge + 17));
    assert_eq!(sparse.atime_ns, atime.as_nanos() as i64);
    assert_eq!(sparse.mtime_ns, mtime.as_nanos() as i64);
    let mut bytes = [0; 5];
    reference.read_exact(sparse.node, 0, &mut bytes).unwrap();
    assert_eq!(&bytes, b"start");
    reference
        .read_exact(sparse.node, edge - 1, &mut bytes)
        .unwrap();
    assert_eq!(bytes, [0, 4, 0, 5, 0]);
    reference
        .read_exact(sparse.node, 1 << 31, &mut bytes)
        .unwrap();
    assert_eq!(bytes, [0; 5]);
    assert!(fs::metadata(volume.join("volume.sqlite")).unwrap().len() < 512 * 1024);
}

#[test]
fn rejects_symlinks_existing_paths_and_the_backing_directory_without_partial_edits() {
    let temp = tempfile::tempdir().unwrap();
    let volume = temp.path().join("volume");
    let source = temp.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("file"), b"payload").unwrap();
    symlink("file", source.join("link")).unwrap();
    create_demo(&volume).unwrap();

    for (source, dest, expected) in [
        (source.as_path(), "hello.txt", "Exists"),
        (source.as_path(), "capture", "Unsupported"),
        (volume.as_path(), "capture", "Invalid"),
    ] {
        let output = import(&volume, source, dest);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{output:?}"
        );
        let reference = Reference::open(File::open(&volume).unwrap()).unwrap();
        assert_eq!(reference.barrier().unwrap(), 1);
        assert_eq!(
            reference.lookup(ROOT, b"capture").unwrap_err(),
            Error::NoEntry
        );
        assert!(reference.lookup(ROOT, b"hello.txt").is_ok());
        assert_eq!(fs::read_dir(&volume).unwrap().count(), 1);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn normalization_conflicts_roll_back_even_after_copying_the_first_file() {
    let temp = tempfile::tempdir().unwrap();
    let volume = temp.path().join("volume");
    let source = temp.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("ガ"), b"composed").unwrap();
    fs::write(source.join("カ\u{3099}"), b"decomposed").unwrap();
    create_demo(&volume).unwrap();

    let output = import(&volume, &source, "capture");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Exists"),
        "{output:?}"
    );
    let reference = Reference::open(File::open(&volume).unwrap()).unwrap();
    assert_eq!(
        reference.lookup(ROOT, b"capture").unwrap_err(),
        Error::NoEntry
    );
    assert_eq!(reference.barrier().unwrap(), 1);
}
