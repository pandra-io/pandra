//! A child process that runs one of the calling test binary's own `#[ignore]`d helper tests, so a
//! test can exercise locks, sockets, and crashes across real processes without a binary target.

use std::ffi::OsStr;
use std::io::{BufRead as _, BufReader};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

/// The environment variable that tells a helper test which role it plays; helpers do nothing
/// without it, so running every ignored test by hand is harmless.
pub const CHILD_ENV: &str = "PANDRA_TEST_CHILD";

/// How long [`ChildTest::wait_line`] waits for a line before failing the test.
const LINE_TIMEOUT: Duration = Duration::from_secs(10);

/// A child process running a helper test of the current test binary.
///
/// The child's stdin is a pipe the helper can wait on; it closes when [`wait`](Self::wait) or
/// [`kill`](Self::kill) is called or the value is dropped. A child still running when the value is
/// dropped is killed, so a failing test leaves no process behind.
#[derive(Debug)]
pub struct ChildTest {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl ChildTest {
    /// Runs the ignored helper test `test_name` of the current test binary with
    /// [`CHILD_ENV`] set to `role` and the variables in `env`.
    ///
    /// # Panics
    ///
    /// When the process cannot be started.
    pub fn spawn(test_name: &str, role: &str, env: &[(&str, &OsStr)]) -> ChildTest {
        Self::start(test_name, role, env, &["--ignored"])
    }

    /// Runs the test `test_name` of the current test binary again, with [`CHILD_ENV`] set to
    /// `role` and the variables in `env`: a test that plays its own child half when it finds
    /// `role`, such as one that sets a limit the whole process takes.
    ///
    /// # Panics
    ///
    /// When the process cannot be started.
    pub fn rerun(test_name: &str, role: &str, env: &[(&str, &OsStr)]) -> ChildTest {
        Self::start(test_name, role, env, &[])
    }

    /// Runs the test `test_name` of the current test binary with `args` added.
    fn start(test_name: &str, role: &str, env: &[(&str, &OsStr)], args: &[&str]) -> ChildTest {
        let mut command = Command::new(std::env::current_exe().expect("the test binary"));
        command
            .args(["--exact", test_name])
            .args(args)
            .arg("--nocapture")
            .env(CHILD_ENV, role)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = command.spawn().expect("start the child");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("the child's stdout is piped");
        // A thread reads the lines so that waiting for one can time out.
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        ChildTest {
            child,
            stdin,
            lines,
        }
    }

    /// Reads the child's output until a line equals `expected`.
    ///
    /// # Panics
    ///
    /// When the child's output ends or 10 seconds pass first.
    pub fn wait_line(&mut self, expected: &str) {
        let deadline = Instant::now() + LINE_TIMEOUT;
        let mut seen = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) if line == expected => return,
                Ok(line) => seen.push(line),
                Err(RecvTimeoutError::Timeout) => {
                    panic!("no line {expected:?} within {LINE_TIMEOUT:?}; saw {seen:?}")
                }
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("the child's output ended before {expected:?}; saw {seen:?}")
                }
            }
        }
    }

    /// Kills the child with SIGKILL, as a crash would, and reaps it.
    ///
    /// # Panics
    ///
    /// When the signal cannot be sent.
    pub fn kill(&mut self) {
        // Killed before its stdin closes, which would let a helper that waits on it finish its
        // work first.
        self.child.kill().expect("kill the child");
        self.child.wait().expect("reap the child");
        self.stdin = None;
    }

    /// Closes the child's stdin, which tells a helper that waits on it to finish, and waits for
    /// the child to exit.
    ///
    /// # Panics
    ///
    /// When the child cannot be waited for.
    pub fn wait(&mut self) -> ExitStatus {
        self.stdin = None;
        self.child.wait().expect("wait for the child")
    }
}

impl Drop for ChildTest {
    fn drop(&mut self) {
        // Errors mean the child already ended.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The file-size limit a helper test set on its own process, held while the value lives.
#[derive(Debug)]
#[must_use = "SIGXFSZ ends the process again once the value is dropped"]
pub struct FileSizeLimit {
    _signal: tokio::signal::unix::Signal,
    _runtime: tokio::runtime::Runtime,
}

/// Limits every file the calling process writes to `bytes`, as a full disk would, so a write past
/// it fails with EFBIG instead of SIGXFSZ ending the process. The limit holds for the whole
/// process, so only a helper test that [`ChildTest`] runs sets it.
///
/// # Panics
///
/// When SIGXFSZ cannot be handled or the limit cannot be set.
pub fn limit_file_size(bytes: u64) -> FileSizeLimit {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()
        .expect("a runtime that handles signals");
    let signal = {
        let _entered = runtime.enter();
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::from_raw(
            rustix::process::Signal::XFSZ.as_raw(),
        ))
        .expect("handle SIGXFSZ")
    };
    let limit = rustix::process::Rlimit {
        current: Some(bytes),
        ..rustix::process::getrlimit(rustix::process::Resource::Fsize)
    };
    rustix::process::setrlimit(rustix::process::Resource::Fsize, limit).expect("limit");
    FileSizeLimit {
        _signal: signal,
        _runtime: runtime,
    }
}
