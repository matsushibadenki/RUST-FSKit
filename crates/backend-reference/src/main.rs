use backend_reference::{EditError, Editor, Reference, create_demo};
use fs_core::{Error, Kind, MAX_IO, PAGE, ROOT, Result, Session};
use rustix::fs::{Mode, OFlags};
use std::{
    env,
    ffi::OsString,
    io::{self, Read, Write},
    path::Path,
};

fn cat(s: &mut Session<Reference>, path: &[u8]) -> Result<()> {
    let mut node = ROOT;
    for part in path.split(|&b| b == b'/') {
        let child = s.lookup(node, part)?.stat.node;
        if node != ROOT {
            s.forget(node, 1)?;
        }
        node = child;
    }
    let mut out = io::stdout().lock();
    let mut buf = vec![0; MAX_IO];
    let mut offset = 0;
    loop {
        let n = s.read(node, offset, &mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|_| Error::Io)?;
        offset += n as u64;
        if n < buf.len() {
            break;
        }
    }
    out.flush().map_err(|_| Error::Io)?;
    s.forget(node, 1)
}

const USAGE: &str = "backend-reference demo|check|sync DIRECTORY
backend-reference cat|mkdir|rm|rmdir DIRECTORY PATH
backend-reference put DIRECTORY PATH < INPUT
backend-reference write DIRECTORY PATH OFFSET < INPUT
backend-reference truncate DIRECTORY PATH SIZE
backend-reference mv DIRECTORY SOURCE DESTINATION [--replace]";

fn modify(
    command: &str,
    dir: impl std::os::fd::AsFd,
    args: &[OsString],
) -> std::result::Result<(), EditError> {
    let number = |arg: &OsString| -> Result<u64> {
        arg.to_str()
            .and_then(|n| n.parse().ok())
            .ok_or(Error::Invalid)
    };
    // Read and bound a positional write before opening the edit transaction.
    let mut patch = Vec::new();
    let mut offset = 0;
    if command == "write" {
        offset = number(&args[1])?;
        io::stdin()
            .lock()
            .take(MAX_IO as u64 + 1)
            .read_to_end(&mut patch)
            .map_err(|_| EditError::Input)?;
        if patch.len() > MAX_IO {
            return Err(Error::TooLarge.into());
        }
    }
    let mut editor = Editor::open(dir)?;
    let path = || args[0].as_encoded_bytes();
    let outcome = match command {
        "sync" => Ok(()),
        "put" => editor.put(path(), io::stdin().lock()),
        "write" => editor.write_at(path(), offset, &patch),
        "truncate" => number(&args[1])
            .map_err(EditError::from)
            .and_then(|size| editor.truncate(path(), size)),
        "mkdir" => editor.mkdir(path()),
        "rm" => editor.remove(path(), Kind::File),
        "rmdir" => editor.remove(path(), Kind::Directory),
        "mv" => editor.rename(path(), args[1].as_encoded_bytes(), args.len() == 3),
        _ => unreachable!(),
    };
    // Even a rejected operation can have opened WAL sidecars.
    let checkpoint = editor.finish();
    outcome?;
    let seq = checkpoint.inspect_err(|_| {
        if command != "sync" {
            eprintln!("The edit committed. Run sync to retry the checkpoint.");
        }
    })?;
    if command == "sync" {
        println!("committed_seq={seq}");
    }
    Ok(())
}

fn main() -> std::result::Result<(), EditError> {
    let args: Vec<_> = env::args_os().collect();
    let command = args.get(1).and_then(|a| a.to_str()).unwrap_or("");
    let valid = match command {
        "demo" | "check" | "sync" => args.len() == 3,
        "cat" | "put" | "mkdir" | "rm" | "rmdir" => args.len() == 4,
        "write" | "truncate" => args.len() == 5,
        "mv" => args.len() == 5 || (args.len() == 6 && args[5] == "--replace"),
        _ => false,
    };
    if !valid {
        eprintln!("{USAGE}");
        return Err(Error::Invalid.into());
    }
    let path = Path::new(&args[2]);
    if command == "demo" {
        create_demo(path)?;
    }
    let dir = rustix::fs::open(
        path,
        OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| Error::Denied)?;
    if !matches!(command, "demo" | "check" | "cat") {
        return modify(command, dir, &args[3..]);
    }
    let mut s = Session::new(Reference::open(dir)?)?;
    if args[1] == "cat" {
        cat(&mut s, args[3].as_encoded_bytes())?;
        s.barrier()?;
        return Ok(());
    }
    let mut cookie = 0;
    loop {
        let (_, batch) = s.list(ROOT, cookie, 0, PAGE)?;
        if batch.is_empty() {
            break;
        }
        for e in batch {
            println!(
                "{:?}\t{}\t{:?}",
                e.stat.kind,
                e.stat.size,
                String::from_utf8_lossy(&e.name)
            );
            cookie = e.stat.node.id;
        }
    }
    println!("committed_seq={}", s.barrier()?);
    Ok(())
}
