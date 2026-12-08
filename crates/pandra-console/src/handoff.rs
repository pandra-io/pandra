//! Handing the terminal to a command: the console leaves the full screen, shows the command, runs
//! it in its own process, waits for Enter, and comes back, as lazygit does after a command.

use std::io::{self, Write as _};

use pandra_package::ShownCommand;
use pandra_protocol::CommandLine;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

use crate::terminal::TerminalGuard;
use crate::{Handoff, HandoffCommand};

/// What the console shows once a handed command has ended.
pub(crate) const PRESS_ENTER: &str = "Press Enter to return to the console";

/// What the user did at the line that follows a handed command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Returned {
    /// Enter: back to the console.
    Back,
    /// Ctrl-C, which closes the console there as it does on any screen.
    Close,
}

/// Runs `command` through `handoff` with the terminal as a shell would leave it, after a line that
/// shows the command line the handoff runs; then waits for Enter, or Ctrl-C, which closes the
/// console, and takes the full screen back. A command that cannot run is shown as an error; how a
/// command ended is its own output's to say.
///
/// # Errors
///
/// When the terminal cannot be written, read, or put back in the console's mode.
pub(crate) fn hand_over(
    guard: &mut TerminalGuard,
    handoff: &dyn Handoff,
    command: &HandoffCommand,
) -> io::Result<Returned> {
    guard.suspend();
    let mut stdout = io::stdout();
    let line = CommandLine::new(handoff.words_for(&command.args()));
    writeln!(stdout, "{}", ShownCommand(line.render()))?;
    stdout.flush()?;
    if let Err(error) = handoff.run(command) {
        writeln!(stdout, "error: {error}")?;
    }
    // Raw mode first, so that a Ctrl-C typed as soon as the line shows is the console's key, not
    // a signal; raw mode writes no carriage return of its own.
    guard.raw_on_main_screen()?;
    write!(stdout, "\r\n{PRESS_ENTER}")?;
    stdout.flush()?;
    let returned = loop {
        if let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            match key.code {
                KeyCode::Enter => break Returned::Back,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    break Returned::Close;
                }
                _ => {}
            }
        }
    };
    // Raw mode echoes nothing, so the line is ended here: the next text on the main screen, a
    // second handoff's command or the shell's prompt, starts a line of its own.
    write!(stdout, "\r\n")?;
    guard.resume()?;
    Ok(returned)
}
