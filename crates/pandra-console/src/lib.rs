//! The console: Pandra's own full-screen interface on a terminal, which `pandra` alone opens.
//!
//! [`serve`] draws the console on the terminal until the user closes it. It calls the operations
//! of `pandra-ops` in its own process and hands the terminal to a command, such as a harness's
//! TUI, through the [`Handoff`] that the binary implements.

mod app;
mod clipboard;
pub mod display;
mod forms;
mod frame;
mod handoff;
mod item;
mod jobs;
mod layout;
mod list;
mod mouse;
mod names;
mod paging;
mod panes;
pub mod prompt_state;
mod prompter;
mod ready;
mod screen;
mod screens;
mod sections;
mod style;
mod terminal;
#[cfg(test)]
mod testing;
mod text;
mod used_by;
mod widgets;

use std::io::{self, Stdout};
use std::time::{Duration, Instant};

use pandra_fs::CancelToken;
use pandra_ops::Context;
use pandra_protocol::SessionId;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{self, Event, KeyEventKind};

use app::{App, Outcome};
use handoff::Returned;
use jobs::{CLOSE_WAIT, Jobs};
use mouse::Mouse;
use prompter::ConsolePrompter;
use sections::Section;
use style::Coloring;
use terminal::TerminalGuard;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use terminal::restore_terminal;

/// How long the console waits for a key before it looks at its jobs again.
const POLL: Duration = Duration::from_millis(50);

/// How often the shown screen is read again.
const RELOAD: Duration = Duration::from_secs(2);

/// What the console takes from the process besides the context.
#[derive(Debug, Clone, Copy)]
pub struct ConsoleOptions {
    /// Whether the screens use color, as `--color`, `NO_COLOR`, and `TERM` decide for standard
    /// output.
    pub color: bool,
}

/// Runs a command that needs the whole terminal, in the console's process, while the console has
/// left the full screen. It runs on the console's own thread.
pub trait Handoff {
    /// The command line of `pandra` with `args` after the console's global options, as the user
    /// would type it in a shell: what [`run`](Self::run) runs for a command of those arguments,
    /// which the console shows before it runs it, and what the keys pop-up names.
    fn words_for(&self, args: &[String]) -> Vec<String>;

    /// Runs `command` as the same command would run from a shell, and returns once it has ended.
    ///
    /// # Errors
    ///
    /// When the command cannot be started or its output cannot be written; how the command itself
    /// ended is its own output's to say.
    fn run(&self, command: &HandoffCommand) -> io::Result<()>;
}

/// A command the console hands the terminal to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffCommand {
    /// `pandra run REF --tui`.
    Run {
        /// The agent's reference or local name.
        reference: String,
    },
    /// `pandra run REF --dry-run`.
    DryRun {
        /// The agent's reference or local name.
        reference: String,
    },
    /// `pandra resume ID --tui`.
    Resume {
        /// The session to resume.
        session: SessionId,
    },
    /// `pandra logs ID --follow`.
    Logs {
        /// The session whose log is followed.
        session: SessionId,
    },
    /// `pandra config edit`.
    Edit,
}

impl HandoffCommand {
    /// The command's arguments after `pandra` and its global options.
    pub fn args(&self) -> Vec<String> {
        let (command, subject, mode) = match self {
            Self::Run { reference } => ("run", reference.clone(), "--tui"),
            Self::DryRun { reference } => ("run", reference.clone(), "--dry-run"),
            Self::Resume { session } => ("resume", session.to_string(), "--tui"),
            Self::Logs { session } => ("logs", session.to_string(), "--follow"),
            Self::Edit => return vec!["config".to_owned(), "edit".to_owned()],
        };
        vec![command.to_owned(), subject, mode.to_owned()]
    }
}

/// Draws the console on the terminal of standard input and standard output until the user
/// closes it, running its operations in `cx` and handing the terminal to commands through
/// `handoff`.
///
/// # Errors
///
/// When the terminal cannot be put in the console's mode, read, or written.
pub fn serve(cx: Context, handoff: &dyn Handoff, options: ConsoleOptions) -> io::Result<()> {
    let coloring = if options.color {
        Coloring::On
    } else {
        Coloring::Off
    };
    let (sink, events) = jobs::events();
    let (prompter, prompts) = ConsolePrompter::new();
    let cx = cx.with_events(sink);
    let mouse = mouse_setting(&cx);
    let jobs = Jobs::new(cx, prompter, CancelToken::new());
    let panels = Section::ALL.map(Section::panel).into();
    let mut app = App::new(jobs, events, prompts, coloring, panels);
    app.set_words(handoff.words_for(&[]));
    app.set_mouse(mouse);
    restore_on_panic();
    let mut guard = TerminalGuard::enter()?;
    guard.set_mouse(mouse)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let served = run(&mut terminal, &mut app, &mut guard, handoff);
    // Closing cancels what still runs and says so while it waits.
    app.stopping();
    if app.busy() {
        let _ = terminal.draw(|frame| app.draw(frame));
    }
    app.close(CLOSE_WAIT);
    drop(guard);
    served
}

/// Draws the console and takes its keys until the user closes it.
fn run(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    guard: &mut TerminalGuard,
    handoff: &dyn Handoff,
) -> io::Result<()> {
    let mut reloaded = Instant::now();
    // Drawn only when something changed.
    let mut changed = true;
    loop {
        if changed {
            // A resize is an event, so the columns follow the terminal's new size.
            app.fit(terminal.size()?.into());
            terminal.draw(|frame| app.draw(frame))?;
            // An OSC 52 sequence of `y`, which the terminal takes beside the frame.
            if let Some(output) = app.take_terminal_output() {
                use std::io::Write as _;
                let backend = terminal.backend_mut();
                backend.write_all(output.as_bytes())?;
                backend.flush()?;
            }
            changed = false;
        }
        // Every event that waits is taken before the next frame, so a held key moves as far as
        // it was held, as gocui's main loop drains its events before it draws.
        if event::poll(POLL)? {
            loop {
                // An event can change the arrangement, such as `_`, so the next one acts on the
                // panels' columns and filters as the next frame would draw them.
                app.fit(terminal.size()?.into());
                match take_event(event::read()?, app, terminal, guard, handoff)? {
                    Taken::Changed => changed = true,
                    Taken::Unchanged => {}
                    Taken::HandedBack => {
                        reloaded = Instant::now();
                        changed = true;
                        break;
                    }
                    Taken::Closed => return Ok(()),
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
        while app.receive(Duration::ZERO) {
            changed = true;
        }
        // A check that found nothing in the way hands the terminal to its run.
        if let Some(command) = app.take_handoff() {
            if hand(terminal, app, guard, handoff, &command)? == Returned::Close {
                return Ok(());
            }
            reloaded = Instant::now();
            changed = true;
        }
        if reloaded.elapsed() >= RELOAD {
            app.tick();
            reloaded = Instant::now();
        }
    }
}

/// What taking one event did.
enum Taken {
    /// It may have changed what is shown.
    Changed,
    /// It changed nothing, as a mouse move.
    Unchanged,
    /// A command had the terminal and gave it back, which ends the events taken before a frame.
    HandedBack,
    /// The console closes.
    Closed,
}

/// Gives `event` to `app`, and hands the terminal to the command it asks for.
fn take_event(
    event: Event,
    app: &mut App,
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    guard: &mut TerminalGuard,
    handoff: &dyn Handoff,
) -> io::Result<Taken> {
    let outcome = match event {
        // A key's release, which some terminals report, is not a key typed.
        Event::Key(key) if key.kind != KeyEventKind::Release => app.key(key),
        Event::Paste(text) => {
            app.paste(&text);
            Outcome::Continue
        }
        // A move or a drag changes nothing, and draws no frame; a press on a selected row is the
        // Enter it stands for.
        Event::Mouse(mouse) => match app.mouse(mouse) {
            Some(outcome) => outcome,
            None => return Ok(Taken::Unchanged),
        },
        _ => Outcome::Continue,
    };
    Ok(match outcome {
        Outcome::Continue => Taken::Changed,
        Outcome::Quit => Taken::Closed,
        Outcome::Handoff(command) => match hand(terminal, app, guard, handoff, &command)? {
            Returned::Close => Taken::Closed,
            Returned::Back => Taken::HandedBack,
        },
    })
}

/// Hands the terminal to `command` and takes it back, telling the screens unless the user closed
/// the console at the return line.
fn hand(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    guard: &mut TerminalGuard,
    handoff: &dyn Handoff,
    command: &HandoffCommand,
) -> io::Result<Returned> {
    let returned = handoff::hand_over(guard, handoff, command)?;
    // The command may have changed the setting, such as an editor's.
    let mouse = mouse_setting(app.context());
    guard.set_mouse(mouse)?;
    app.set_mouse(mouse);
    // The alternate screen comes back empty, so every cell is drawn again on a terminal that
    // knows no earlier frame, without the cursor query of `Terminal::clear`; what the command
    // changed is read again.
    *terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    if returned == Returned::Back {
        app.handed_back();
    }
    Ok(returned)
}

/// Whether the console reads the mouse, as the configuration sets `console.mouse`.
fn mouse_setting(cx: &Context) -> Mouse {
    if pandra_ops::console_mouse(cx) {
        Mouse::On
    } else {
        Mouse::Off
    }
}

/// Has a panic of the console's own thread restore the terminal before the panic's message is
/// printed, so the message shows on the main screen and the shell gets a cooked terminal back. A
/// panic of a job's thread is that job's result, and the console goes on.
fn restore_on_panic() {
    let console = std::thread::current().id();
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == console {
            restore_terminal();
        }
        hook(info);
    }));
}
