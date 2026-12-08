//! The signal watcher: SIGINT, SIGTERM, and SIGHUP stop a run in the order its harness needs, a
//! harness on the terminal gets the terminal's interrupt keys itself, a command waiting for a
//! detached run's hand-over passes the signals on to the run's owner, and every other command
//! ends as the signal's default action would, with the terminal as it was.
//!
//! The watcher is a thread with its own runtime, so that signals are seen even while the
//! command's thread is blocked, as it is while a prompt waits for an answer.

use std::io;
use std::process;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread::{self, JoinHandle};

use std::process::ExitCode;

use pandra_fs::CancelToken;
use pandra_ops::Context;
use rustix::process::{Pid, Signal};
use rustix::termios::{OptionalActions, Termios};
use tokio::runtime::{Builder, Runtime};
use tokio::signal::unix::{self, SignalKind};

use crate::output::{self, Stream};
use crate::progress;

/// What a shell adds to a signal's number for the exit code of a process the signal ended.
pub(crate) const SIGNAL_EXIT_BASE: i32 = 128;

/// A blocking standard input read cannot observe the cancellation token, so a signal ends it
/// ([`start_reading_input`]).
static READING_INPUT: AtomicBool = AtomicBool::new(false);

/// The last signal the watcher acted on, or 0 before one came: a read of standard input that
/// starts after it ends the process as the signal would, since the token it cancelled cannot stop
/// the read.
static RECEIVED: AtomicI32 = AtomicI32::new(0);

/// An editor runs in Pandra's process group and gets the terminal's Ctrl-C itself, so Pandra
/// ignores it meanwhile and reports how the editor ended, as Git does around its editor.
pub(crate) static EDITING: AtomicBool = AtomicBool::new(false);

/// A run in [`SignalMode::Tui`] reached the start of its harness, which takes the terminal and gets
/// its interrupt keys from then on.
pub(crate) static HARNESS_STARTING: AtomicBool = AtomicBool::new(false);

/// The process ID of a detached run's owner while the command waits for its hand-over in
/// [`SignalMode::Detach`]; `None` before the owner has started, and again before the command reaps
/// an owner that did not hand the run over, whose PID may then name another process. The command
/// holds it from before it starts the owner until it has stored the owner's PID, so that a signal
/// that comes meanwhile waits for the PID instead of ending the command while the owner runs on.
static DETACH_OWNER: Mutex<Option<Pid>> = Mutex::new(None);

/// The signal that stopped a command in [`SignalMode::Cancel`], or 0 before one came.
static STOPPED_BY: AtomicI32 = AtomicI32::new(0);

/// What the signals do.
#[derive(Debug, Clone)]
pub(crate) enum SignalMode {
    /// A run: the first signal cancels `cancel`, so the run interrupts its harness and records how
    /// it ended, and a second SIGINT cancels `hard`, which skips every wait of the stop.
    Run {
        /// The token of the run's context.
        cancel: CancelToken,
        /// The token that makes a stopping run skip its waits.
        hard: CancelToken,
    },
    /// A run whose harness takes over the terminal and shares Pandra's process group: once it
    /// starts ([`HARNESS_STARTING`]), the terminal's SIGINT and SIGQUIT reach it directly and
    /// Pandra ignores them; before, they cancel `cancel` as a run's first SIGINT does. SIGTERM and
    /// SIGHUP cancel `cancel`, and the run forwards the stop to the harness and waits for it.
    Tui {
        /// The token of the run's context.
        cancel: CancelToken,
    },
    /// A command waiting for the hand-over of a detached run, whose owner shares its process
    /// group: the terminal's SIGINT and SIGQUIT reach the owner directly, so the command ignores
    /// them, and it passes SIGTERM and SIGHUP on to the owner ([`DETACH_OWNER`]), also those that
    /// come while the command starts the owner. Without an owner in its process group, before the
    /// command starts the owner or once the owner has left the group at the hand-over, a signal
    /// ends the command as in [`SignalMode::Exit`].
    Detach,
    /// A dry run or a followed log: the first signal is recorded ([`stopped`]) and cancels
    /// `cancel`, so a fetch stops and reaps its `git` children and releases its lock and temporary
    /// checkout before the command ends, and a log stops at its next wait; a second one ends the
    /// process at once.
    Cancel {
        /// The token of the dry run's context.
        cancel: CancelToken,
    },
    /// Any other command: a signal ends the process with 128 plus its number.
    Exit,
    /// The console: while it draws, raw mode keeps Ctrl-C a key, and a signal (SIGTERM, SIGHUP,
    /// or a SIGINT or SIGQUIT from another process) restores the terminal and ends the process
    /// with 128 plus its number. While it has handed the terminal to a command, `current` holds
    /// that command's mode, which the signals follow ([`handing_off`]).
    Console {
        /// The mode of the command the console handed the terminal to, if any.
        current: Arc<Mutex<Option<SignalMode>>>,
    },
}

impl SignalMode {
    /// A run's mode, with new tokens.
    pub(crate) fn run() -> Self {
        SignalMode::Run {
            cancel: CancelToken::new(),
            hard: CancelToken::new(),
        }
    }
}

/// The thread that watches for signals until the process exits.
#[derive(Debug)]
pub(crate) struct SignalWatcher {
    /// Never joined, since it watches as long as the process lives; `None` when the handlers
    /// could not be installed, and the signals keep their default actions.
    _thread: Option<JoinHandle<()>>,
}

/// Terminal attributes to put back before the process exits on a signal: a prompt that puts the
/// terminal on standard input in raw mode saves the attributes it replaced here, and takes them
/// back when it is done.
#[derive(Debug)]
pub(crate) struct TerminalRestore {
    saved: Mutex<Option<Termios>>,
}

/// The attributes of the terminal while a prompt holds it.
pub(crate) static TERMINAL: TerminalRestore = TerminalRestore {
    saved: Mutex::new(None),
};

impl TerminalRestore {
    /// Saves `attributes`, the terminal's before a prompt changes them, until [`Self::restore`].
    pub(crate) fn hold(&self, attributes: Termios) {
        *self.saved() = Some(attributes);
    }

    /// Whether a prompt holds the terminal.
    fn is_held(&self) -> bool {
        self.saved().is_some()
    }

    /// Puts the saved attributes back on the terminal, if any were saved.
    pub(crate) fn restore(&self) {
        if let Some(saved) = self.saved().take() {
            // Best effort: the process exits next either way.
            let _ = rustix::termios::tcsetattr(io::stdin(), OptionalActions::Now, &saved);
        }
    }

    fn saved(&self) -> MutexGuard<'_, Option<Termios>> {
        // The process is exiting when this matters most, so a holder that panicked must not stop
        // the terminal from coming back.
        self.saved.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The handlers the watcher reads.
struct Signals {
    interrupt: unix::Signal,
    terminate: unix::Signal,
    hangup: unix::Signal,
    /// Watched only while a harness or a detached run's owner may have the terminal's keys;
    /// otherwise SIGQUIT keeps its default action.
    quit: Option<unix::Signal>,
}

/// Starts watching for SIGINT, SIGTERM, and SIGHUP as `mode` says, and returns once the handlers
/// are installed, so that a signal sent after the command started is never handled by its default
/// action.
pub(crate) fn start_watcher(mode: SignalMode) -> SignalWatcher {
    let (installed, wait) = mpsc::channel();
    let thread = thread::Builder::new()
        .name("signals".to_owned())
        .spawn(move || {
            let Ok((runtime, signals)) = install(&mode) else {
                // Dropping the sender tells the command not to wait.
                return;
            };
            // The command waits for this; if it is gone, there is no one to tell.
            let _ = installed.send(());
            runtime.block_on(watch(&mode, signals));
        })
        .ok();
    // An error means that the thread ended without installing the handlers.
    let _ = wait.recv();
    SignalWatcher { _thread: thread }
}

/// A runtime of the watcher's own and the handlers `mode` needs, installed in it.
fn install(mode: &SignalMode) -> io::Result<(Runtime, Signals)> {
    let runtime = Builder::new_current_thread().enable_io().build()?;
    let signals = {
        let _entered = runtime.enter();
        Signals {
            interrupt: unix::signal(SignalKind::interrupt())?,
            terminate: unix::signal(SignalKind::terminate())?,
            hangup: unix::signal(SignalKind::hangup())?,
            quit: match mode {
                // A command the console hands the terminal to may be a TUI run.
                SignalMode::Tui { .. } | SignalMode::Detach | SignalMode::Console { .. } => {
                    Some(unix::signal(SignalKind::quit())?)
                }
                SignalMode::Run { .. } | SignalMode::Cancel { .. } | SignalMode::Exit => None,
            },
        }
    };
    Ok((runtime, signals))
}

/// Acts on each signal as `mode` says, until the process exits.
async fn watch(mode: &SignalMode, mut signals: Signals) {
    loop {
        let received = tokio::select! {
            Some(()) = signals.interrupt.recv() => Signal::INT,
            Some(()) = signals.terminate.recv() => Signal::TERM,
            Some(()) = signals.hangup.recv() => Signal::HUP,
            Some(()) = recv(signals.quit.as_mut()) => Signal::QUIT,
            // The runtime is shutting down, which only happens as the process exits.
            else => return,
        };
        let handed;
        let mode = match mode {
            SignalMode::Console { current } => {
                let Some(command) = lock(current).clone() else {
                    exit_on(received);
                };
                handed = command;
                &handed
            }
            mode => mode,
        };
        if received == Signal::INT && EDITING.load(Ordering::SeqCst) {
            continue;
        }
        let interrupt_key = received == Signal::INT || received == Signal::QUIT;
        if interrupt_key
            && matches!(mode, SignalMode::Tui { .. })
            && HARNESS_STARTING.load(Ordering::SeqCst)
        {
            continue;
        }
        // Stored before `READING_INPUT` is read, as `start_reading_input` stores that before it
        // reads this, so that one of the two sees the other and the read never waits on.
        RECEIVED.store(received.as_raw(), Ordering::SeqCst);
        // A prompt that holds the terminal cannot see a token while it waits for a key.
        if TERMINAL.is_held() || READING_INPUT.load(Ordering::SeqCst) {
            exit_on(received);
        }
        match mode {
            SignalMode::Run { cancel, hard } => {
                if cancel.is_cancelled() && received == Signal::INT {
                    hard.cancel();
                } else {
                    cancel.cancel();
                }
            }
            SignalMode::Tui { cancel } => cancel.cancel(),
            SignalMode::Cancel { cancel } => {
                if cancel.is_cancelled() {
                    exit_on(received);
                }
                // Recorded first, so the command finds it once the token has stopped its work.
                STOPPED_BY.store(received.as_raw(), Ordering::SeqCst);
                cancel.cancel();
            }
            SignalMode::Detach => pass_on(received),
            // A console is never handed to a console.
            SignalMode::Exit | SignalMode::Console { .. } => exit_on(received),
        }
    }
}

/// The exit code of a command a signal stopped in [`SignalMode::Cancel`], 128 plus the signal's
/// number, whatever its operation returned; `None` when no signal came. Such a command prints
/// nothing.
pub(crate) fn stopped() -> Option<ExitCode> {
    let signal = STOPPED_BY.load(Ordering::SeqCst);
    (signal != 0)
        .then(|| ExitCode::from(u8::try_from(SIGNAL_EXIT_BASE + signal).unwrap_or(u8::MAX)))
}

/// Marks the start of a blocking read of standard input, which a signal then ends; a signal the
/// watcher acted on before ends the process now.
pub(crate) fn start_reading_input() {
    READING_INPUT.store(true, Ordering::SeqCst);
    if let Some(signal) = Signal::from_named_raw(RECEIVED.load(Ordering::SeqCst)) {
        exit_on(signal);
    }
}

/// Marks the end of a read that [`start_reading_input`] started.
pub(crate) fn end_reading_input() {
    READING_INPUT.store(false, Ordering::SeqCst);
}

/// `cx` stopped by the tokens the signal watcher cancels in `signals`.
pub(crate) fn with_signals(cx: Context, signals: &SignalMode) -> Context {
    match signals {
        SignalMode::Run { cancel, hard } => cx
            .with_cancel(cancel.clone())
            .with_hard_cancel(hard.clone()),
        SignalMode::Tui { cancel } | SignalMode::Cancel { cancel } => {
            cx.with_cancel(cancel.clone())
        }
        SignalMode::Detach | SignalMode::Exit | SignalMode::Console { .. } => cx,
    }
}

/// While it lives, the signals follow `mode`, the mode of a command the console hands the
/// terminal to; when it is dropped, they follow the console again, and the state the command's
/// signals left is cleared for the next one.
#[must_use]
pub(crate) struct HandoffSignals<'a> {
    current: &'a Mutex<Option<SignalMode>>,
}

/// Has the signals follow `mode` until the guard it returns is dropped.
pub(crate) fn handing_off(
    current: &Mutex<Option<SignalMode>>,
    mode: SignalMode,
) -> HandoffSignals<'_> {
    *lock(current) = Some(mode);
    HandoffSignals { current }
}

impl Drop for HandoffSignals<'_> {
    fn drop(&mut self) {
        *lock(self.current) = None;
        STOPPED_BY.store(0, Ordering::SeqCst);
        RECEIVED.store(0, Ordering::SeqCst);
        HARNESS_STARTING.store(false, Ordering::SeqCst);
    }
}

/// The process ID of a detached run's owner ([`DETACH_OWNER`]), locked.
pub(crate) fn detach_owner() -> MutexGuard<'static, Option<Pid>> {
    // The process may be exiting, so a holder that panicked must not stop a signal.
    DETACH_OWNER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `current`, locked, also when a holder panicked: the process may be exiting.
fn lock(current: &Mutex<Option<SignalMode>>) -> MutexGuard<'_, Option<SignalMode>> {
    current.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Passes `signal` on to the owner of a detached run while the owner shares the command's process
/// group, where it gets the terminal's keys itself, unless the command was starting the owner when
/// they came; otherwise ends the command as `signal` would.
fn pass_on(signal: Signal) {
    // Held until the command exits, if it does, so that it starts no owner meanwhile. While the
    // command starts the owner, it holds the lock, and a key sent then may have come before the
    // owner was in the group.
    let (held, starting) = match DETACH_OWNER.try_lock() {
        Ok(held) => (held, false),
        Err(TryLockError::Poisoned(poisoned)) => (poisoned.into_inner(), false),
        Err(TryLockError::WouldBlock) => (detach_owner(), true),
    };
    let owner = held.filter(|&owner| {
        rustix::process::getpgid(Some(owner)).is_ok_and(|group| group == rustix::process::getpgrp())
    });
    let Some(owner) = owner else {
        exit_on(signal);
    };
    if starting || (signal != Signal::INT && signal != Signal::QUIT) {
        // Best effort: an owner that has just exited ends the command with its own code.
        let _ = rustix::process::kill_process(owner, signal);
    }
}

/// The next delivery of a signal that may not be watched; never, when it is not.
async fn recv(signal: Option<&mut unix::Signal>) -> Option<()> {
    match signal {
        Some(signal) => signal.recv().await,
        None => std::future::pending().await,
    }
}

/// Ends the process as `signal` would, after erasing the line progress may be drawing, showing the
/// cursor it may have hidden, putting the terminal's attributes back, and stopping the Git fetches
/// that run in process groups of their own.
fn exit_on(signal: Signal) -> ! {
    let reset = progress::reset_on_exit(Stream::of(&io::stderr()));
    // Held until the process exits, so that the progress thread draws no frame after the line is
    // erased.
    let _stderr = output::stderr_last(&reset);
    // Only while the console holds the terminal; a command it handed the terminal to restores
    // its own, below.
    pandra_console::restore_terminal();
    TERMINAL.restore();
    // A fetch in a process group of its own does not get the terminal's signal.
    pandra_ops::stop_fetches();
    process::exit(SIGNAL_EXIT_BASE + signal.as_raw());
}
