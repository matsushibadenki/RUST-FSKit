use backend_reference::{Reference, SAMPLE, create_demo};
use fs_core::{Error, MAX_IO, Node, PAGE, ROOT, Session, name_key};
use rusqlite::{Connection, params};
use std::{
    fs::{self, File},
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};
use tempfile::TempDir;

fn fixture() -> (TempDir, File) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("評価?#% 1");
    create_demo(&path).unwrap();
    let dir = File::open(path).unwrap();
    (tmp, dir)
}
fn path(tmp: &TempDir) -> std::path::PathBuf {
    tmp.path().join("評価?#% 1/volume.sqlite")
}
fn open(dir: &File) -> Session<Reference> {
    Session::new(Reference::open(dir).unwrap()).unwrap()
}
fn edit(tmp: &TempDir, sql: &str) {
    Connection::open(path(tmp))
        .unwrap()
        .execute_batch(sql)
        .unwrap();
}

#[test]
fn lifetime_and_no_side_effects() {
    let (tmp, dir) = fixture();
    let db = path(&tmp);
    let before = fs::read(&db).unwrap();
    assert_eq!(create_demo(db.parent().unwrap()), Err(Error::Busy));
    let mut s = open(&dir);
    let (uuid, session) = (s.volume_id(), s.identity);
    assert!(matches!(Reference::open(&dir), Err(Error::Busy)));
    let e = s.lookup(ROOT, b"hello.txt").unwrap();
    let mut buf = [0; 64];
    let n = s.read(e.stat.node, 0, &mut buf).unwrap();
    assert_eq!(&buf[..n], SAMPLE);
    assert_eq!(s.barrier(), Ok(1));
    assert!(!s.can_close());
    assert_eq!(s.forget(e.stat.node, 1), Ok(()));
    assert!(s.can_close());
    drop(s);
    let s = open(&dir);
    assert_eq!(uuid, s.volume_id());
    assert_eq!(s.validate(session, 1), Err(Error::Stale));
    assert_eq!(fs::read(&db).unwrap(), before);
    assert_eq!(fs::read_dir(db.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn names_and_permissions() {
    let (tmp, dir) = fixture();
    for name in ["", ".", "..", "a/b", "a\0b", &"あ".repeat(86)] {
        assert_eq!(name_key(name.as_bytes()), Err(Error::Invalid));
    }
    assert_eq!(name_key(&[0xff]), Err(Error::Invalid));
    let composed = "が";
    let display = "か\u{3099}";
    {
        let db = Connection::open(path(&tmp)).unwrap();
        db.execute(
            "UPDATE entries SET name_key=?,display=?",
            params![composed.as_bytes(), display.as_bytes()],
        )
        .unwrap();
        db.execute_batch("UPDATE nodes SET mode=0 WHERE id=2")
            .unwrap();
    }
    let mut s = open(&dir);
    let e = s.lookup(ROOT, composed.as_bytes()).unwrap();
    assert_eq!(e.name, display.as_bytes());
    assert_eq!(s.read(e.stat.node, 0, &mut [0]), Err(Error::Denied));
    assert_eq!(s.read(ROOT, 0, &mut [0]), Err(Error::IsDir));
    assert!(matches!(s.lookup(e.stat.node, b"x"), Err(Error::NotDir)));
    assert!(matches!(
        s.stat(Node {
            id: 2,
            generation: 2
        }),
        Err(Error::Stale)
    ));
}

#[test]
fn sparse_boundaries_and_overflow() {
    let (tmp, dir) = fixture();
    edit(
        &tmp,
        "UPDATE nodes SET size=4294967297 WHERE id=2;
        INSERT INTO chunks VALUES(2,1,x'7f80'),(2,65536,x'61');",
    );
    let mut s = open(&dir);
    assert!(matches!(s.lookup(ROOT, b"Hello.txt"), Err(Error::NoEntry)));
    let n = s.lookup(ROOT, b"hello.txt").unwrap().stat.node;
    let mut buf = [99; 5];
    assert_eq!(s.read(n, 65535, &mut buf), Ok(5));
    assert_eq!(buf, [0, 127, 128, 0, 0]);
    assert_eq!(s.read(n, 4294967295, &mut buf), Ok(2));
    assert_eq!(&buf[..2], &[0, 97]);
    assert_eq!(s.read(n, 4294967297, &mut buf), Ok(0));
    assert_eq!(s.read(n, i64::MAX as u64, &mut buf), Err(Error::TooLarge));
    assert_eq!(s.read(n, 0, &mut vec![0; MAX_IO + 1]), Err(Error::TooLarge));
}

#[test]
fn paginated_nested_listing() {
    let (tmp, dir) = fixture();
    edit(&tmp,"BEGIN;
        INSERT INTO nodes(kind,mode) VALUES('dir',448);
        INSERT INTO entries VALUES(1,x'64',x'64',3);
        WITH RECURSIVE ids(i) AS (SELECT 4 UNION ALL SELECT i+1 FROM ids WHERE i<100003)
        INSERT INTO nodes(id,kind,mode) SELECT i,'file',384 FROM ids;
        INSERT INTO entries SELECT 3,CAST(printf('%06d',100004-id) AS BLOB),CAST(printf('%06d',100004-id) AS BLOB),id FROM nodes WHERE id>=4;
        COMMIT;");
    let mut s = open(&dir);
    let d = s.lookup(ROOT, b"d").unwrap().stat.node;
    assert!(matches!(s.list(d, 2, 0, PAGE), Err(Error::Stale)));
    assert!(matches!(s.list(d, 0, 10, PAGE), Err(Error::Stale)));
    let (mut cookie, mut verifier, mut count) = (0, 0, 0);
    loop {
        let (v, entries) = s.list(d, cookie, verifier, PAGE).unwrap();
        verifier = v;
        if entries.is_empty() {
            break;
        }
        // Simulate a packer that stopped early.
        for e in entries.into_iter().take(99) {
            count += 1;
            assert_eq!(e.name, format!("{count:06}").as_bytes());
            assert_eq!(e.stat.parent, d.id);
            cookie = e.stat.node.id;
        }
    }
    assert_eq!(count, 100000);
}

#[test]
fn reject_corrupt_and_unrecognized() {
    for statement in [
        "UPDATE nodes SET size=0 WHERE id=2",
        "UPDATE entries SET name_key=x'42'",
        "UPDATE nodes SET orphan=1 WHERE id=2",
        "DELETE FROM entries",
        "INSERT INTO nodes(kind,mode) VALUES('dir',448),('dir',448); INSERT INTO entries VALUES(3,x'61',x'61',4),(4,x'62',x'62',3)",
        "INSERT INTO nodes(kind,mode) VALUES('file',384); INSERT INTO entries VALUES(2,x'61',x'61',3)",
        "PRAGMA user_version=99",
        "DROP TABLE xattrs",
    ] {
        let (tmp, dir) = fixture();
        edit(&tmp, statement);
        assert!(
            matches!(Reference::open(&dir), Err(Error::Io | Error::Unsupported)),
            "{statement}"
        );
    }
}

#[test]
fn reject_wal_permissions_and_links() {
    let (tmp, dir) = fixture();
    let db = path(&tmp);
    let wal = db.with_extension("sqlite-wal");
    fs::write(&wal, b"pending").unwrap();
    assert!(matches!(Reference::open(&dir), Err(Error::Busy)));
    fs::remove_file(&wal).unwrap();
    dir.set_permissions(fs::Permissions::from_mode(0o755))
        .unwrap();
    assert!(matches!(Reference::open(&dir), Err(Error::Denied)));
    dir.set_permissions(fs::Permissions::from_mode(0o700))
        .unwrap();
    let other = tmp.path().join(Path::new("other"));
    fs::rename(&db, &other).unwrap();
    assert!(matches!(Reference::open(&dir), Err(Error::NoEntry)));
    assert!(!db.exists());
    symlink(other, db).unwrap();
    assert!(matches!(Reference::open(&dir), Err(Error::Denied)));
}

#[test]
fn nested_cli_and_cross_process_lock() {
    let (tmp, dir) = fixture();
    edit(
        &tmp,
        "BEGIN;
        INSERT INTO nodes(kind,mode) VALUES('dir',448);
        INSERT INTO entries VALUES(1,x'64',x'64',3);
        UPDATE entries SET parent=3 WHERE child=2;
        COMMIT;",
    );
    let read = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_backend-reference"))
            .arg("cat")
            .arg(path(&tmp).parent().unwrap())
            .arg("d/hello.txt")
            .output()
            .unwrap()
    };
    let s = open(&dir);
    let collision = read();
    assert!(!collision.status.success());
    assert!(collision.stdout.is_empty());
    assert!(String::from_utf8_lossy(&collision.stderr).contains("Busy"));
    drop(s);
    let result = read();
    assert!(result.status.success());
    assert_eq!(result.stdout, SAMPLE);
}

#[test]
fn random_ranges_match_flat_bytes() {
    let (tmp, dir) = fixture();
    let data: Vec<u8> = (0..(3 * 65536 + 1))
        .map(|i| ((i * 31 + i / 511) % 251) as u8)
        .collect();
    {
        let mut db = Connection::open(path(&tmp)).unwrap();
        let tx = db.transaction().unwrap();
        tx.execute("UPDATE nodes SET size=? WHERE id=2", [data.len()])
            .unwrap();
        tx.execute("DELETE FROM chunks", []).unwrap();
        for (i, chunk) in data.chunks(65536).enumerate() {
            tx.execute("INSERT INTO chunks VALUES(2,?,?)", params![i, chunk])
                .unwrap();
        }
        tx.commit().unwrap();
    }
    let mut s = open(&dir);
    let n = s.lookup(ROOT, b"hello.txt").unwrap().stat.node;
    let mut seed = 42usize;
    let mut buf = vec![0; MAX_IO];
    for len in [0, 1, 65535, 65536, 65537, MAX_IO] {
        for _ in 0..32 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let start = seed % (data.len() + 1000);
            let bytes = s.read(n, start as u64, &mut buf[..len]).unwrap();
            let end = (start + len).min(data.len());
            assert_eq!(&buf[..bytes], &data[start.min(end)..end]);
        }
    }
}
