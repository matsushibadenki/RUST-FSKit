use backend_reference::{AttributeChanges, Editor, XattrChange, XattrNamespace, create_demo};
use fs_core::{ROOT, Snapshot, name_key};
use rustix::fs::{self as native, XattrFlags};
use std::{
    ffi::OsStr,
    fs::{self, File, FileTimes, Permissions},
    os::unix::fs::{FileExt, MetadataExt, PermissionsExt, symlink},
    path::Path,
    process::{Command, Output},
    time::{Duration, UNIX_EPOCH},
};

const EMPTY: &[u8] = b"user.rustfskit.empty";
const BINARY: &[u8] = b"user.rustfskit.binary";
const BINARY_VALUE: &[u8] = &[0, 0xff, 0x80, b'R', 0, 0x19];
const DARWIN: &[u8] = b"com.example.rustfskit.fixture";

fn cli(args: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_backend-reference"))
        .args(args)
        .output()
        .unwrap()
}

fn run(args: &[&OsStr]) -> Output {
    let output = cli(args);
    assert!(output.status.success(), "{args:?}: {output:?}");
    output
}

fn set_metadata(path: &Path, mode: u32, atime: Duration, mtime: Duration) {
    let file = File::open(path).unwrap();
    file.set_permissions(Permissions::from_mode(mode)).unwrap();
    file.set_times(
        FileTimes::new()
            .set_accessed(UNIX_EPOCH + atime)
            .set_modified(UNIX_EPOCH + mtime),
    )
    .unwrap();
}

fn assert_attribute(file: &File, name: &[u8], expected: &[u8]) {
    let mut bytes = [0; 16];
    let count = native::fgetxattr(file, name, &mut bytes[..]).unwrap();
    assert_eq!(&bytes[..count], expected);
}

#[test]
fn sparse_unicode_metadata_round_trips_through_cli_and_diff() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = temp.path().join("source");
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    let exported = temp.path().join("exported");
    let subdir = "資料ガ📁";
    let name = "カ\u{3099}.データ";
    let nested = fixture.join(subdir);
    fs::create_dir_all(&nested).unwrap();
    let source = nested.join(name);
    let sparse = File::create_new(&source).unwrap();
    let edge = (1u64 << 32) + 65_535;
    let size = edge + (1 << 20);
    sparse.set_len(size).unwrap();
    sparse.write_all_at(b"start", 0).unwrap();
    sparse.write_all_at(&[7, 0, 9], edge).unwrap();
    let hole = nested.join("全域が穴");
    File::create_new(&hole).unwrap().set_len(size).unwrap();
    let empty = nested.join("空");
    File::create_new(&empty).unwrap();

    for path in [&fixture, &nested, &source, &empty] {
        let file = File::open(path).unwrap();
        native::fsetxattr(&file, EMPTY, b"", XattrFlags::CREATE).unwrap();
        native::fsetxattr(&file, BINARY, BINARY_VALUE, XattrFlags::CREATE).unwrap();
    }
    #[cfg(target_os = "macos")]
    native::fsetxattr(&sparse, DARWIN, BINARY_VALUE, XattrFlags::CREATE).unwrap();

    let atime = Duration::new(1_700_000_000, 123_456_789);
    let mtime = Duration::new(1_700_000_100, 987_654_321);
    set_metadata(&fixture, 0o751, atime, mtime);
    set_metadata(&nested, 0o750, mtime, atime);
    set_metadata(&source, 0o640, atime, mtime);
    set_metadata(&empty, 0o444, atime, mtime);
    create_demo(&left).unwrap();
    create_demo(&right).unwrap();
    let capture = OsStr::new("capture");
    run(&[
        OsStr::new("import"),
        left.as_os_str(),
        fixture.as_os_str(),
        capture,
    ]);
    let database = left.join("volume.sqlite");
    let original = fs::read(&database).unwrap();
    run(&[
        OsStr::new("export"),
        left.as_os_str(),
        capture,
        exported.as_os_str(),
    ]);
    let output_file = exported.join(subdir).join(name);
    let output_hole = exported.join(subdir).join("全域が穴");
    let stat = output_file.metadata().unwrap();
    assert_eq!(stat.len(), size);
    // The host may reserve additional blocks next to the final write.
    assert!(stat.blocks() * 512 < 4 * 1024 * 1024);
    assert_eq!(stat.mode() & 0o777, 0o640);
    assert_eq!(stat.accessed().unwrap(), UNIX_EPOCH + atime);
    assert_eq!(stat.modified().unwrap(), UNIX_EPOCH + mtime);
    assert_eq!(output_hole.metadata().unwrap().len(), size);
    assert_eq!(output_hole.metadata().unwrap().blocks(), 0);
    let root = exported.metadata().unwrap();
    assert_eq!(root.mode() & 0o777, 0o751);
    assert_eq!(root.accessed().unwrap(), UNIX_EPOCH + atime);
    assert_eq!(root.modified().unwrap(), UNIX_EPOCH + mtime);

    run(&[
        OsStr::new("import"),
        right.as_os_str(),
        exported.as_os_str(),
        capture,
    ]);
    let compare = [
        OsStr::new("diff"),
        left.as_os_str(),
        right.as_os_str(),
        OsStr::new("--metadata"),
        OsStr::new("--path"),
        capture,
    ];
    assert!(run(&compare).stdout.is_empty());
    assert_eq!(fs::read(&database).unwrap(), original);
    assert_eq!(fs::read_dir(&left).unwrap().count(), 1);
    let exported_root = File::open(&exported).unwrap();
    let exported_nested = File::open(exported.join(subdir)).unwrap();
    let exported_file = File::open(&output_file).unwrap();
    let exported_empty = File::open(exported.join(subdir).join("空")).unwrap();
    for file in [
        &exported_root,
        &exported_nested,
        &exported_file,
        &exported_empty,
    ] {
        assert_attribute(file, EMPTY, b"");
        assert_attribute(file, BINARY, BINARY_VALUE);
    }
    assert_eq!(exported_empty.metadata().unwrap().mode() & 0o777, 0o444);
    #[cfg(target_os = "macos")]
    assert_attribute(&exported_file, DARWIN, BINARY_VALUE);
    let next = rustix::fs::seek(&exported_file, rustix::fs::SeekFrom::Data(1 << 30)).unwrap();
    assert!(((1 << 32)..=edge).contains(&next));

    let mut editor = Editor::open(File::open(&right).unwrap()).unwrap();
    editor
        .write_at(
            format!("capture/{subdir}/{name}").as_bytes(),
            edge + 2,
            &[1],
        )
        .unwrap();
    let root = editor
        .lookup(ROOT, capture.as_encoded_bytes())
        .unwrap()
        .stat
        .node;
    let nested = editor.lookup(root, subdir.as_bytes()).unwrap().stat.node;
    let file = editor
        .lookup(nested, &name_key(name.as_bytes()).unwrap())
        .unwrap()
        .stat
        .node;
    editor
        .change_xattr(root, XattrNamespace::Darwin, EMPTY, XattrChange::Remove)
        .unwrap();
    editor
        .change_xattr(
            file,
            XattrNamespace::Darwin,
            BINARY,
            XattrChange::Set(&[0, 1, 0]),
        )
        .unwrap();
    editor.finish().unwrap();
    let changed = cli(&compare);
    assert_eq!(changed.status.code(), Some(1), "{changed:?}");
    assert!(
        String::from_utf8_lossy(&changed.stdout)
            .lines()
            .any(|line| {
                line.starts_with("content\t") && line.ends_with(&format!("\t{}", edge + 2))
            }),
        "{changed:?}"
    );
    let lines = String::from_utf8_lossy(&changed.stdout);
    assert!(
        lines
            .lines()
            .any(|line| line == "xattr-only-left\t\"/\"\tuser.rustfskit.empty"),
        "{changed:?}"
    );
    assert!(
        lines
            .lines()
            .any(|line| line.starts_with("xattr-value\t")
                && line.ends_with("\tuser.rustfskit.binary")),
        "{changed:?}"
    );
}

#[test]
fn export_never_replaces_a_destination_and_removes_partial_staging_on_error() {
    let temp = tempfile::tempdir().unwrap();
    let volume = temp.path().join("volume");
    let output = temp.path().join("output");
    let link = temp.path().join("link");
    let parent_alias = temp.path().join("parent-alias");
    create_demo(&volume).unwrap();
    symlink(&output, &link).unwrap();
    symlink(temp.path(), &parent_alias).unwrap();
    let export = |target: &Path| {
        cli(&[
            OsStr::new("export"),
            volume.as_os_str(),
            OsStr::new("."),
            target.as_os_str(),
        ])
    };
    let success = export(&parent_alias.join("output"));
    assert!(success.status.success(), "{success:?}");
    let original = fs::read(output.join("hello.txt")).unwrap();
    for target in [&output, &link] {
        let denied = export(target);
        assert_eq!(denied.status.code(), Some(1), "{denied:?}");
        assert!(String::from_utf8_lossy(&denied.stderr).contains("Exists"));
    }
    assert_eq!(fs::read_link(&link).unwrap(), output);
    assert_eq!(fs::read(output.join("hello.txt")).unwrap(), original);

    let mut editor = Editor::open(File::open(&volume).unwrap()).unwrap();
    editor.mkdir(b"aaa").unwrap();
    editor.put(b"aaa/data", b"copied first".as_slice()).unwrap();
    editor.put(b"zzz", b"unreadable".as_slice()).unwrap();
    for (name, mode) in [(b"aaa".as_slice(), 0o500), (b"zzz", 0o200)] {
        let node = editor.lookup(ROOT, name).unwrap().stat.node;
        editor
            .set_node(
                node,
                AttributeChanges {
                    mode: Some(mode),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    editor.finish().unwrap();
    let failed_path = temp.path().join("failed");
    let failed = export(&failed_path);
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("Denied"));
    assert!(!failed_path.exists());
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 4);
}

#[cfg(target_os = "linux")]
#[test]
fn export_rejects_darwin_only_attribute_without_publishing_partial_output() {
    let temp = tempfile::tempdir().unwrap();
    let volume = temp.path().join("volume");
    let output = temp.path().join("output");
    create_demo(&volume).unwrap();
    let mut editor = Editor::open(File::open(&volume).unwrap()).unwrap();
    let node = editor.lookup(ROOT, b"hello.txt").unwrap().stat.node;
    editor
        .change_xattr(
            node,
            XattrNamespace::Darwin,
            DARWIN,
            XattrChange::Set(BINARY_VALUE),
        )
        .unwrap();
    editor.finish().unwrap();
    let result = cli(&[
        OsStr::new("export"),
        volume.as_os_str(),
        OsStr::new("."),
        output.as_os_str(),
    ]);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("Unsupported"));
    assert!(!output.exists());
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
}

#[cfg(target_os = "macos")]
#[test]
fn import_rolls_back_on_an_attribute_larger_than_the_reference_limit() {
    let temp = tempfile::tempdir().unwrap();
    let volume = temp.path().join("volume");
    let source = temp.path().join("source");
    create_demo(&volume).unwrap();
    fs::create_dir(&source).unwrap();
    fs::write(source.join("data"), b"file copied before root attributes").unwrap();
    let value = vec![0xA5; backend_reference::XATTR_LIMIT + 1];
    native::fsetxattr(
        File::open(&source).unwrap(),
        DARWIN,
        &value,
        XattrFlags::CREATE,
    )
    .unwrap();
    let result = cli(&[
        OsStr::new("import"),
        volume.as_os_str(),
        source.as_os_str(),
        OsStr::new("capture"),
    ]);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("TooLarge"));
    let reference = backend_reference::Reference::open(File::open(&volume).unwrap()).unwrap();
    assert_eq!(reference.barrier().unwrap(), 1);
    assert_eq!(
        reference.lookup(ROOT, b"capture").unwrap_err(),
        fs_core::Error::NoEntry
    );
}
