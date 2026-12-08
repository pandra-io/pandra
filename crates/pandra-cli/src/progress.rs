//! Progress on a terminal, drawn as the AI harnesses draw theirs: one animated line for the
//! current phase with a spinner and the elapsed time, which settles into a completed line with a
//! check mark when the phase ends. While an agent runs, the line also names the agent's latest
//! action, which the next one replaces and which the settled line leaves out.

use std::fmt;
use std::io::{self, Write};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use pandra_fs::Clock;
use pandra_package::{ShellCommand, Untrusted};
use pandra_protocol::{ConversationUpdate, Event, Phase};

use crate::output::Stream;
use crate::render::{
    self, Coloring, command_line, display_width, labeled, notice, truncate_to_width,
};
use crate::run::FieldPlacement;

/// The frames of the spinner, drawn one after another.
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// How long each frame of the spinner stays on the screen.
const FRAME_INTERVAL: Duration = Duration::from_millis(80);

/// The mark of a phase that ended well.
pub(crate) const DONE_MARK: &str = "✓";

/// The mark of the phase an operation failed in.
const FAILED_MARK: &str = "✗";

/// Returns to the start of the line and erases it, so that each line replaces the one before.
const CLEAR_LINE: &str = "\r\u{1b}[2K";

/// Hides the cursor, which would otherwise sit at the end of the animated line.
pub(crate) const HIDE_CURSOR: &str = "\u{1b}[?25l";

/// Shows the cursor again.
pub(crate) const SHOW_CURSOR: &str = "\u{1b}[?25h";

/// What the running line of an agent says before the agent's first action.
const STOP_HINT: &str = "ctrl-c to stop";

/// What separates the elapsed time from the agent's latest action.
const ACTION_SEPARATOR: &str = " · ";

/// How many columns the agent's latest action may take when the terminal's width is unknown, so
/// that a long tool title cannot wrap the line.
const ACTION_COLUMNS: usize = 60;

/// The color of the spinner.
const CYAN: &str = "\u{1b}[36m";

/// The color of the check mark.
pub(crate) const GREEN: &str = "\u{1b}[32m";

/// The color of the cross.
const RED: &str = "\u{1b}[31m";

/// The faint style of the elapsed time.
const DIM: &str = "\u{1b}[2m";

/// Below this many seconds, the elapsed time shows tenths of a second.
const TENTHS_BELOW_SECS: u64 = 10;

/// Milliseconds in a tenth of a second.
const MILLIS_PER_TENTH: u32 = 100;

/// Seconds in a minute.
const SECS_PER_MINUTE: u64 = 60;

/// Seconds in an hour.
const SECS_PER_HOUR: u64 = 3600;

/// How progress is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Style {
    /// One animated line that is redrawn in place, colored or not.
    Animated {
        /// Whether the line is colored.
        color: Coloring,
    },
    /// A plain line when a phase starts and another when it ends, for terminals that cannot move
    /// the cursor (`TERM=dumb`).
    Plain,
}

/// How an operation ended, which decides how its last phase settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// It succeeded.
    Done,
    /// It succeeded, and the result that follows names what its last phase did, as `pandra
    /// build`'s `Built reviewer 1.2.0` does, so that phase's line is erased rather than completed.
    Erased,
    /// It failed; the error follows.
    Failed,
}

/// Draws the events of an operation on a terminal. Its state sits behind one lock, which the
/// thread that animates it shares.
pub(crate) struct Renderer {
    style: Style,
    clock: Arc<dyn Clock>,
    state: Mutex<State>,
}

/// What a renderer has drawn, and where it draws.
struct State {
    out: Box<dyn Write + Send>,
    /// The terminal's width in columns, when it is known.
    width: Box<dyn Fn() -> Option<usize> + Send>,
    live: Option<Live>,
    cursor: Cursor,
    /// Whether a question is on the terminal, which nothing may draw over.
    paused: bool,
    /// Whether a TUI's harness has the terminal, after which no phase is drawn again.
    handed_over: bool,
    /// The `[label] ` of the run whose phase line is the last line printed for good, above the
    /// animated one, under which that run's fields go; `None` when the last line is not a phase's.
    last_phase: Option<String>,
}

/// Whether the renderer has hidden the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cursor {
    Shown,
    Hidden,
}

/// The phase that is running.
struct Live {
    /// `[label] ` before the line, so the lines of runs that share the terminal can be told
    /// apart; empty without a label.
    label: String,
    /// The text while it runs, such as `Building reviewer 1.2.0`.
    running: String,
    /// The text once it is done, such as `Built reviewer 1.2.0`.
    done: String,
    started: SystemTime,
    /// The spinner frame on the screen, or `None` before the first one is drawn.
    frame: Option<usize>,
    /// What the agent is doing, while the phase is the agent running; `None` for other phases.
    action: Option<Action>,
}

/// What the running line says while the run waits for the agent's background work.
const BACKGROUND_WAIT: &str = "waiting for background work";

/// What the running line says the agent is doing.
enum Action {
    /// Nothing reported yet: the line says how to stop the run.
    Waiting,
    /// The first line of the agent's latest tool call, made inert.
    Latest(String),
    /// How much of a download has arrived, in the forms of [`transfer`], the longest first.
    Transfer(Vec<String>),
}

impl Action {
    /// The text that fits in `room` columns: a download's longest form that fits whole, or
    /// none, and any other action cut to fit.
    fn fit(&self, room: usize) -> &str {
        match self {
            Self::Waiting => truncate_to_width(STOP_HINT, room),
            Self::Latest(summary) => truncate_to_width(summary, room),
            Self::Transfer(forms) => forms
                .iter()
                .find(|form| display_width(form) <= room)
                .map_or("", String::as_str),
        }
    }
}

impl Renderer {
    /// A renderer that writes to `out` in `style`, reading the terminal's width in columns from
    /// `width` for each line and the time from `clock`.
    pub(crate) fn new(
        out: Box<dyn Write + Send>,
        style: Style,
        width: impl Fn() -> Option<usize> + Send + 'static,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            style,
            clock,
            state: Mutex::new(State {
                out,
                width: Box::new(width),
                live: None,
                cursor: Cursor::Shown,
                paused: false,
                handed_over: false,
                last_phase: None,
            }),
        }
    }

    /// Shows `event`: a phase settles the one before it and starts; a warning, a wait for a lock,
    /// and the harness's own error output are printed above the animated line; and the agent's
    /// latest tool call, or the wait for its background work, replaces the action the running
    /// line names.
    pub(crate) fn event(&self, event: &Event) {
        self.event_labeled(event, None);
    }

    /// Shows `event` as [`Self::event`] does, with `[label] ` before the phase's line and each
    /// line printed above it, so the lines of runs that share the terminal can be told apart.
    pub(crate) fn event_labeled(&self, event: &Event, label: Option<&str>) {
        let now = self.clock.now();
        let mut state = self.lock();
        let text = match event {
            Event::Progress { .. } if state.handed_over => return,
            Event::Progress { phase, subject } => {
                let mut text = state.settle(self.style, Outcome::Done, now);
                let mut live = Live::start(*phase, subject.as_deref(), now);
                live.label = prefix(label);
                if self.style == Style::Plain {
                    text.push_str(&live.label);
                    text.push_str(&live.running);
                    text.push_str("...\n");
                    state.last_phase = Some(live.label.clone());
                }
                state.live = Some(live);
                text
            }
            Event::PhaseEnded => {
                let mut text = state.settle(self.style, Outcome::Done, now);
                text.push_str(state.show_cursor());
                text
            }
            Event::Warning(issue) => {
                let color = match self.style {
                    Style::Animated { color } => color,
                    Style::Plain => Coloring::Off,
                };
                state.above(
                    self.style,
                    &labeled(label, &render::warning(issue, color)),
                    now,
                )
            }
            Event::LockWait { lock } => {
                state.above(self.style, &labeled(label, &render::lock_wait(*lock)), now)
            }
            Event::Notice(lines) => state.above(self.style, &labeled(label, &notice(lines)), now),
            Event::Activity(ConversationUpdate::Output { text }) => {
                state.above(self.style, &command_line(label, text), now)
            }
            Event::HarnessStderr(bytes) => {
                let mut text = String::from_utf8_lossy(bytes).into_owned();
                // The animated line is drawn again after it, so a last line without its newline
                // would be overwritten.
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                state.above(self.style, &labeled(label, &text), now)
            }
            Event::Transfer { received, total } => {
                let Style::Animated { .. } = self.style else {
                    return;
                };
                let Some(live) = state.live.as_mut() else {
                    return;
                };
                live.action = Some(Action::Transfer(transfer(
                    *received,
                    *total,
                    live.elapsed(now),
                )));
                // The ticker draws it; a body arrives in many more chunks than a terminal needs.
                String::new()
            }
            Event::Activity(ConversationUpdate::ToolCall { .. }) | Event::BackgroundWait => {
                let Style::Animated { color } = self.style else {
                    return;
                };
                let Some(action) = state.live.as_mut().and_then(|live| live.action.as_mut()) else {
                    return;
                };
                *action = Action::Latest(match event {
                    Event::Activity(ConversationUpdate::ToolCall { title, .. }) => summary(title),
                    _ => BACKGROUND_WAIT.to_owned(),
                });
                state.redraw(color, now)
            }
            _ => return,
        };
        state.write(&text);
    }

    /// Draws the next frame of the animated line while a phase runs.
    pub(crate) fn tick(&self) {
        let Style::Animated { color } = self.style else {
            return;
        };
        let now = self.clock.now();
        let mut state = self.lock();
        if state.paused {
            return;
        }
        let Some(live) = &mut state.live else {
            return;
        };
        live.frame = Some(live.frame.map_or(0, |frame| (frame + 1) % SPINNER.len()));
        let text = state.redraw(color, now);
        state.write(&text);
    }

    /// Prints `text`, whole lines that are not a phase's, such as a run's error, above the
    /// animated line.
    ///
    /// # Errors
    ///
    /// The error writing the text, other than a closed pipe.
    pub(crate) fn print(&self, text: &str) -> io::Result<()> {
        let now = self.clock.now();
        let mut state = self.lock();
        let text = state.put(self.style, text, now);
        state.write_checked(&text)
    }

    /// Prints the fields of the run labeled `label` that `render` gives for their placement,
    /// above the animated line: under the phase line before them when it is the last line printed,
    /// is that run's, and a TUI's harness has not taken the terminal, otherwise at the start of
    /// their lines.
    ///
    /// # Errors
    ///
    /// The error writing the fields, other than a closed pipe.
    pub(crate) fn fields(
        &self,
        label: Option<&str>,
        render: impl FnOnce(FieldPlacement) -> String,
    ) -> io::Result<()> {
        let now = self.clock.now();
        let mut state = self.lock();
        let own = prefix(label);
        let under = !state.handed_over && state.last_phase.as_ref() == Some(&own);
        let placement = if under {
            FieldPlacement::UnderProgress
        } else {
            FieldPlacement::Alone
        };
        let text = state.put(self.style, &render(placement), now);
        // Fields under a phase line keep the next fields of the run under it too.
        if under {
            state.last_phase = Some(own);
        }
        state.write_checked(&text)
    }

    /// Settles the running phase as `outcome` says and shows the cursor again.
    pub(crate) fn finish(&self, outcome: Outcome) {
        let now = self.clock.now();
        let mut state = self.lock();
        let mut text = state.settle(self.style, outcome, now);
        text.push_str(state.show_cursor());
        state.write(&text);
    }

    /// Settles the running phase as [`Self::finish`] does when it is the phase of the run labeled
    /// `label`, and leaves the phase of another run that shares the terminal running.
    pub(crate) fn finish_labeled(&self, outcome: Outcome, label: &str) {
        let now = self.clock.now();
        let mut state = self.lock();
        if state
            .live
            .as_ref()
            .is_none_or(|live| live.label != prefix(Some(label)))
        {
            return;
        }
        let mut text = state.settle(self.style, outcome, now);
        text.push_str(state.show_cursor());
        state.write(&text);
    }

    /// Settles the running phase and draws no phase again, so that nothing is drawn over the
    /// interface of a TUI's harness, which takes the terminal next; the lines printed above the
    /// animated one, such as warnings, are still printed.
    pub(crate) fn hand_over(&self) {
        let now = self.clock.now();
        let mut state = self.lock();
        let mut text = state.settle(self.style, Outcome::Done, now);
        text.push_str(state.show_cursor());
        state.handed_over = true;
        state.write(&text);
    }

    /// Erases the animated line and draws nothing more until the guard is dropped, so that a
    /// question asked on the terminal meanwhile is not drawn over; the time it waits is left out
    /// of the phase's elapsed time.
    pub(crate) fn pause(&self) -> Paused<'_> {
        Paused {
            renderer: self,
            since: self.stop_drawing(),
        }
    }

    /// Pauses as [`Self::pause`] does, until the guard, which holds the renderer, is dropped: for
    /// the questions of a sequence, between which nothing may draw.
    pub(crate) fn hold(self: &Arc<Self>) -> HeldPause {
        HeldPause {
            since: self.stop_drawing(),
            renderer: Arc::clone(self),
        }
    }

    /// Erases the animated line and stops drawing, giving the time it stopped.
    fn stop_drawing(&self) -> SystemTime {
        let mut state = self.lock();
        state.paused = true;
        let drawn = state.live.as_ref().is_some_and(|live| live.frame.is_some());
        let mut text = if drawn && self.style != Style::Plain {
            CLEAR_LINE.to_owned()
        } else {
            String::new()
        };
        text.push_str(state.show_cursor());
        state.write(&text);
        self.clock.now()
    }

    /// Draws again after a pause that started `since`, leaving the pause out of the phase's
    /// elapsed time.
    fn resume_drawing(&self, since: SystemTime) {
        let now = self.clock.now();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.paused = false;
        if let Some(live) = &mut state.live {
            live.started += now.duration_since(since).unwrap_or_default();
        }
        if let Style::Animated { color } = self.style {
            let text = state.redraw(color, now);
            state.write(&text);
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .expect("nothing panics while it draws progress")
    }
}

/// A renderer paused while a question is on the terminal; dropping it draws again.
pub(crate) struct Paused<'a> {
    renderer: &'a Renderer,
    since: SystemTime,
}

impl Drop for Paused<'_> {
    fn drop(&mut self) {
        self.renderer.resume_drawing(self.since);
    }
}

/// A renderer paused for the questions of a sequence; dropping it draws again.
#[derive(Debug)]
pub(crate) struct HeldPause {
    renderer: Arc<Renderer>,
    since: SystemTime,
}

impl Drop for HeldPause {
    fn drop(&mut self) {
        self.renderer.resume_drawing(self.since);
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // This also runs while a panic unwinds, perhaps one that poisoned the lock: the cursor
        // must come back all the same, and a second panic here would abort before it does.
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        let text = state.show_cursor();
        state.write(text);
    }
}

impl fmt::Debug for Renderer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Renderer")
            .field("style", &self.style)
            .finish_non_exhaustive()
    }
}

impl State {
    /// `text`, whole lines that are not a phase's, to print above the animated line, which is
    /// drawn again below it.
    fn above(&mut self, style: Style, text: &str, now: SystemTime) -> String {
        self.last_phase = None;
        if self.paused {
            return text.to_owned();
        }
        match style {
            Style::Animated { color } => format!("{CLEAR_LINE}{text}{}", self.redraw(color, now)),
            Style::Plain => text.to_owned(),
        }
    }

    /// `text` as [`Self::above`] gives it while a phase runs, and as it is otherwise, where no
    /// animated line needs clearing, as after a TUI's harness had the terminal.
    fn put(&mut self, style: Style, text: &str, now: SystemTime) -> String {
        if self.live.is_some() {
            self.above(style, text, now)
        } else {
            self.last_phase = None;
            text.to_owned()
        }
    }

    /// Ends the running phase as `outcome` says, returning the line that replaces the animated
    /// one or the plain line.
    fn settle(&mut self, style: Style, outcome: Outcome, now: SystemTime) -> String {
        let Some(current) = self.live.take() else {
            return String::new();
        };
        let elapsed = current.elapsed(now);
        if matches!(
            (style, outcome),
            (Style::Animated { .. }, Outcome::Done | Outcome::Failed)
                | (Style::Plain, Outcome::Done)
        ) {
            self.last_phase = Some(current.label.clone());
        }
        match (style, outcome) {
            (Style::Animated { color }, Outcome::Done | Outcome::Failed) => {
                let (mark, text) = if matches!(outcome, Outcome::Done) {
                    ((DONE_MARK, GREEN), &current.done)
                } else {
                    ((FAILED_MARK, RED), &current.running)
                };
                let line = self.line(&current, mark, text, elapsed, None, color);
                format!("{CLEAR_LINE}{line}\n")
            }
            (Style::Animated { .. }, Outcome::Erased) => CLEAR_LINE.to_owned(),
            (Style::Plain, Outcome::Done) => {
                format!("{}{} ({})\n", current.label, current.done, short(elapsed))
            }
            // The error that follows says what failed, and the result what was done.
            (Style::Plain, Outcome::Failed | Outcome::Erased) => String::new(),
        }
    }

    /// The running phase's line with its current frame, once a frame is on the screen, after
    /// hiding the cursor.
    fn redraw(&mut self, color: Coloring, now: SystemTime) -> String {
        if self.paused {
            return String::new();
        }
        let Some(current) = &self.live else {
            return String::new();
        };
        let Some(frame) = current.frame else {
            return String::new();
        };
        let line = self.line(
            current,
            (SPINNER[frame], CYAN),
            &current.running,
            current.elapsed(now),
            current.action.as_ref(),
            color,
        );
        let hide = self.hide_cursor();
        format!("{hide}{CLEAR_LINE}{line}")
    }

    /// `[label] mark text · elapsed` for the phase `live`, then ` · action` when an action is
    /// given, the mark painted in its color. When the terminal's width is known, the text is cut
    /// so that the line fits, and the action gets what room is left, as [`Action::fit`] fits it.
    fn line(
        &self,
        live: &Live,
        (mark, mark_color): (&str, &str),
        text: &str,
        elapsed: Duration,
        action: Option<&Action>,
        color: Coloring,
    ) -> String {
        let time = format!("· {}", short(elapsed));
        let (text, action_room) = match (self.width)() {
            // The mark, the time, and the two spaces between the parts stay whole; a terminal
            // narrower than them wraps the line.
            Some(columns) => {
                let fixed =
                    display_width(&live.label) + display_width(mark) + display_width(&time) + 2;
                let room = columns.saturating_sub(fixed);
                let text = truncate_to_width(text, room);
                let left = room - display_width(text);
                (text, left.saturating_sub(display_width(ACTION_SEPARATOR)))
            }
            None => (text, ACTION_COLUMNS),
        };
        let tail = match action.map(|action| action.fit(action_room)) {
            Some(action) if !action.is_empty() => format!("{time}{ACTION_SEPARATOR}{action}"),
            _ => time,
        };
        format!(
            "{}{} {text} {}",
            live.label,
            render::paint(mark, mark_color, color),
            render::paint(&tail, DIM, color)
        )
    }

    fn hide_cursor(&mut self) -> &'static str {
        match self.cursor {
            Cursor::Shown => {
                self.cursor = Cursor::Hidden;
                HIDE_CURSOR
            }
            Cursor::Hidden => "",
        }
    }

    fn show_cursor(&mut self) -> &'static str {
        match self.cursor {
            Cursor::Hidden => {
                self.cursor = Cursor::Shown;
                SHOW_CURSOR
            }
            Cursor::Shown => "",
        }
    }

    /// Writes `text` in one piece, so that a frame never shows half drawn.
    fn write(&mut self, text: &str) {
        // Progress is a side note: a line that cannot be written must not fail the operation,
        // and the result and any error are written later with their own checks.
        let _ = self.write_checked(text);
    }

    /// Writes `text` in one piece, giving the error.
    fn write_checked(&mut self, text: &str) -> io::Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.out
            .write_all(text.as_bytes())
            .and_then(|()| self.out.flush())
    }
}

impl Live {
    fn start(phase: Phase, subject: Option<&str>, now: SystemTime) -> Self {
        let (running, done) = verbs(phase);
        let text = |verb: &str| match subject {
            Some(subject) => format!("{verb} {}", Untrusted(subject)),
            None => verb.to_owned(),
        };
        Self {
            label: String::new(),
            running: text(running),
            done: text(done),
            started: now,
            frame: None,
            action: (phase == Phase::Running).then_some(Action::Waiting),
        }
    }

    fn elapsed(&self, now: SystemTime) -> Duration {
        // A clock set back while the phase runs shows no time rather than failing.
        now.duration_since(self.started).unwrap_or_default()
    }
}

/// What the lines of the run labeled `label` start with: `[label] `, or nothing without a label.
fn prefix(label: Option<&str>) -> String {
    label.map_or_else(String::new, |label| format!("[{label}] "))
}

/// The cells of the transfer bar.
const BAR_CELLS: u64 = 20;

/// The cells of the transfer bar on a line too narrow for [`BAR_CELLS`].
const SHORT_BAR_CELLS: u64 = 5;

/// A download's progress, in forms from the longest to the shortest, so that a narrow line keeps
/// a bar and the bytes received as long as it can: when the total is known, a bar of
/// [`BAR_CELLS`] cells with the percentage, the bytes received and the total, and the rate, then
/// without the rate, then without the total, then a bar of [`SHORT_BAR_CELLS`] cells with the
/// bytes received, then with the percentage, then the percentage alone; otherwise the bytes
/// received and the rate, then the bytes received alone.
fn transfer(received: u64, total: Option<u64>, elapsed: Duration) -> Vec<String> {
    let millis = u64::try_from(elapsed.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let rate = format!("{}/s", size(received.saturating_mul(1000) / millis));
    match total.filter(|total| *total > 0) {
        Some(total) => {
            let done = received.min(total);
            let bar = |cells: u64| {
                let filled = done * cells / total;
                format!(
                    "{}{}",
                    "\u{2588}".repeat(usize::try_from(filled).unwrap_or(0)),
                    "\u{2591}".repeat(usize::try_from(cells - filled).unwrap_or(0))
                )
            };
            let (long, short) = (bar(BAR_CELLS), bar(SHORT_BAR_CELLS));
            let percent = format!("{}%", done * 100 / total);
            let received = size(received);
            let sizes = format!("{percent} {received} / {}", size(total));
            vec![
                format!("{long} {sizes} {rate}"),
                format!("{long} {sizes}"),
                format!("{long} {percent} {received}"),
                format!("{short} {received}"),
                format!("{short} {percent}"),
                percent,
            ]
        }
        None => vec![format!("{} {rate}", size(received)), size(received)],
    }
}

/// A byte count in B, KiB, MiB, or GiB, with one decimal above bytes.
pub(crate) fn size(bytes: u64) -> String {
    const UNITS: [&str; 3] = ["KiB", "MiB", "GiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut unit = 0;
    let mut scaled = bytes;
    while scaled >= 1024 * 1024 && unit + 1 < UNITS.len() {
        scaled /= 1024;
        unit += 1;
    }
    format!(
        "{}.{} {}",
        scaled / 1024,
        scaled % 1024 * 10 / 1024,
        UNITS[unit]
    )
}

/// The thread that draws a renderer's next frame every [`FRAME_INTERVAL`]. Finishing or dropping
/// it stops and joins the thread, so that no frame follows the operation's result.
#[derive(Debug)]
pub(crate) struct Ticker {
    renderer: Arc<Renderer>,
    /// Dropping it wakes the thread and stops it; nothing is ever sent.
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Ticker {
    /// Starts animating `renderer`. A plain renderer has nothing to animate, so it gets no thread.
    pub(crate) fn start(renderer: Arc<Renderer>) -> Self {
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = matches!(renderer.style, Style::Animated { .. }).then(|| {
            let renderer = Arc::clone(&renderer);
            thread::spawn(move || {
                while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(FRAME_INTERVAL) {
                    renderer.tick();
                }
            })
        });
        Self {
            renderer,
            stop: Some(stop),
            thread,
        }
    }

    /// Stops the animation and settles the running phase as `outcome` says, before the
    /// operation's result or error is printed.
    pub(crate) fn finish(mut self, outcome: Outcome) {
        self.stop();
        self.renderer.finish(outcome);
    }

    fn stop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            // A tick that panicked has reported it already, and the renderer's drop shows the
            // cursor again.
            let _ = thread.join();
        }
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// What a process exiting on a signal writes to standard error when it is `stderr`, so that the
/// shell's prompt starts on a clean line with its cursor: on a terminal, the animated line is
/// erased and the cursor it hid is shown; elsewhere, nothing.
pub(crate) fn reset_on_exit(stderr: Stream) -> String {
    match stderr {
        Stream::Terminal => format!("{CLEAR_LINE}{SHOW_CURSOR}"),
        Stream::Redirected => String::new(),
    }
}

/// The action a tool call's `title` shows on the running line: its first line, made inert. The
/// title comes from the model, so it may span lines or hold control characters. Its backslashes
/// and quotes stay as they are, as the log and ACP clients show them: a title is often a command.
fn summary(title: &str) -> String {
    ShellCommand(title.lines().next().unwrap_or_default()).to_string()
}

/// The verbs that name `phase` while it runs and once it is done.
fn verbs(phase: Phase) -> (&'static str, &'static str) {
    match phase {
        Phase::Fetching => ("Fetching", "Fetched"),
        Phase::Building => ("Building", "Built"),
        Phase::Preparing => ("Preparing", "Prepared"),
        Phase::Starting => ("Starting", "Started"),
        Phase::Running => ("Running", "Ran"),
        // A phase the protocol gains before it has verbs here.
        _ => ("Working", "Worked"),
    }
}

/// The elapsed time as people read it at a glance: `0.4s`, `12s`, `1m 05s`, `1h 01m`.
fn short(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        // Tenths are cut rather than rounded, so that 9.99 seconds never shows as `10.0s`.
        0..TENTHS_BELOW_SECS => {
            format!("{secs}.{}s", elapsed.subsec_millis() / MILLIS_PER_TENTH)
        }
        TENTHS_BELOW_SECS..SECS_PER_MINUTE => format!("{secs}s"),
        SECS_PER_MINUTE..SECS_PER_HOUR => {
            format!("{}m {:02}s", secs / SECS_PER_MINUTE, secs % SECS_PER_MINUTE)
        }
        _ => format!(
            "{}h {:02}m",
            secs / SECS_PER_HOUR,
            secs % SECS_PER_HOUR / SECS_PER_MINUTE
        ),
    }
}

#[cfg(test)]
mod tests;
