use backend_reference::{EditError, Editor, Reference, SAMPLE, create_demo};
use fs_core::{Error, Kind, ROOT, Session, Snapshot};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    process::Command,
};

fn open_read(path: &Path) -> Session<Reference> {
    Session::new(Reference::open(File::open(path).unwrap()).unwrap()).unwrap()
}

fn fixture(tmp: &tempfile::TempDir) -> std::path::PathBuf {
    let path = tmp.path().join("volume");
    create_demo(&path).unwrap();
    path
}

fn read_root(path: &Path, name: &[u8]) -> Vec<u8> {
    let mut session = open_read(path);
    let file = session.lookup(ROOT, name).unwrap().stat;
    let mut data = vec![0; file.size as usize];
    assert_eq!(session.read(file.node, 0, &mut data).unwrap(), data.len());
    data
}

#[test]
fn partial_write_and_truncate_keep_other_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let path = fixture(&tmp);
    let dir = File::open(&path).unwrap();
    let original = open_read(&path).lookup(ROOT, b"hello.txt").unwrap().stat;
    let mut editor = Editor::open(&dir).unwrap();
    let mut data = vec![b'a'; 65542];
    editor.put(b"hello.txt", data.as_slice()).unwrap();
    editor.write_at(b"hello.txt", 65534, b"RUST").unwrap();
    data[65534..65538].copy_from_slice(b"RUST");
    assert_eq!(editor.finish().unwrap(), 3);
    assert_eq!(read_root(&path, b"hello.txt"), data);
    let mut editor = Editor::open(&dir).unwrap();
    editor.truncate(b"hello.txt", 65537).unwrap();
    editor.truncate(b"hello.txt", 65542).unwrap();
    editor.write_at(b"hello.txt", 65544, b"!").unwrap();
    assert_eq!(editor.finish().unwrap(), 6);
    data.truncate(65537);
    data.resize(65544, 0);
    data.push(b'!');
    assert_eq!(read_root(&path, b"hello.txt"), data);
    let final_stat = open_read(&path).lookup(ROOT, b"hello.txt").unwrap().stat;
    assert_eq!(original.node, final_stat.node);
    assert!(final_stat.version > original.version);
}

#[test]
fn rename_replacement_and_directory_validation() {
    let tmp = tempfile::tempdir().unwrap();
    let path = fixture(&tmp);
    let dir = File::open(&path).unwrap();
    let mut editor = Editor::open(&dir).unwrap();
    editor.mkdir(b"dir").unwrap();
    editor.mkdir(b"dir/sub").unwrap();
    editor.put(b"dir/new", b"new data".as_slice()).unwrap();
    assert_eq!(
        editor.remove(b"dir", Kind::Directory),
        Err(EditError::NotEmpty)
    );
    assert_eq!(
        editor.rename(b"dir", b"dir/sub/cycle", false),
        Err(Error::Invalid.into())
    );
    assert_eq!(
        editor.rename(b"dir/new", b"hello.txt", false),
        Err(EditError::Exists)
    );
    editor.rename(b"dir/new", b"hello.txt", true).unwrap();
    editor.remove(b"dir/sub", Kind::Directory).unwrap();
    editor.remove(b"dir", Kind::Directory).unwrap();
    assert_eq!(editor.finish().unwrap(), 7);
    assert_eq!(read_root(&path, b"hello.txt"), b"new data");
    assert_eq!(open_read(&path).list(ROOT, 0, 0, 1).unwrap().1.len(), 1);
}

#[test]
fn rollback_and_recovery() {
    let tmp = tempfile::tempdir().unwrap();
    let path = fixture(&tmp);
    let dir = File::open(&path).unwrap();
    let mut editor = Editor::open(&dir).unwrap();
    assert!(matches!(
        Editor::open(&dir),
        Err(EditError::Volume(Error::Busy))
    ));
    assert_eq!(
        editor.put(
            b"hello.txt",
            ErrorAfterChunk {
                chunks_left: 1,
                exit: false
            }
        ),
        Err(EditError::Input)
    );
    assert_eq!(editor.finish().unwrap(), 1);
    assert_eq!(read_root(&path, b"hello.txt"), SAMPLE);

    for (phase, expected, seq) in [("before", SAMPLE, 1), ("after", b"committed".as_slice(), 3)] {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash_child"])
            .arg("--quiet")
            .env("RUSTFS_TEST_CRASH_PATH", &path)
            .env("RUSTFS_TEST_CRASH_PHASE", phase)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(17));
        assert!(matches!(Reference::open(&dir), Err(Error::Busy)));
        assert_eq!(Editor::open(&dir).unwrap().finish().unwrap(), seq);
        assert_eq!(read_root(&path, b"hello.txt"), expected);
    }
}

struct ErrorAfterChunk {
    chunks_left: usize,
    exit: bool,
}
impl Read for ErrorAfterChunk {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.chunks_left != 0 {
            self.chunks_left -= 1;
            buffer.fill(99);
            return Ok(buffer.len());
        }
        if self.exit {
            std::process::exit(17);
        }
        Err(io::Error::other("test input failure"))
    }
}

#[test]
fn crash_child() {
    let Some(path) = std::env::var_os("RUSTFS_TEST_CRASH_PATH") else {
        return;
    };
    let mut editor = Editor::open(File::open(path).unwrap()).unwrap();
    match std::env::var("RUSTFS_TEST_CRASH_PHASE").unwrap().as_str() {
        "before" => {
            editor
                .put(
                    b"hello.txt",
                    ErrorAfterChunk {
                        chunks_left: 160,
                        exit: true,
                    },
                )
                .unwrap();
            panic!("child should have exited inside transaction");
        }
        "after" => {
            editor.put(b"temp", b"committed".as_slice()).unwrap();
            editor.rename(b"temp", b"hello.txt", true).unwrap();
            std::process::exit(17);
        }
        "unlinked" => {
            let _handle = editor
                .open_file(b"hello.txt", backend_reference::FileAccess::Read)
                .unwrap();
            editor.remove(b"hello.txt", Kind::File).unwrap();
            std::process::exit(17);
        }
        other => panic!("unexpected test phase {other}"),
    }
}

#[test]
fn reject_sidecar_links_without_changing_the_database() {
    let tmp = tempfile::tempdir().unwrap();
    let path = fixture(&tmp);
    let dir = File::open(&path).unwrap();
    let before = std::fs::read(path.join("volume.sqlite")).unwrap();
    let resolved = Reference::open(&dir).unwrap();
    assert_eq!(resolved.barrier(), Ok(1));
    drop(resolved);
    std::os::unix::fs::symlink("volume.sqlite", path.join("volume.sqlite-wal")).unwrap();
    assert!(matches!(
        Editor::open(&dir),
        Err(EditError::Volume(Error::Denied))
    ));
    assert_eq!(std::fs::read(path.join("volume.sqlite")).unwrap(), before);
}

#[test]
fn open_files_keep_identity_after_rename_and_unlink() {
    use backend_reference::FileAccess::{Read, ReadWrite, Write};
    let tmp = tempfile::tempdir().unwrap();
    let path = fixture(&tmp);
    let other = tempfile::tempdir().unwrap();
    let other_path = fixture(&other);
    let dir = File::open(&path).unwrap();
    let original = open_read(&path)
        .lookup(ROOT, b"hello.txt")
        .unwrap()
        .stat
        .node;
    let mut editor = Editor::open(&dir).unwrap();
    let old = editor.open_file(b"hello.txt", ReadWrite).unwrap();
    let another_open = editor.open_node(original, Read).unwrap();
    let mut other_editor = Editor::open(File::open(other_path).unwrap()).unwrap();
    let foreign = other_editor.open_file(b"hello.txt", Read).unwrap();
    let mut buf = [0; 32];
    assert_eq!(
        editor.read_file(&foreign, 0, &mut buf),
        Err(Error::Stale.into())
    );
    other_editor.close_file(&foreign).unwrap();
    other_editor.finish().unwrap();

    editor.put(b"new", b"replacement".as_slice()).unwrap();
    editor.rename(b"new", b"hello.txt", true).unwrap();
    assert!(matches!(
        editor.open_node(original, Read),
        Err(EditError::Volume(Error::Stale))
    ));
    let new = editor.open_file(b"hello.txt", Read).unwrap();
    let len = editor.read_file(&new, 0, &mut buf).unwrap();
    assert_eq!(&buf[..len], b"replacement");
    let len = editor.read_file(&old, 0, &mut buf).unwrap();
    assert_eq!(&buf[..len], SAMPLE);
    assert_eq!(
        editor.write_file(&another_open, 0, b"x"),
        Err(Error::Denied.into())
    );
    editor.write_file(&old, 0, b"old").unwrap();
    editor.truncate_file(&old, 3).unwrap();
    assert_eq!(editor.barrier().unwrap(), 5);

    editor.close_file(&old).unwrap();
    let len = editor.read_file(&another_open, 0, &mut buf).unwrap();
    assert_eq!(&buf[..len], b"old");
    assert_eq!(
        editor.read_file(&old, 0, &mut buf),
        Err(Error::Stale.into())
    );
    editor.close_file(&another_open).unwrap();
    let writer = editor.open_file(b"hello.txt", Write).unwrap();
    assert_eq!(
        editor.read_file(&writer, 0, &mut buf),
        Err(Error::Denied.into())
    );
    editor.remove(b"hello.txt", Kind::File).unwrap();
    assert!(matches!(
        editor.open_file(b"hello.txt", Read),
        Err(EditError::Volume(Error::NoEntry))
    ));
    let len = editor.read_file(&new, 0, &mut buf).unwrap();
    assert_eq!(&buf[..len], b"replacement");
    editor.close_file(&writer).unwrap();
    editor.close_file(&new).unwrap();
    assert_eq!(editor.finish().unwrap(), 6);
    let db = rusqlite::Connection::open(path.join("volume.sqlite")).unwrap();
    let total: u64 = db
        .query_row("SELECT count(*) FROM nodes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total, 1); // Only root remains.
}

#[test]
fn reopen_reclaims_a_file_left_open_during_process_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let path = fixture(&tmp);
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_child", "--quiet"])
        .env("RUSTFS_TEST_CRASH_PATH", &path)
        .env("RUSTFS_TEST_CRASH_PHASE", "unlinked")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(17));
    assert_eq!(
        Editor::open(File::open(&path).unwrap())
            .unwrap()
            .finish()
            .unwrap(),
        2
    );
    let db = rusqlite::Connection::open(path.join("volume.sqlite")).unwrap();
    let total: u64 = db
        .query_row("SELECT count(*) FROM nodes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total, 1);
}

#[test]
fn xattrs_are_transactional_and_keep_binary_values() {
    use backend_reference::{XATTR_LIMIT, XattrChange, XattrNamespace};
    let tmp = tempfile::tempdir().unwrap();
    let path = fixture(&tmp);
    let file = open_read(&path).lookup(ROOT, b"hello.txt").unwrap().stat;
    let dir = File::open(&path).unwrap();
    let mut editor = Editor::open(&dir).unwrap();
    let name = b"user.rustfskit.test";
    let linux = XattrNamespace::LinuxUser;
    let darwin = XattrNamespace::Darwin;
    let binary = b"a\0\xff";
    editor
        .change_xattr(file.node, linux, name, XattrChange::Create(binary))
        .unwrap();
    assert_eq!(editor.barrier().unwrap(), 2);
    assert_eq!(
        editor.change_xattr(file.node, linux, name, XattrChange::Create(b"other")),
        Err(Error::Exists.into())
    );
    assert_eq!(
        editor.change_xattr(
            file.node,
            linux,
            b"user.missing",
            XattrChange::Replace(b"other")
        ),
        Err(Error::NoAttribute.into())
    );
    assert_eq!(
        editor.change_xattr(
            file.node,
            linux,
            name,
            XattrChange::Set(&vec![0; XATTR_LIMIT + 1])
        ),
        Err(Error::TooLarge.into())
    );
    assert_eq!(
        editor.change_xattr(
            file.node,
            darwin,
            b"com.apple.system.Security",
            XattrChange::Set(b"x")
        ),
        Err(Error::Unsupported.into())
    );
    assert_eq!(editor.barrier().unwrap(), 2);
    assert_eq!(editor.get_xattr(file.node, linux, name).unwrap(), binary);

    let mac_name = b"org.example.rustfskit.empty";
    editor
        .change_xattr(file.node, darwin, mac_name, XattrChange::Set(&[]))
        .unwrap();
    assert_eq!(editor.finish().unwrap(), 3);

    let read_only = Reference::open(&dir).unwrap();
    assert_eq!(
        read_only.get_xattr(file.node, darwin, name).unwrap(),
        binary
    );
    assert_eq!(
        read_only.get_xattr(file.node, darwin, mac_name).unwrap(),
        b""
    );
    assert_eq!(
        read_only.list_xattrs(file.node, linux).unwrap(),
        b"user.rustfskit.test\0"
    );
    let updated = read_only.stat(file.node).unwrap();
    assert_eq!(updated.version, file.version + 2);
    assert_eq!(updated.mtime_ns, file.mtime_ns);
    assert!(updated.ctime_ns > file.ctime_ns);
}

#[test]
fn legacy_volume_keeps_read_access_and_migrates_only_when_opened_for_editing() {
    use backend_reference::{AttributeChanges, TimeUpdate};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("legacy");
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .unwrap();
    let database = path.join("volume.sqlite");
    let db = rusqlite::Connection::open(&database).unwrap();
    db.execute_batch(include_str!("../../../reference/schema.sql"))
        .unwrap();
    db.execute_batch(
        "INSERT INTO nodes(kind,mode,mtime_ns) VALUES('file',384,123);
                      INSERT INTO entries VALUES(1,x'61',x'61',2);
                      INSERT INTO xattrs VALUES(2,x'757365722e746167',x'00ff');",
    )
    .unwrap();
    db.close().unwrap();
    let bytes = std::fs::read(&database).unwrap();
    let dir = File::open(&path).unwrap();

    let mut reader = open_read(&path);
    let before = reader.lookup(ROOT, b"a").unwrap().stat;
    assert_eq!(before.atime_ns, 123);
    drop(reader);
    assert_eq!(std::fs::read(&database).unwrap(), bytes);

    let mut editor = Editor::open(&dir).unwrap();
    assert_eq!(editor.stat(before.node).unwrap().atime_ns, 123);
    editor
        .set_node(
            before.node,
            AttributeChanges {
                atime: Some(TimeUpdate::Exact(-1)),
                ..AttributeChanges::default()
            },
        )
        .unwrap();
    let updated = editor.stat(before.node).unwrap();
    assert_eq!((updated.atime_ns, updated.mtime_ns), (-1, 123));
    assert!(updated.ctime_ns > before.ctime_ns);
    assert_eq!(editor.finish().unwrap(), 1);

    let reader = Reference::open(&dir).unwrap();
    assert_eq!(reader.stat(before.node).unwrap().atime_ns, -1);
    assert_eq!(
        reader
            .get_xattr(
                before.node,
                backend_reference::XattrNamespace::LinuxUser,
                b"user.tag"
            )
            .unwrap(),
        [0, 255]
    );
    drop(reader);
    let db = rusqlite::Connection::open(&database).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn linux_directory_cursor_survives_removed_anchor_and_rename_before_it() {
    let tmp = tempfile::tempdir().unwrap();
    let path = fixture(&tmp);
    let editor = Editor::open(File::open(path).unwrap()).unwrap();
    let mut s = Session::new(editor).unwrap();
    let directory = s
        .backend_mut()
        .create_at(ROOT, b"dir", Kind::Directory, 0o700)
        .unwrap()
        .stat
        .node;
    for name in [b"d", b"c", b"b", b"a"] {
        s.backend_mut()
            .create_at(directory, name, Kind::File, 0o600)
            .unwrap();
    }

    let first = s.list_linux(directory, 0, 2, true).unwrap();
    assert_eq!(
        first
            .iter()
            .map(|entry| entry.name.as_slice())
            .collect::<Vec<_>>(),
        [b"d", b"c"]
    );
    let cursor = first[1].stat.node.id;
    let editor = s.backend_mut();
    editor
        .remove_at(directory, b"c", Kind::File, Some(first[1].stat.node))
        .unwrap();
    editor
        .rename_at(
            (directory, b"d"),
            (directory, b"zz"),
            Some(first[0].stat.node),
            None,
            false,
        )
        .unwrap();
    editor
        .create_at(directory, b"new", Kind::File, 0o600)
        .unwrap();
    let rest = s.list_linux(directory, cursor, 10, false).unwrap();
    assert_eq!(
        rest.iter()
            .map(|entry| entry.name.as_slice())
            .collect::<Vec<_>>(),
        [b"b".as_slice(), b"a", b"new"]
    );
    for entry in first {
        s.forget(entry.stat.node, 1).unwrap();
    }
}
