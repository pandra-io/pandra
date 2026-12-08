//! All terminal output of the binary, so no other module prints.

use std::io::{self, ErrorKind, IsTerminal, Write};
use std::sync::Mutex;

use pandra_protocol::json_line;

/// What a standard stream is connected to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stream {
    /// A terminal.
    Terminal,
    /// A file, a pipe, or nothing.
    Redirected,
}

impl Stream {
    /// What `stream` is connected to.
    pub(crate) fn of(stream: &impl IsTerminal) -> Self {
        if stream.is_terminal() {
            Self::Terminal
        } else {
            Self::Redirected
        }
    }
}

/// Writes `bytes` to `sink` and flushes it.
///
/// A closed pipe (`BrokenPipe`) is the reader's choice, as with `head`, so it is not a failure
/// of the command; every other write error means the output was not delivered.
fn deliver(sink: impl Write, bytes: &[u8]) -> io::Result<()> {
    match write_all(sink, bytes) {
        Err(err) if err.kind() == ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

fn write_all(mut sink: impl Write, bytes: &[u8]) -> io::Result<()> {
    sink.write_all(bytes).and_then(|()| sink.flush())
}

/// Writes `text` to standard output.
pub(crate) fn stdout_text(text: &str) -> io::Result<()> {
    deliver(io::stdout().lock(), text.as_bytes())
}

/// Writes `bytes` to standard output as they are.
pub(crate) fn stdout_bytes(bytes: &[u8]) -> io::Result<()> {
    deliver(io::stdout().lock(), bytes)
}

/// Writes `text` to standard output, reporting a closed pipe as the error it is, for output that
/// stops once its reader is gone.
pub(crate) fn stdout_stream(text: &str) -> io::Result<()> {
    write_all(io::stdout().lock(), text.as_bytes())
}

/// Writes `text` to standard error.
pub(crate) fn stderr_text(text: &str) -> io::Result<()> {
    stderr_bytes(text.as_bytes())
}

/// Writes `text` to standard error and returns the lock on it, which keeps every other thread from
/// writing there while the caller holds it, as a process that is about to exit needs.
pub(crate) fn stderr_last(text: &str) -> io::StderrLock<'static> {
    let mut stderr = io::stderr().lock();
    note_stderr(text.as_bytes());
    // Best effort: the caller exits next either way.
    let _ = write_all(&mut stderr, text.as_bytes());
    stderr
}

/// Writes `bytes` to standard error as they are.
pub(crate) fn stderr_bytes(bytes: &[u8]) -> io::Result<()> {
    let mut stderr = io::stderr().lock();
    note_stderr(bytes);
    deliver(&mut stderr, bytes)
}

/// Standard error as a [`Write`], for a writer that takes one, such as the progress renderer, so
/// that what it writes counts in [`STDERR_TAIL`] too.
pub(crate) struct StderrWriter;

impl Write for StderrWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        stderr_bytes(buf).map(|()| buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// What the last line the command ended on standard error was, which tells whether the next
/// block of lines needs a blank line before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Above {
    /// No line was ended yet.
    Nothing,
    /// A line with text.
    Line,
    /// A blank line.
    Blank,
}

/// Where standard error stands: the last line ended, and what the line being written holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tail {
    above: Above,
    /// Whether the line being written has text yet.
    text: bool,
    /// How far into an escape sequence the last byte was.
    escape: Escape,
}

/// Where a byte stands in an escape sequence, which writes no text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Escape {
    None,
    /// After `ESC`.
    Started,
    /// Inside a control sequence (`ESC [`), until its final byte.
    Control,
}

impl Tail {
    const START: Self = Self {
        above: Above::Nothing,
        text: false,
        escape: Escape::None,
    };

    /// Where standard error stands after `bytes`. Erasing the line (`ESC [ ... K`) leaves it
    /// without text, as it shows.
    fn after(mut self, bytes: &[u8]) -> Self {
        for &byte in bytes {
            match (self.escape, byte) {
                (Escape::None, 0x1b) => self.escape = Escape::Started,
                (Escape::Started, b'[') => self.escape = Escape::Control,
                (Escape::Control, b'K') => {
                    self.escape = Escape::None;
                    self.text = false;
                }
                (Escape::Started, _) | (Escape::Control, 0x40..=0x7e) => {
                    self.escape = Escape::None;
                }
                (Escape::Control, _) => {}
                (Escape::None, b'\n') => {
                    self.above = if self.text { Above::Line } else { Above::Blank };
                    self.text = false;
                }
                (Escape::None, byte) if byte.is_ascii_control() => {}
                (Escape::None, _) => self.text = true,
            }
        }
        self
    }
}

/// Where a stream stands as the writes it got leave it: one small state per stream, updated in
/// one pass over each write.
#[derive(Debug)]
pub(crate) struct StreamTail(Mutex<Tail>);

impl StreamTail {
    /// A stream nothing was written to.
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(Tail::START))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Tail> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Notes `bytes`, written to the stream.
    pub(crate) fn note(&self, bytes: &[u8]) {
        let mut tail = self.lock();
        *tail = tail.after(bytes);
    }

    /// What the last line ended on the stream was.
    pub(crate) fn above(&self) -> Above {
        self.lock().above
    }

    /// Sets what the last line ended was, after lines were erased: the terminal shows again what
    /// was above them.
    pub(crate) fn set_above(&self, above: Above) {
        let mut tail = self.lock();
        tail.above = above;
        tail.text = false;
    }
}

/// Where standard error stands, as every write through this module leaves it.
pub(crate) static STDERR_TAIL: StreamTail = StreamTail::new();

fn note_stderr(bytes: &[u8]) {
    STDERR_TAIL.note(bytes);
}

/// Writes one JSON document followed by a newline to standard output.
pub(crate) fn stdout_json<T: serde::Serialize>(document: &T) -> io::Result<()> {
    stdout_text(&json_line(document))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_last_line_ended_on_stderr_is_known() {
        use super::{Above, Tail};
        let rows: [(&str, &[&str], Above); 7] = [
            ("nothing", &[], Above::Nothing),
            ("a line", &["\u{2713} Built notes 0.1.0\n"], Above::Line),
            (
                "a blank line after a summary",
                &["Digest: x\n\n"],
                Above::Blank,
            ),
            ("raw mode's line ends", &["a\r\n", "\r\n"], Above::Blank),
            (
                "a spinner erased after a line",
                &["done\n", "\r\u{1b}[2K\u{280b} Running", "\r\u{1b}[2K"],
                Above::Line,
            ),
            (
                "an erased line ended",
                &["\r\u{1b}[2Kx\r\u{1b}[2K\n"],
                Above::Blank,
            ),
            (
                "a line in pieces",
                &["\u{1b}[32m", "\u{2713}\u{1b}[0m ok", "\n"],
                Above::Line,
            ),
        ];
        for (row, writes, expected) in rows {
            let tail = writes
                .iter()
                .fold(Tail::START, |tail, text| tail.after(text.as_bytes()));
            assert_eq!(tail.above, expected, "{row}");
        }
    }
}
