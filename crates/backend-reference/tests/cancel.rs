use backend_reference::create_demo;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::Errno,
    process::{Pid, Signal, kill_process},
};
use std::{
    ffi::OsStr,
    fs::{self, File, TryLockError},
    io::Read,
    path::Path,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Running(Child);

impl Running {
    fn spawn(args: &[&OsStr], stdout: Stdio) -> Self {
        Self(
            cli(args)
                .stdout(stdout)
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    }

    #[track_caller]
    fn wait_until(&mut self, mut condition: impl FnMut() -> bool) {
        let limit = Instant::now() + Duration::from_secs(30);
        while !condition() {
            if let Some(status) = self.0.try_wait().unwrap() {
                let mut stderr = String::new();
                self.0
                    .stderr
                    .take()
                    .unwrap()
                    .read_to_string(&mut stderr)
                    .unwrap();
                panic!("exited before reaching the test checkpoint ({status}): {stderr}");
            }
            assert!(
                Instant::now() < limit,
                "timed out waiting for the test checkpoint"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn signal(&self, signal: Signal) {
        let pid = Pid::from_raw(i32::try_from(self.0.id()).unwrap()).unwrap();
        kill_process(pid, signal).unwrap();
    }

    fn interrupt(&mut self, signal: Signal, deadline: Option<Instant>) {
        if let Some(deadline) = deadline {
            // Expire an actual running operation at a checkpoint observed by
            // the test, independently of filesystem or CPU speed.
            self.signal(Signal::STOP);
            thread::sleep(
                deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(100),
            );
            self.signal(Signal::CONT);
            self.expect_exit(124, "Deadline exceeded");
        } else {
            self.signal(signal);
            self.expect_exit(130, "Cancelled");
        }
    }

    fn expect_exit(&mut self, code: i32, message: &str) {
        let limit = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < limit, "cancelled command did not exit");
            thread::sleep(Duration::from_millis(5));
        };
        let mut stderr = String::new();
        self.0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert_eq!(status.code(), Some(code), "{stderr}");
        assert!(stderr.contains(message), "{stderr}");
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn cli(args: &[&OsStr]) -> Command {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_backend-reference"));
    cli.args(args);
    cli
}

fn run(args: &[&OsStr]) -> Output {
    let output = cli(args).output().unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    output
}

fn assert_locked(volume: &Path) {
    assert!(matches!(
        File::open(volume).unwrap().try_lock(),
        Err(TryLockError::WouldBlock)
    ));
}

fn assert_unlocked(volume: &Path) {
    File::open(volume).unwrap().try_lock().unwrap();
    run(&[OsStr::new("check"), volume.as_os_str()]);
}

#[test]
fn cancelled_bulk_commands_roll_back_or_remove_staging_and_unlock() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("fixture");
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    let output_parent = temp.path().join("exports");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&output_parent).unwrap();
    create_demo(&left).unwrap();
    create_demo(&right).unwrap();
    // Many names fill the diff pipe. The large file spills uncommitted WAL
    // pages well before its import finishes, even when visited last.
    const FILES: usize = 1_024;
    const TIMEOUT: Duration = Duration::from_secs(12);
    let milliseconds = TIMEOUT.as_millis().to_string();
    let suffix = "x".repeat(170);
    for i in 0..FILES {
        fs::write(source.join(format!("{i:06}-{suffix}")), [0x51; 512]).unwrap();
    }
    fs::write(source.join("bulk"), vec![0x51; 16 << 20]).unwrap();

    let original = fs::read(left.join("volume.sqlite")).unwrap();
    let capture = OsStr::new("capture");
    let import = [
        OsStr::new("import"),
        left.as_os_str(),
        source.as_os_str(),
        capture,
    ];
    for timeout in [false, true] {
        let mut args = import.to_vec();
        if timeout {
            args.extend([OsStr::new("--timeout-ms"), OsStr::new(&milliseconds)]);
        }
        let mut child = Running::spawn(&args, Stdio::null());
        let deadline = timeout.then(|| Instant::now() + TIMEOUT);
        child.wait_until(|| {
            fs::metadata(left.join("volume.sqlite-wal")).is_ok_and(|m| m.len() > 32)
        });
        assert_locked(&left);
        child.interrupt(Signal::INT, deadline);
        assert_eq!(fs::read(left.join("volume.sqlite")).unwrap(), original);
        assert_eq!(fs::read_dir(&left).unwrap().count(), 1);
        assert_unlocked(&left);
    }
    run(&import);

    let destination = output_parent.join("capture");
    let export = [
        OsStr::new("export"),
        left.as_os_str(),
        capture,
        destination.as_os_str(),
    ];
    for timeout in [false, true] {
        let mut args = export.to_vec();
        if timeout {
            args.extend([OsStr::new("--timeout-ms"), OsStr::new(&milliseconds)]);
        }
        let mut child = Running::spawn(&args, Stdio::null());
        let deadline = timeout.then(|| Instant::now() + TIMEOUT);
        child.wait_until(|| {
            fs::read_dir(&output_parent)
                .unwrap()
                .flatten()
                .any(|entry| {
                    entry
                        .file_name()
                        .as_encoded_bytes()
                        .starts_with(b".rustfs-export-")
                        && fs::read_dir(entry.path().join("tree"))
                            .is_ok_and(|mut files| files.next().is_some())
                })
        });
        assert_locked(&left);
        child.interrupt(Signal::TERM, deadline);
        assert_eq!(fs::read_dir(&output_parent).unwrap().count(), 0);
        assert_unlocked(&left);
    }

    run(&[OsStr::new("mkdir"), right.as_os_str(), capture]);
    let diff = [
        OsStr::new("diff"),
        left.as_os_str(),
        right.as_os_str(),
        OsStr::new("--path"),
        capture,
    ];
    let mut child = Running::spawn(&diff, Stdio::piped());
    let mut stdout = child.0.stdout.take().unwrap();
    let mut fds = [PollFd::new(&stdout, PollFlags::IN)];
    let no_wait = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    child.wait_until(|| {
        poll(&mut fds, Some(&no_wait)).unwrap() > 0 && fds[0].revents().contains(PollFlags::IN)
    });
    let mut byte = [0];
    stdout.read_exact(&mut byte).unwrap();
    assert_eq!(byte, [b'o']); // The first difference starts with "only-left".
    assert_locked(&left);
    assert_locked(&right);
    child.signal(Signal::INT);
    child.expect_exit(130, "Cancelled");
    assert_unlocked(&left);
    assert_unlocked(&right);

    for args in [import.as_slice(), export.as_slice(), diff.as_slice()] {
        let mut args = args.to_vec();
        args.extend([OsStr::new("--timeout-ms"), OsStr::new("0")]);
        let output = cli(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(124), "{output:?}");
        assert!(output.stdout.is_empty());
    }
    assert_eq!(fs::read_dir(&output_parent).unwrap().count(), 0);
}

#[test]
fn diff_timeout_unlocks_both_volumes_when_output_cannot_be_written() {
    let temp = tempfile::tempdir().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    create_demo(&left).unwrap();
    create_demo(&right).unwrap();
    run(&[OsStr::new("mkdir"), right.as_os_str(), OsStr::new("extra")]);

    // Fill the pipe before spawning diff so the test does not depend on the OS
    // pipe capacity or on timing a large SQLite validation within a deadline.
    let (reader, writer) = std::io::pipe().unwrap();
    let flags = fcntl_getfl(&writer).unwrap();
    fcntl_setfl(&writer, flags | OFlags::NONBLOCK).unwrap();
    loop {
        match rustix::io::write(&writer, &[b'x'; 512]) {
            Ok(_) => (),
            Err(Errno::AGAIN) => break,
            Err(error) => panic!("could not fill pipe: {error}"),
        }
    }
    fcntl_setfl(&writer, flags).unwrap();
    let args = [
        OsStr::new("diff"),
        left.as_os_str(),
        right.as_os_str(),
        OsStr::new("--timeout-ms"),
        OsStr::new("10000"),
    ];
    let mut child = Running::spawn(&args, Stdio::from(writer));
    child.wait_until(|| {
        matches!(
            File::open(&right).unwrap().try_lock(),
            Err(TryLockError::WouldBlock)
        )
    });
    assert_locked(&left);
    child.expect_exit(124, "Deadline exceeded");
    drop(reader);
    assert_unlocked(&left);
    assert_unlocked(&right);
}
