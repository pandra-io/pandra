//! The terminal prompter: every question in one form (cli.md, Questions on a terminal).
//!
//! What a question is about, the lines of its message before the last, is printed once for the
//! questions that share it; the question is its last line, after `? `. Once answered, the question
//! is replaced by one `✓` line. A message's lines are printed with what would act on the terminal
//! escaped; the operation that composed it has already escaped the package text in it, so quotes
//! and backslashes are left as they are.
//!
//! A list or a yes or no question puts the terminal on standard input in raw mode for as long as
//! it is shown, so that each key arrives at once and nothing echoes, discards what was typed
//! before it was shown, and draws itself on standard error. Standard input is read without a
//! buffer of Rust's own, so that nothing read ahead outlives a question. The key decoding, the
//! states of a list and of a yes or no question, and their drawing are pure, so that they can be
//! tested without a terminal.

use std::fmt::Write as _;
use std::io;
use std::os::fd::AsFd;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pandra_ops::{
    Answer, Choice, ConfirmDefault, Framing, PromptError, Prompter, Question, SecretAnswer,
    Selection,
};
use pandra_secrets::SecretValue;
use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::termios::{LocalModes, OptionalActions, QueueSelector, SpecialCodeIndex, Termios};

use crate::output::{self, StreamTail};
use crate::progress::{HIDE_CURSOR, HeldPause, Paused, Renderer, SHOW_CURSOR};
use crate::render::{Coloring, display_width, shell_lines};
use crate::signals::TERMINAL;
use zeroize::Zeroizing;

mod keys;
mod line;
mod list;
mod screen;

use keys::{Key, KeyDecoder, Mode};
use line::{Line, LineKind, LineState, shown_answer};
use list::{EscapeKey, HEADING_ROWS, Picker, PickerState, message_block, render, wrap_to_width};
use screen::{Escape, Screen, erase, summary};

/// The columns assumed when the terminal does not report its size.
const DEFAULT_COLUMNS: usize = 80;

/// The rows assumed when the terminal does not report its size.
const DEFAULT_ROWS: usize = 24;

/// How long a read waits for the byte after an `ESC` before the `ESC` counts as the Escape key,
/// in tenths of a second (the unit of `VTIME`): a terminal sends the bytes of an arrow key at
/// once, so a gap this long means a person pressed Escape.
const ESCAPE_FOLLOW_UP_TENTHS: u8 = 1;

/// After a one-key yes or no, keys are discarded until none has come for this long, so that the
/// rest of a typed `yes` and its Enter answer nothing.
const QUIET: Duration = Duration::from_millis(200);

/// The longest the discarding after a one-key yes or no lasts, from the answer.
const QUIET_AT_MOST: Duration = Duration::from_secs(1);

/// Carriage return and line feed, which a raw terminal needs in full to start the next line at
/// its left edge.
const CRLF: &str = "\r\n";

/// Asks on the terminal: every question in the same form, a sequence's questions with Escape
/// going back.
#[derive(Debug)]
pub(crate) struct TerminalPrompter {
    /// The progress drawn on the terminal, paused while a question is on it.
    renderer: Option<Arc<Renderer>>,
    /// Whether standard error is colored, for the `✓` of an answer.
    coloring: Coloring,
    /// What the questions left on the terminal.
    screen: Mutex<Screen>,
    /// The pause of the progress that a sequence holds across its questions.
    held: Mutex<Option<HeldPause>>,
    /// Where standard error stands, which decides the blank line before a context.
    tail: &'static StreamTail,
}

impl TerminalPrompter {
    /// A prompter that pauses `renderer` while it asks, marking answers as `coloring` says.
    pub(crate) fn new(renderer: Option<Arc<Renderer>>, coloring: Coloring) -> Self {
        Self {
            renderer,
            coloring,
            screen: Mutex::default(),
            held: Mutex::default(),
            tail: &output::STDERR_TAIL,
        }
    }

    /// The pause of one question: none inside a sequence, whose pause holds the progress until
    /// it ends.
    fn question_pause(&self) -> Option<Paused<'_>> {
        if self.held.lock().expect("the held pause").is_some() {
            return None;
        }
        self.renderer.as_deref().map(Renderer::pause)
    }

    fn screen(&self) -> MutexGuard<'_, Screen> {
        self.screen.lock().expect("the screen")
    }

    /// Asks `question`, a list, as [`Question::Select`]'s fields say.
    fn select(
        &self,
        question: &Question,
        message: &str,
        choices: &[Choice],
        selection: Selection,
        checked: &[usize],
        kept: usize,
    ) -> Result<Answer, PromptError> {
        let (columns, rows) = terminal_size();
        let mut lines = shell_lines(message);
        let question_line = lines.pop().unwrap_or_default();
        let mut raw = RawMode::enter()?;
        let _hidden = HiddenCursor::hide()?;
        let mut screen = self.screen();
        let escape = if screen.goes_back() {
            EscapeKey::GoesBack
        } else {
            EscapeKey::Cancels
        };
        let lead = lead_in(self.tail, &mut screen, &lines, columns);
        let message_rows = message_block(&question_line, selection, escape, columns).len();
        let query_rows = usize::from(selection == Selection::Narrowed);
        let visible = rows.saturating_sub(message_rows + query_rows + HEADING_ROWS);
        let mut picker = Picker::asking(choices, selection, checked, kept, visible);
        let mut decoder = if selection == Selection::Narrowed {
            KeyDecoder::new(Mode::Narrowed)
        } else {
            KeyDecoder::new(Mode::Keys)
        };
        let mut bytes = [0_u8; 64];

        let mut frame = render(question, &picker, escape, columns);
        output::stderr_text(&format!("{lead}{}", frame.join(CRLF)))?;
        loop {
            for key in read_keys(&mut raw, &mut decoder, &mut bytes)? {
                let answer = match picker.press(key) {
                    PickerState::Open => continue,
                    PickerState::Done(chosen) => {
                        let shown = chosen_text(choices, selection, &chosen);
                        let line = summary(&question_line, &shown, self.coloring);
                        let text =
                            format!("{}{}", erase(frame.len()), screen.answered(&line, columns));
                        output::stderr_text(&text)?;
                        return Ok(Answer::Selected(chosen));
                    }
                    PickerState::Cancelled => Answer::Cancelled,
                    PickerState::Escape => match screen.escape(rows, frame.len()) {
                        Escape::Back(text) => {
                            went_back(self.tail, &screen, &text)?;
                            return Ok(Answer::Back);
                        }
                        Escape::Cancel => Answer::Cancelled,
                    },
                };
                output::stderr_text(&erase(frame.len()))?;
                return Ok(answer);
            }
            let mut redraw = erase(frame.len());
            frame = render(question, &picker, escape, terminal_size().0);
            redraw.push_str(&frame.join(CRLF));
            output::stderr_text(&redraw)?;
        }
    }

    /// Asks a yes or no question, which `y` or `n` answers at once and Enter alone answers with
    /// `default`.
    fn confirm(&self, message: &str, default: ConfirmDefault) -> Result<Answer, PromptError> {
        let (columns, rows) = terminal_size();
        let mut lines = shell_lines(message);
        let question_line = lines.pop().unwrap_or_default();
        let hint = match default {
            ConfirmDefault::No => "[y/N]",
            ConfirmDefault::Yes => "[Y/n]",
        };
        let mut raw = RawMode::enter()?;
        let mut screen = self.screen();
        let lead = lead_in(self.tail, &mut screen, &lines, columns);
        let frame = wrap_to_width(&format!("? {question_line} {hint}"), columns);
        output::stderr_text(&format!("{lead}{} ", frame.join(CRLF)))?;
        let mut state = YesNo::new(default);
        let mut decoder = KeyDecoder::new(Mode::Narrowed);
        let mut bytes = [0_u8; 64];
        while state.is_open() {
            let keys = read_keys(&mut raw, &mut decoder, &mut bytes)?;
            state.read(&keys);
        }
        if matches!(state, YesNo::Settling(_)) {
            let answered = Instant::now();
            while let Some(wait) = QUIET_AT_MOST
                .checked_sub(answered.elapsed())
                .filter(|left| !left.is_zero())
            {
                if !readable(wait.min(QUIET))? {
                    break;
                }
                let read = read_stdin(&mut bytes)?;
                if read == 0 {
                    break;
                }
                state.read(&decoder.push(&bytes[..read]));
                if state == YesNo::Cancelled {
                    break;
                }
            }
        }
        let answer = match state {
            YesNo::Settling(answer) | YesNo::Answered(answer) => {
                let shown = if answer == Answer::Yes { "Yes" } else { "No" };
                let line = summary(&question_line, shown, self.coloring);
                let text = format!("{}{}", erase(frame.len()), screen.answered(&line, columns));
                output::stderr_text(&text)?;
                return Ok(answer);
            }
            YesNo::Escape => match screen.escape(rows, frame.len()) {
                Escape::Back(text) => {
                    went_back(self.tail, &screen, &text)?;
                    return Ok(Answer::Back);
                }
                Escape::Cancel => Answer::Cancelled,
            },
            YesNo::Open { .. } | YesNo::Cancelled => Answer::Cancelled,
        };
        output::stderr_text(&erase(frame.len()))?;
        Ok(answer)
    }
}

impl TerminalPrompter {
    /// Asks for a line, typed as `kind` says and starting with `initial`, with echo off: the
    /// prompter draws what is typed, or nothing of a hidden value, and `refused` under it until the
    /// next Enter.
    fn typed(
        &self,
        message: &str,
        kind: LineKind<'_>,
        initial: &str,
        refused: Option<&str>,
    ) -> Result<Typed, PromptError> {
        let (columns, rows) = terminal_size();
        let mut lines = shell_lines(message);
        let question_line = lines.pop().unwrap_or_default();
        let mut raw = RawMode::enter()?;
        let mut screen = self.screen();
        let lead = lead_in(self.tail, &mut screen, &lines, columns);
        let mut line = Line::new(initial).refused(refused);
        let mut decoder = KeyDecoder::new(match kind {
            LineKind::Text { .. } => Mode::Line,
            LineKind::Hidden => Mode::Hidden,
        });
        let mut bytes = Zeroizing::new([0_u8; 64]);
        let (mut frame, mut frame_rows) = line_frame(&question_line, &line, &kind, (columns, rows));
        output::stderr_text(&format!("{lead}{frame}"))?;
        loop {
            let read = read_bytes(&mut raw, &decoder, &mut *bytes)?;
            let mut state = LineState::Open;
            if read == 0 && decoder.holds_escape() {
                for key in decoder.timeout() {
                    state = line.press(key, &kind);
                }
            } else if read == 0 {
                state = LineState::Cancelled;
            }
            for &byte in &bytes[..read] {
                if let Some(key) = decoder.push_byte(byte) {
                    state = line.press(key, &kind);
                    if state != LineState::Open {
                        break;
                    }
                }
            }
            let typed = match state {
                LineState::Open => {
                    let mut redraw = erase(frame_rows);
                    (frame, frame_rows) = line_frame(&question_line, &line, &kind, terminal_size());
                    redraw.push_str(&frame);
                    output::stderr_text(&redraw)?;
                    continue;
                }
                LineState::Done => {
                    let shown = shown_answer(&kind, line.text());
                    let answered = summary(&format!("{question_line}:"), shown, self.coloring);
                    let out = format!(
                        "{}{}",
                        erase(frame_rows),
                        screen.answered(&answered, columns)
                    );
                    // The text leaves the wiped buffer only once nothing can fail before the
                    // caller holds it.
                    output::stderr_text(&out)?;
                    return Ok(Typed::Text(line.take()));
                }
                LineState::Escape => match screen.escape(rows, frame_rows) {
                    Escape::Back(out) => {
                        went_back(self.tail, &screen, &out)?;
                        return Ok(Typed::Back);
                    }
                    Escape::Cancel => Typed::Cancelled,
                },
                LineState::Cancelled => Typed::Cancelled,
                LineState::Invalid => {
                    output::stderr_text(&erase(frame_rows))?;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "the text typed is not UTF-8",
                    )
                    .into());
                }
            };
            output::stderr_text(&erase(frame_rows))?;
            return Ok(typed);
        }
    }
}

/// What a typed question gave.
enum Typed {
    Text(String),
    Back,
    Cancelled,
}

/// The text that draws a typed question, the cursor left after what is typed, and the rows from
/// the frame's top to the cursor.
fn line_frame(
    question: &str,
    line: &Line,
    kind: &LineKind<'_>,
    size: (usize, usize),
) -> (String, usize) {
    let line::Drawn { rows, input } = line::render(question, line, kind, size);
    let mut frame = rows.join(CRLF);
    let below = rows.len() - input;
    if below > 0 {
        let column = display_width(&rows[input - 1]);
        let _ = write!(frame, "\u{1b}[{below}A\r");
        if column > 0 {
            let _ = write!(frame, "\u{1b}[{column}C");
        }
    }
    (frame, input)
}

impl TerminalPrompter {
    /// Asks `question`, a line with `refused` under it as the reason an earlier answer was refused.
    fn ask_refused(
        &self,
        question: &Question,
        refused: Option<&str>,
    ) -> Result<Answer, PromptError> {
        let _paused = self.question_pause();
        match question {
            Question::Confirm { message, default } => self.confirm(message, *default),
            Question::Text {
                message,
                default,
                initial,
                check,
            } => {
                let kind = LineKind::Text {
                    default: default.as_deref(),
                    check,
                };
                Ok(match self.typed(message, kind, initial, refused)? {
                    Typed::Text(text) => Answer::Text(text),
                    Typed::Back => Answer::Back,
                    Typed::Cancelled => Answer::Cancelled,
                })
            }
            Question::Select {
                message,
                choices,
                selection,
                checked,
                kept,
                ..
            } => self.select(question, message, choices, *selection, checked, *kept),
        }
    }
}

impl Prompter for TerminalPrompter {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        self.ask_refused(question, None)
    }

    fn ask_framed(&self, question: &Question, framing: &Framing) -> Result<Answer, PromptError> {
        self.ask_refused(question, framing.refused.as_deref())
    }

    fn ask_secret(&self, message: &str) -> Result<SecretAnswer, PromptError> {
        let _paused = self.question_pause();
        Ok(match self.typed(message, LineKind::Hidden, "", None)? {
            Typed::Text(value) => SecretAnswer::Value(SecretValue::new(value)),
            Typed::Back => SecretAnswer::Back,
            Typed::Cancelled => SecretAnswer::Cancelled,
        })
    }

    fn begin_sequence(&self) {
        self.screen().begin();
        *self.held.lock().expect("the held pause") = self.renderer.as_ref().map(Renderer::hold);
    }

    fn end_sequence(&self) {
        self.screen().end();
        *self.held.lock().expect("the held pause") = None;
    }

    fn take_back(&self) {
        let mut screen = self.screen();
        let out = screen.take_back(terminal_size().1);
        // Best effort: a terminal that cannot be written fails the next question too.
        let _ = went_back(self.tail, &screen, &out);
    }
}

/// What a list's answer shows: the chosen row's cells, or the first cell of each row chosen of
/// several, or `none`.
fn chosen_text(choices: &[Choice], selection: Selection, chosen: &[usize]) -> String {
    let cells = |row: usize| choices.get(row).map_or(&[][..], |choice| &choice.cells[..]);
    match selection {
        Selection::One | Selection::Narrowed => {
            chosen.first().map_or_default(|&row| cells(row).join("  "))
        }
        Selection::Many if chosen.is_empty() => "none".to_owned(),
        Selection::Many => chosen
            .iter()
            .filter_map(|&row| cells(row).first().cloned())
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// Where a yes or no question stands as its keys arrive.
#[derive(Debug, Clone, PartialEq, Eq)]
enum YesNo {
    /// Not answered yet; Enter alone gives `default`.
    Open { default: Answer },
    /// `y` or `n` answered it: the keys that follow are discarded for a moment, and a Ctrl-C or
    /// Ctrl-D among them cancels instead.
    Settling(Answer),
    /// Enter alone answered it.
    Answered(Answer),
    /// Escape was pressed.
    Escape,
    /// Cancelled.
    Cancelled,
}

impl YesNo {
    fn new(default: ConfirmDefault) -> Self {
        Self::Open {
            default: match default {
                ConfirmDefault::Yes => Answer::Yes,
                ConfirmDefault::No => Answer::No,
            },
        }
    }

    fn is_open(&self) -> bool {
        matches!(self, Self::Open { .. })
    }

    /// Takes the keys of one read: those after the key that answers are dropped, unless the
    /// question settles, where a Ctrl-C or Ctrl-D still cancels.
    fn read(&mut self, keys: &[Key]) {
        for &key in keys {
            match self {
                Self::Open { default } => {
                    *self = match key {
                        Key::Char('y' | 'Y') => Self::Settling(Answer::Yes),
                        Key::Char('n' | 'N') => Self::Settling(Answer::No),
                        Key::Enter => Self::Answered(default.clone()),
                        Key::Escape => Self::Escape,
                        Key::Cancel => Self::Cancelled,
                        _ => continue,
                    };
                }
                Self::Settling(_) if key == Key::Cancel => *self = Self::Cancelled,
                Self::Settling(_) => {}
                Self::Answered(_) | Self::Escape | Self::Cancelled => return,
            }
        }
    }
}

/// What a question writes before its frame for `context`, as [`Screen::lead_in`] says, after
/// whatever the command left on standard error: a blank line follows a line with text, and none
/// follows a blank line.
fn lead_in(tail: &StreamTail, screen: &mut Screen, context: &[String], width: usize) -> String {
    screen.set_above(tail.above());
    screen.lead_in(context, width)
}

/// Writes `text`, which erased a question and the earlier one's lines, and notes what the terminal
/// shows above the cursor again.
fn went_back(tail: &StreamTail, screen: &Screen, text: &str) -> Result<(), PromptError> {
    output::stderr_text(text)?;
    tail.set_above(screen.above());
    Ok(())
}

/// Reads the next keys from standard input in raw mode; the end of input is a cancel.
fn read_keys(
    raw: &mut RawMode,
    decoder: &mut KeyDecoder,
    bytes: &mut [u8],
) -> Result<Vec<Key>, PromptError> {
    let read = read_bytes(raw, decoder, bytes)?;
    Ok(if read == 0 && decoder.holds_escape() {
        decoder.timeout()
    } else if read == 0 {
        // The end of input: there is no one to answer.
        vec![Key::Cancel]
    } else {
        decoder.push(&bytes[..read])
    })
}

/// Reads the next bytes from standard input in raw mode, waiting only a moment after a lone `ESC`
/// to tell the Escape key from the start of a sequence: 0 is then the moment passing, and
/// otherwise the end of input.
fn read_bytes(raw: &mut RawMode, decoder: &KeyDecoder, bytes: &mut [u8]) -> io::Result<usize> {
    if !decoder.holds_escape() {
        return read_stdin(bytes);
    }
    raw.wait_for_escape_follow_up()?;
    let read = read_stdin(bytes);
    raw.wait_for_keys()?;
    read
}

/// Reads what standard input holds into `bytes`, without a buffer of its own, again when a signal
/// interrupts the read.
pub(crate) fn read_stdin(bytes: &mut [u8]) -> io::Result<usize> {
    loop {
        match rustix::io::read(io::stdin(), &mut *bytes) {
            Err(rustix::io::Errno::INTR) => {}
            read => return Ok(read?),
        }
    }
}

/// Whether standard input has something to read, data or its end, within `wait`.
pub(crate) fn readable(wait: Duration) -> io::Result<bool> {
    let stdin = io::stdin();
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: i64::from(wait.subsec_nanos()),
    };
    loop {
        let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
        match rustix::event::poll(&mut fds, Some(&timeout)) {
            Err(rustix::io::Errno::INTR) => {}
            ready => return Ok(ready? > 0),
        }
    }
}

/// Discards what was typed on standard input and not read yet.
fn discard_typed() -> io::Result<()> {
    rustix::termios::tcflush(io::stdin(), QueueSelector::IFlush)?;
    Ok(())
}

/// The terminal's cursor, hidden while a list is shown: the list marks its row with `>`, and the
/// cursor would sit at the end of the last row. Dropping it shows the cursor again, and a signal
/// that ends the process meanwhile shows it as it ends.
struct HiddenCursor;

impl HiddenCursor {
    fn hide() -> io::Result<Self> {
        output::stderr_text(HIDE_CURSOR)?;
        Ok(Self)
    }
}

impl Drop for HiddenCursor {
    fn drop(&mut self) {
        // Best effort: a terminal that cannot be written cannot be told so.
        let _ = output::stderr_text(SHOW_CURSOR);
    }
}

/// The columns and rows of the terminal on standard error, or the defaults when it reports none.
fn terminal_size() -> (usize, usize) {
    let rows = rustix::termios::tcgetwinsize(io::stderr())
        .ok()
        .and_then(|size| reported(size.ws_row));
    (
        terminal_columns(io::stderr()).unwrap_or(DEFAULT_COLUMNS),
        rows.unwrap_or(DEFAULT_ROWS),
    )
}

/// The width in columns of the terminal `fd` is, when it is one and reports a width.
pub(crate) fn terminal_columns(fd: impl AsFd) -> Option<usize> {
    let size = rustix::termios::tcgetwinsize(fd).ok()?;
    reported(size.ws_col)
}

/// A dimension a terminal reported, unless it is zero: some pseudo-terminals report an unknown
/// size as zero.
fn reported(dimension: u16) -> Option<usize> {
    (dimension > 0).then(|| usize::from(dimension))
}

/// The terminal on standard input in raw mode: no line editing, no echo, and no signals from
/// keys, so that Ctrl-C arrives as a byte. The attributes it replaced are in the signal watcher's
/// slot while it lives, so that a signal from elsewhere restores them before the process exits,
/// and it restores them itself when it is dropped.
#[derive(Debug)]
struct RawMode {
    raw: Termios,
}

impl RawMode {
    /// Puts the terminal in raw mode, waiting for one key at a time, and discards what was typed
    /// before.
    fn enter() -> io::Result<Self> {
        let stdin = io::stdin();
        let saved = rustix::termios::tcgetattr(&stdin)?;
        let mut raw = saved.clone();
        raw.local_modes
            .remove(LocalModes::ICANON | LocalModes::ECHO | LocalModes::ISIG);
        // Held before the terminal changes, so that a signal in between restores the attributes
        // that are still in effect, which is harmless.
        TERMINAL.hold(saved);
        let mut mode = Self { raw };
        // On failure, dropping `mode` puts the saved attributes back.
        mode.wait_for_keys()?;
        discard_typed()?;
        Ok(mode)
    }

    /// Makes the next read return after 100 ms when no byte follows a held `ESC`.
    fn wait_for_escape_follow_up(&mut self) -> io::Result<()> {
        self.set_read(0, ESCAPE_FOLLOW_UP_TENTHS)
    }

    /// Makes reads wait for a key again.
    fn wait_for_keys(&mut self) -> io::Result<()> {
        self.set_read(1, 0)
    }

    /// Sets when a read returns: after `min` bytes, or `time` tenths of a second.
    fn set_read(&mut self, min: u8, time: u8) -> io::Result<()> {
        self.raw.special_codes[SpecialCodeIndex::VMIN] = min;
        self.raw.special_codes[SpecialCodeIndex::VTIME] = time;
        rustix::termios::tcsetattr(io::stdin(), OptionalActions::Now, &self.raw)?;
        Ok(())
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        TERMINAL.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_yes_or_no_takes_one_key() {
        use ConfirmDefault::{No, Yes};
        use Key::{Cancel, Char, Enter, Other};
        let yes = || YesNo::Settling(Answer::Yes);
        let rows: [(&str, &[&[Key]], ConfirmDefault, YesNo); 12] = [
            ("y", &[&[Char('y')]], No, yes()),
            ("N", &[&[Char('N')]], Yes, YesNo::Settling(Answer::No)),
            ("Enter, yes", &[&[Enter]], Yes, YesNo::Answered(Answer::Yes)),
            ("Enter, no", &[&[Enter]], No, YesNo::Answered(Answer::No)),
            ("x then y", &[&[Char('x')], &[Char('y')]], No, yes()),
            (
                "q then n",
                &[&[Char('q'), Other], &[Char('n')]],
                Yes,
                YesNo::Settling(Answer::No),
            ),
            ("Ctrl-C", &[&[Cancel]], Yes, YesNo::Cancelled),
            ("Escape", &[&[Key::Escape]], Yes, YesNo::Escape),
            (
                "y, Enter, e in one read",
                &[&[Char('y'), Enter, Char('e')]],
                No,
                yes(),
            ),
            (
                "y, Ctrl-C in one read",
                &[&[Char('y'), Cancel]],
                No,
                YesNo::Cancelled,
            ),
            (
                "y, Ctrl-C in a later read",
                &[&[Char('y')], &[Char('e')], &[Cancel]],
                No,
                YesNo::Cancelled,
            ),
            (
                "Enter, then Ctrl-C",
                &[&[Enter, Cancel]],
                No,
                YesNo::Answered(Answer::No),
            ),
        ];
        // A Ctrl-C after an Escape byte in the answering read still cancels.
        let mut decoder = KeyDecoder::new(Mode::Narrowed);
        let mut state = YesNo::new(No);
        state.read(&decoder.push(b"y\x1b\x03"));
        assert_eq!(state, YesNo::Cancelled, "y, Escape, Ctrl-C");
        for (row, reads, default, expected) in rows {
            let mut state = YesNo::new(default);
            for keys in reads {
                state.read(keys);
            }
            assert_eq!(state, expected, "{row}");
        }
    }

    #[test]
    fn summaries_name_the_answer() {
        let choices: Vec<Choice> = [["abc", "first"], ["def", "\u{1b}[2J"]]
            .iter()
            .map(|cells| Choice {
                cells: cells.iter().map(|&cell| cell.to_owned()).collect(),
            })
            .collect();
        let rows = [
            ("one", Selection::One, vec![0], "abc  first"),
            ("escaped", Selection::Narrowed, vec![1], "def  \\u{1b}[2J"),
            ("several", Selection::Many, vec![0, 1], "abc, def"),
            ("none", Selection::Many, vec![], "none"),
        ];
        for (row, selection, chosen, shown) in rows {
            assert_eq!(
                summary(
                    "Pick?",
                    &chosen_text(&choices, selection, &chosen),
                    Coloring::Off
                ),
                format!("✓ Pick? {shown}"),
                "{row}"
            );
        }
        assert_eq!(
            summary("Allow it?", "Yes", Coloring::On),
            "\u{1b}[32m✓\u{1b}[0m Allow it? Yes"
        );
    }

    /// The bytes a renderer writes, shared with the test.
    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<u8>>>);

    impl Written {
        fn take(&self) -> Vec<u8> {
            std::mem::take(&mut *self.0.lock().expect("written"))
        }
    }

    impl io::Write for Written {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("written").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A clock that never moves.
    #[derive(Debug)]
    struct Epoch;

    impl pandra_fs::Clock for Epoch {
        fn now(&self) -> std::time::SystemTime {
            std::time::SystemTime::UNIX_EPOCH
        }
    }

    #[test]
    fn a_sequence_keeps_progress_paused_across_its_questions() {
        let written = Written::default();
        let renderer = Arc::new(Renderer::new(
            Box::new(written.clone()),
            crate::progress::Style::Animated {
                color: Coloring::Off,
            },
            || None,
            Arc::new(Epoch),
        ));
        let phase = |subject: &str| pandra_protocol::Event::Progress {
            phase: pandra_protocol::Phase::Running,
            subject: Some(subject.to_owned()),
        };
        renderer.event(&phase("a"));
        let prompter = TerminalPrompter::new(Some(Arc::clone(&renderer)), Coloring::Off);

        prompter.begin_sequence();
        // A question asked in the sequence, and one after it: the progress stays paused.
        for _ in 0..2 {
            let paused = prompter.question_pause();
            assert!(paused.is_none());
            drop(paused);
        }
        written.take();
        renderer.tick();
        assert_eq!(written.take(), b"");

        prompter.end_sequence();
        written.take();
        renderer.tick();
        assert_ne!(written.take(), b"");
    }

    /// A stream that only notes where it stands, in its tail.
    struct Noting(&'static StreamTail);

    impl io::Write for Noting {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.note(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_context_comes_after_one_blank_line_whatever_wrote_the_line_above() {
        static TAIL: StreamTail = StreamTail::new();
        let renderer = Arc::new(Renderer::new(
            Box::new(Noting(&TAIL)),
            crate::progress::Style::Animated {
                color: Coloring::Off,
            },
            || None,
            Arc::new(Epoch),
        ));
        let prompter = TerminalPrompter {
            tail: &TAIL,
            ..TerminalPrompter::new(Some(Arc::clone(&renderer)), Coloring::Off)
        };
        let context = ["MCP server \"a\"".to_owned()];
        let phase = |subject: &str| pandra_protocol::Event::Progress {
            phase: pandra_protocol::Phase::Building,
            subject: Some(subject.to_owned()),
        };
        let lead_in = || lead_in(prompter.tail, &mut Screen::default(), &context, 80);

        // A running phase leaves no line: the context starts at once.
        renderer.event(&phase("a"));
        assert_eq!(lead_in(), "MCP server \"a\"\r\n");
        // A settled phase stays above: one blank line first.
        renderer.event(&phase("b"));
        assert_eq!(lead_in(), "\r\nMCP server \"a\"\r\n");
        // A summary that ended with its own blank line: none more.
        TAIL.note(b"  Digest:  sha256:1\n\n");
        assert_eq!(lead_in(), "MCP server \"a\"\r\n");
    }
}
