use backend_reference::{
    AttributeChanges, Editor, TimeUpdate, XattrChange, XattrNamespace, create_demo,
};
use fs_core::{ROOT, Snapshot};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Volumes {
    _temporary: tempfile::TempDir,
    left: PathBuf,
    right: PathBuf,
}

impl Volumes {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let left = temporary.path().join("left");
        let right = temporary.path().join("right");
        create_demo(&left).unwrap();
        create_demo(&right).unwrap();
        Self {
            _temporary: temporary,
            left,
            right,
        }
    }

    fn diff(&self, metadata: bool) -> Output {
        diff(&self.left, &self.right, metadata)
    }
}

fn diff(left: &Path, right: &Path, metadata: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_backend-reference"));
    command.arg("diff").args([left, right]);
    if metadata {
        command.arg("--metadata");
    }
    command.output().unwrap()
}

fn edit(path: &Path, change: impl FnOnce(&mut Editor)) {
    let mut editor = Editor::open(File::open(path).unwrap()).unwrap();
    change(&mut editor);
    editor.finish().unwrap();
}

#[test]
fn logical_bytes_match_across_sparse_layouts_and_report_exact_64_bit_offsets() {
    let volumes = Volumes::new();
    let high = (1u64 << 32) + 65_535;
    for path in [&volumes.left, &volumes.right] {
        edit(path, |editor| {
            editor.put(b"large", b"start".as_slice()).unwrap();
            editor.truncate(b"large", high + 5).unwrap();
            editor.write_at(b"large", high, &[4, 0, 5]).unwrap();
        });
    }
    edit(&volumes.right, |editor| {
        editor.write_at(b"large", 5, &[0; 5]).unwrap(); // stored zero tail
        editor.write_at(b"large", 100 * 65536, &[0; 5]).unwrap(); // stored zero chunk in a hole
    });
    let equivalent = volumes.diff(false);
    assert!(equivalent.status.success(), "{equivalent:?}");
    assert!(equivalent.stdout.is_empty());

    edit(&volumes.right, |editor| {
        editor.write_at(b"large", high + 1, &[6]).unwrap()
    });
    let before =
        [&volumes.left, &volumes.right].map(|p| fs::read(p.join("volume.sqlite")).unwrap());
    let difference = volumes.diff(false);
    assert_eq!(difference.status.code(), Some(1));
    assert_eq!(
        difference.stdout,
        format!("content\t\"/large\"\t{}\n", high + 1).as_bytes()
    );
    for (path, bytes) in [&volumes.left, &volumes.right].into_iter().zip(before) {
        assert_eq!(fs::read(path.join("volume.sqlite")).unwrap(), bytes);
        assert_eq!(fs::read_dir(path).unwrap().count(), 1);
    }
}

#[test]
fn aligns_names_across_pages_and_keeps_display_spelling_and_types() {
    let volumes = Volumes::new();
    for (side, path) in [&volumes.left, &volumes.right].into_iter().enumerate() {
        edit(path, |editor| {
            editor.mkdir(b"base").unwrap();
            for step in 0..260 {
                let index = if side == 0 { step } else { 259 - step };
                editor
                    .put(format!("base/{index:03}").as_bytes(), &[][..])
                    .unwrap();
            }
            if side == 0 {
                editor.mkdir("base/ガ".as_bytes()).unwrap();
                editor
                    .put("base/ガ/file".as_bytes(), b"X".as_slice())
                    .unwrap();
                editor.mkdir(b"base/kind").unwrap();
                editor.put(b"base/left\nitem", &[][..]).unwrap();
            } else {
                editor.mkdir("base/カ\u{3099}".as_bytes()).unwrap();
                editor
                    .put("base/カ\u{3099}/file".as_bytes(), b"XX".as_slice())
                    .unwrap();
                editor.put(b"base/kind", &[][..]).unwrap();
                editor.put(b"base/right", &[][..]).unwrap();
            }
        });
    }
    let output = volumes.diff(false);
    assert_eq!(output.status.code(), Some(1));
    let lines = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        lines.lines().collect::<Vec<_>>(),
        [
            "kind\t\"/base/kind\"\tDirectory\tFile",
            "only-left\t\"/base/left\\nitem\"\t",
            "only-right\t\"/base/right\"\t",
            "spelling\t\"/base/ガ\"\t\"カ\\u{3099}\"",
            "size\t\"/base/ガ/file\"\t1\t2",
        ]
    );
}

#[test]
fn metadata_is_opt_in_and_distinguishes_binary_attributes_and_errors() {
    let volumes = Volumes::new();
    edit(&volumes.right, |editor| {
        let node = editor.lookup(ROOT, b"hello.txt").unwrap().stat.node;
        for (name, value) in [
            (b"user.binary".as_slice(), &[0, 2][..]),
            (b"user.right", &[][..]),
        ] {
            editor
                .change_xattr(node, XattrNamespace::Darwin, name, XattrChange::Set(value))
                .unwrap();
        }
        editor
            .set_node(
                node,
                AttributeChanges {
                    mode: Some(0o400),
                    atime: Some(TimeUpdate::Exact(12)),
                    mtime: Some(TimeUpdate::Exact(24)),
                    ..AttributeChanges::default()
                },
            )
            .unwrap();
    });
    edit(&volumes.left, |editor| {
        let node = editor.lookup(ROOT, b"hello.txt").unwrap().stat.node;
        for (name, value) in [
            (b"user.binary".as_slice(), &[0, 1][..]),
            (b"user.left", &[][..]),
        ] {
            editor
                .change_xattr(node, XattrNamespace::Darwin, name, XattrChange::Set(value))
                .unwrap();
        }
        editor
            .set_node(
                node,
                AttributeChanges {
                    mtime: Some(TimeUpdate::Exact(0)),
                    ..AttributeChanges::default()
                },
            )
            .unwrap();
    });
    assert!(volumes.diff(false).status.success());
    let metadata = volumes.diff(true);
    assert_eq!(metadata.status.code(), Some(1));
    let report = String::from_utf8(metadata.stdout).unwrap();
    assert_eq!(
        report.lines().collect::<Vec<_>>(),
        [
            "mode\t\"/hello.txt\"\t600\t400",
            "atime_ns\t\"/hello.txt\"\t0\t12",
            "mtime_ns\t\"/hello.txt\"\t0\t24",
            "xattr-value\t\"/hello.txt\"\tuser.binary",
            "xattr-only-left\t\"/hello.txt\"\tuser.left",
            "xattr-only-right\t\"/hello.txt\"\tuser.right",
        ]
    );
    assert!(
        diff(&volumes.right, &volumes.right.join("."), true)
            .status
            .success()
    );
    let held = Editor::open(File::open(&volumes.right).unwrap()).unwrap();
    let busy = volumes.diff(false);
    assert_eq!(busy.status.code(), Some(2));
    assert!(busy.stdout.is_empty() && String::from_utf8_lossy(&busy.stderr).contains("Busy"));
    held.finish().unwrap();
    assert!(volumes.diff(false).status.success());
}
