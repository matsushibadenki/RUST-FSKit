use backend_reference::{Reference, create_demo};
use fs_core::{Error, MAX_IO, PAGE, ROOT, Result, Session};
use rustix::fs::{Mode, OFlags};
use std::{
    env,
    io::{self, Write},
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

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().collect();
    let command = args.get(1).and_then(|a| a.to_str());
    if !matches!(
        (command, args.len()),
        (Some("demo" | "check"), 3) | (Some("cat"), 4)
    ) {
        eprintln!("backend-reference demo|check DIRECTORY\nbackend-reference cat DIRECTORY PATH");
        return Err(Error::Invalid);
    }
    let path = Path::new(&args[2]);
    if args[1] == "demo" {
        create_demo(path)?;
    }
    let dir = rustix::fs::open(
        path,
        OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| Error::Denied)?;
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
