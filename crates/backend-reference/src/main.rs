use backend_reference::{
    EditError, Editor, OperationControl, Reference, compare_at_controlled, create_demo,
};
use fs_core::{Error, Kind, MAX_IO, PAGE, ROOT, Result, Session};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{FileType, Mode, OFlags},
    io::Errno,
};
use std::{
    env,
    ffi::OsString,
    io::{self, Read, Write},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::Path,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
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
backend-reference mv DIRECTORY SOURCE DESTINATION [--replace]
backend-reference import DIRECTORY SOURCE_DIRECTORY DESTINATION [--timeout-ms MILLISECONDS]
backend-reference export DIRECTORY PATH DESTINATION_DIRECTORY [--timeout-ms MILLISECONDS]
backend-reference diff LEFT_DIRECTORY RIGHT_DIRECTORY [--metadata] [--path PATH] [--timeout-ms MILLISECONDS]";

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

fn open_directory(path: &Path) -> Result<OwnedFd> {
    rustix::fs::open(
        path,
        OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| Error::Denied)
}

#[derive(Default)]
struct BulkOptions<'a> {
    metadata: bool,
    path: Option<&'a [u8]>,
    timeout: Option<Duration>,
}

fn bulk_options<'a>(command: &str, mut options: &'a [OsString]) -> Result<BulkOptions<'a>> {
    let mut parsed = BulkOptions::default();
    while !options.is_empty() {
        options = match options {
            [option, value, rest @ ..] if option == "--timeout-ms" && parsed.timeout.is_none() => {
                let milliseconds = value
                    .to_str()
                    .and_then(|n| n.parse().ok())
                    .ok_or(Error::Invalid)?;
                parsed.timeout = Some(Duration::from_millis(milliseconds));
                rest
            }
            [option, rest @ ..]
                if command == "diff" && option == "--metadata" && !parsed.metadata =>
            {
                parsed.metadata = true;
                rest
            }
            [option, value, rest @ ..]
                if command == "diff" && option == "--path" && parsed.path.is_none() =>
            {
                parsed.path = Some(value.as_encoded_bytes());
                rest
            }
            _ => return Err(Error::Invalid),
        };
    }
    Ok(parsed)
}

fn run_bulk(
    command: &str,
    args: &[OsString],
    cancelled: Arc<AtomicBool>,
) -> std::result::Result<u8, EditError> {
    let count = if command == "diff" { 2 } else { 3 };
    let parsed = args
        .get(count..)
        .ok_or(Error::Invalid)
        .and_then(|options| bulk_options(command, options));
    let options = parsed.inspect_err(|_| eprintln!("{USAGE}"))?;
    let deadline = options
        .timeout
        .map(|timeout| Instant::now().checked_add(timeout).ok_or(Error::TooLarge))
        .transpose()?;
    let control = OperationControl::new(cancelled, deadline);
    control.check()?;
    match command {
        "diff" => Ok(u8::from(diff(&args[0], &args[1], &options, &control)?)),
        "import" => {
            let source = open_directory(Path::new(&args[1]))?;
            let volume = open_directory(Path::new(&args[0]))?;
            let mut editor = Editor::open_controlled(volume, &control)?;
            let outcome =
                editor.import_tree_controlled(source, args[2].as_encoded_bytes(), &control);
            let checkpoint = editor.finish();
            if outcome == Err(Error::Cancelled.into()) {
                checkpoint?;
                return Err(Error::Cancelled.into());
            }
            outcome?;
            checkpoint.inspect_err(|_| {
                eprintln!("The edit committed. Run sync to retry the checkpoint.")
            })?;
            Ok(0)
        }
        "export" => {
            let volume = open_directory(Path::new(&args[0]))?;
            Reference::open_controlled(volume, &control)?.export_tree_controlled(
                args[1].as_encoded_bytes(),
                Path::new(&args[2]),
                &control,
            )?;
            Ok(0)
        }
        _ => unreachable!(),
    }
}

fn diff(
    left: &OsString,
    right: &OsString,
    options: &BulkOptions<'_>,
    control: &OperationControl,
) -> Result<bool> {
    let left_dir = open_directory(Path::new(left))?;
    let right_dir = open_directory(Path::new(right))?;
    let a = rustix::fs::fstat(&left_dir).map_err(|_| Error::Io)?;
    let b = rustix::fs::fstat(&right_dir).map_err(|_| Error::Io)?;
    let left = Reference::open_controlled(left_dir, control)?;
    // Two names for the very same directory must not acquire its lock twice.
    let right = if (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino) {
        None
    } else {
        Some(Reference::open_controlled(right_dir, control)?)
    };
    let stdout = io::stdout();
    let fd = stdout.as_fd();
    let stat = rustix::fs::fstat(fd).map_err(|_| Error::Io)?;
    let sink = DiffOutput {
        fd,
        control,
        pipe: FileType::from_raw_mode(stat.st_mode) == FileType::Fifo,
    };
    compare_at_controlled(
        &left,
        right.as_ref().unwrap_or(&left),
        options.path.unwrap_or(b"."),
        options.metadata,
        io::BufWriter::new(sink),
        control,
    )
}

struct DiffOutput<'a> {
    fd: BorrowedFd<'a>,
    control: &'a OperationControl,
    pipe: bool,
}

impl Write for DiffOutput<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.flush()?;
        if !self.pipe || bytes.is_empty() {
            return Ok(rustix::io::write(self.fd, bytes)?);
        }
        let mut fds = [PollFd::from_borrowed_fd(self.fd, PollFlags::OUT)];
        let interval = Timespec {
            tv_sec: 0,
            tv_nsec: 20_000_000,
        };
        loop {
            self.flush()?;
            match poll(&mut fds, Some(&interval)) {
                Ok(0) | Err(Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
                Ok(_) => {
                    self.flush()?;
                    // Use the POSIX minimum PIPE_BUF after waiting for writable space.
                    return Ok(rustix::io::write(self.fd, &bytes[..bytes.len().min(512)])?);
                }
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.control
            .check()
            .map_err(|_| io::ErrorKind::TimedOut.into())
    }
}

fn run(command: &str, args: &[OsString]) -> std::result::Result<(), EditError> {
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
    let dir = open_directory(path)?;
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

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().collect();
    let command = args.get(1).and_then(|a| a.to_str()).unwrap_or("");
    if matches!(command, "import" | "export" | "diff") {
        let failure = ExitCode::from(if command == "diff" { 2 } else { 1 });
        let cancelled = Arc::new(AtomicBool::new(false));
        for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            if let Err(error) = signal_hook::flag::register(signal, cancelled.clone()) {
                eprintln!("Error: {error}");
                return failure;
            }
        }
        return match run_bulk(command, &args[2..], cancelled.clone()) {
            Ok(status) => ExitCode::from(status),
            Err(EditError::Volume(Error::Cancelled)) => {
                if cancelled.load(Ordering::Relaxed) {
                    eprintln!("Error: Cancelled");
                    ExitCode::from(130)
                } else {
                    eprintln!("Error: Deadline exceeded");
                    ExitCode::from(124)
                }
            }
            Err(error) => {
                eprintln!("Error: {error:?}");
                failure
            }
        };
    }
    match run(command, &args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error:?}");
            ExitCode::FAILURE
        }
    }
}
