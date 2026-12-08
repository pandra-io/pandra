//! The terminal while the console holds it: raw mode, the alternate screen, bracketed paste, a
//! hidden cursor, and mouse reporting unless the configuration turns it off, set and restored in
//! the order Codex's TUI uses (`codex-rs/tui/src/tui.rs`).
//!
//! Who owns the terminal is kept in one place, [`STATE`], so that [`restore_terminal`], which a
//! signal or a panic calls from wherever it happens, restores it only while the console holds it:
//! a command the console handed the terminal to restores its own.

use std::io::{self, Write};
use std::sync::{Mutex, MutexGuard, PoisonError};

use ratatui::crossterm::cursor::{Hide, Show};
use ratatui::crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

use crate::mouse::Mouse;

/// Who owns the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Not the console: it has not opened, or it has closed.
    Idle,
    /// The console, in its mode, or on its way into it.
    Active,
    /// A command the console handed the terminal to.
    Suspended,
}

/// Who owns the terminal. Changes of the mode happen with it locked, so a restore never runs
/// halfway through one.
static STATE: Mutex<State> = Mutex::new(State::Idle);

/// The state, locked.
fn state() -> MutexGuard<'static, State> {
    // A holder that panicked must not stop the terminal from coming back.
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Puts the terminal back as it was before the console, when the console holds it: leaves the
/// alternate screen, turns mouse reporting off, shows the cursor, and turns raw mode off. It does nothing when the console
/// has not opened or has closed, or while a command it handed the terminal to holds it, since
/// that command keeps its own cleanup. For a process that exits on a signal.
pub fn restore_terminal() {
    let mut state = state();
    if *state == State::Active {
        leave(&mut io::stdout());
        *state = State::Idle;
    }
}

/// Holds the terminal in the console's mode and puts it back when dropped.
#[derive(Debug)]
pub(crate) struct TerminalGuard {
    stdout: io::Stdout,
    /// Whether the console reads the mouse, which [`resume`](Self::resume) turns on again.
    mouse: Mouse,
}

impl TerminalGuard {
    /// Turns raw mode on, enters the alternate screen, turns bracketed paste on, so that a pasted
    /// value arrives as one paste and not as keys, and hides the cursor.
    ///
    /// # Errors
    ///
    /// When the terminal cannot be put in raw mode or written; what was turned on is turned off
    /// again.
    pub(crate) fn enter() -> io::Result<Self> {
        let mut guard = Self {
            stdout: io::stdout(),
            mouse: Mouse::Off,
        };
        guard.resume()?;
        Ok(guard)
    }

    /// Turns mouse reporting on or off, as `mouse` says, and keeps it so after a command the
    /// console handed the terminal to, as lazygit's gocui turns its screen's mouse on and off.
    ///
    /// # Errors
    ///
    /// When the terminal cannot be written.
    pub(crate) fn set_mouse(&mut self, mouse: Mouse) -> io::Result<()> {
        self.mouse = mouse;
        let state = state();
        if *state != State::Active {
            return Ok(());
        }
        match mouse {
            Mouse::On => execute!(self.stdout, EnableMouseCapture),
            Mouse::Off => execute!(self.stdout, DisableMouseCapture),
        }
    }

    /// Leaves the console's mode for a command that takes the terminal.
    pub(crate) fn suspend(&mut self) {
        let mut state = state();
        if *state == State::Active {
            leave(&mut self.stdout);
        }
        *state = State::Suspended;
    }

    /// Turns raw mode on, on the main screen, while the console reads a key there after a handed
    /// command; a restore then turns it off again.
    ///
    /// # Errors
    ///
    /// When the terminal cannot be put in raw mode.
    pub(crate) fn raw_on_main_screen(&mut self) -> io::Result<()> {
        // What was written before reaches the screen before the keys are read.
        self.stdout.flush()?;
        let mut state = state();
        *state = State::Active;
        enable_raw_mode()
    }

    /// Takes the console's mode again after [`suspend`](Self::suspend).
    ///
    /// # Errors
    ///
    /// As [`enter`](Self::enter).
    pub(crate) fn resume(&mut self) -> io::Result<()> {
        let mut state = state();
        // Marked first, so a failure halfway is still undone by a restore or the drop.
        *state = State::Active;
        enable_raw_mode()?;
        // Cleared as well, since the first frame draws only the cells that are not blank, and a
        // terminal that keeps what the alternate screen held would show it in the others.
        execute!(
            self.stdout,
            EnterAlternateScreen,
            Clear(ClearType::All),
            EnableBracketedPaste,
            Hide
        )?;
        if self.mouse == Mouse::On {
            execute!(self.stdout, EnableMouseCapture)?;
        }
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
        *state() = State::Idle;
    }
}

/// Turns mouse reporting off, whether it was on or not, leaves the alternate screen, turns
/// bracketed paste and raw mode off, and shows the cursor, each whatever the others did, since
/// nothing can be done about a terminal that cannot be written.
fn leave(stdout: &mut impl Write) {
    let _ = execute!(stdout, DisableMouseCapture);
    let _ = execute!(stdout, LeaveAlternateScreen, DisableBracketedPaste);
    let _ = disable_raw_mode();
    let _ = execute!(stdout, Show);
    let _ = stdout.flush();
}
