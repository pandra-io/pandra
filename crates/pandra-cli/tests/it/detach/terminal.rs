//! A pseudo-terminal for the detach tests, which a helper makes its controlling terminal.

use std::fs;
use std::io::Read as _;
use std::mem::ManuallyDrop;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Mode, OFlags};
use rustix::io::FdFlags;
use rustix::process::setsid;
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

use crate::common::command_in;
use crate::runs::PATIENCE;

/// A pseudo-terminal that a helper made its controlling terminal, as a terminal emulator makes
/// one a shell's, with a thread that reads what it shows, as the emulator does.
pub(super) struct Terminal {
    /// The terminal's own end, which programs on the terminal read and write.
    own_end: OwnedFd,
    /// The terminal's device path, which only Linux's check of the owner's streams reads.
    #[cfg(target_os = "linux")]
    pub(super) path: PathBuf,
    /// What the terminal shows, in the chunks the thread read.
    pub(super) shown: Receiver<Vec<u8>>,
    /// Tells the thread to stop, which then closes the emulator's end.
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl Terminal {
    /// Makes a new pseudo-terminal the helper's controlling terminal. The terminal stays open
    /// until the helper exits or calls [`hang_up`](Self::hang_up): dropping it would close the
    /// terminal's own end, after which the reader closes the emulator's end, which hangs the
    /// terminal up and ends the helper with SIGHUP.
    pub(super) fn take() -> ManuallyDrop<Terminal> {
        setsid().expect("a session of the helper's own");
        let (master, terminal, path) = open_terminal();
        #[cfg(not(target_os = "linux"))]
        drop(path);
        rustix::process::ioctl_tiocsctty(&terminal).expect("the controlling terminal");
        let (sender, shown) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let reader = thread::spawn({
            let stop = Arc::clone(&stop);
            move || read_shown(master, &sender, &stop)
        });
        ManuallyDrop::new(Terminal {
            own_end: terminal,
            #[cfg(target_os = "linux")]
            path,
            shown,
            stop,
            reader: Some(reader),
        })
    }

    /// `pandra` with `args` in the project of the sandbox at `root`, with the terminal as its
    /// standard input and standard error, as a shell on the terminal starts it.
    pub(super) fn command(&self, root: &Path, args: &[&str]) -> Command {
        let bin = root.join("bin");
        let mut command = command_in(
            root,
            &root.join("reviewer"),
            args,
            &[("PATH", bin.to_str().expect("a UTF-8 directory"))],
        );
        command.stdin(self.copy()).stderr(self.copy());
        command
    }

    /// A copy of the terminal's own end.
    pub(super) fn copy(&self) -> OwnedFd {
        self.own_end.try_clone().expect("a copy of the terminal")
    }

    /// Starts the owner with `args` as [`command`](Self::command) does, with a pipe as its
    /// standard output, as the command starts it; the helper keeps none of the terminal's own
    /// end. Returns the owner and the pipe.
    pub(super) fn start(&self, root: &Path, args: &[&str]) -> (Child, ChildStdout) {
        let mut command = self.command(root, args);
        let mut owner = command
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the owner");
        drop(command);
        let stdout = owner.stdout.take().expect("the pipe");
        (owner, stdout)
    }

    /// Closes the emulator's end, as an emulator does when its window closes, which hangs the
    /// terminal up.
    pub(super) fn hang_up(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(reader) = self.reader.take() {
            reader.join().expect("the reader ends");
        }
    }
}

/// A new pseudo-terminal that is no process's controlling terminal: its emulator's end, its own
/// end, which programs on the terminal read and write, and the own end's path.
pub(crate) fn open_terminal() -> (OwnedFd, OwnedFd, PathBuf) {
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("a pseudo-terminal");
    rustix::io::fcntl_setfd(&master, FdFlags::CLOEXEC).expect("keep it from programs");
    grantpt(&master).expect("grant the terminal");
    unlockpt(&master).expect("unlock the terminal");
    let name = ptsname(&master, Vec::new()).expect("the terminal's name");
    let own_end = rustix::fs::open(
        name.as_c_str(),
        OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .expect("open the terminal");
    let path = PathBuf::from(name.to_str().expect("a UTF-8 name"));
    (master, own_end, path)
}

/// Sends what the terminal whose emulator's end is `master` shows to `sender`, until `stop` is
/// set or the read fails, then closes `master`.
fn read_shown(master: OwnedFd, sender: &Sender<Vec<u8>>, stop: &AtomicBool) {
    let master = fs::File::from(master);
    let mut buffer = [0; 4096];
    // How long a wait for output lasts before the thread looks at `stop` again.
    let tick = Timespec {
        tv_sec: 0,
        tv_nsec: 20_000_000,
    };
    while !stop.load(Ordering::SeqCst) {
        let mut ready = [PollFd::new(&master, PollFlags::IN)];
        match poll(&mut ready, Some(&tick)) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(_) => return,
        }
        match (&master).read(&mut buffer) {
            Ok(read @ 1..) if sender.send(buffer[..read].to_vec()).is_ok() => {}
            _ => return,
        }
    }
}

/// Reads what the terminal shows until it holds every one of `texts`, each after the one before.
pub(super) fn wait_for_shown(shown: &Receiver<Vec<u8>>, texts: &[&str]) -> String {
    let deadline = Instant::now() + PATIENCE;
    let mut bytes = Vec::new();
    loop {
        let seen = String::from_utf8_lossy(&bytes).into_owned();
        let mut rest = seen.as_str();
        let all = texts.iter().all(|text| {
            rest.find(text)
                .map(|at| rest = &rest[at + text.len()..])
                .is_some()
        });
        if all {
            return seen;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match shown.recv_timeout(left) {
            Ok(chunk) => bytes.extend(chunk),
            Err(error) => panic!("the terminal did not show {texts:?} ({error}): {seen:?}"),
        }
    }
}
