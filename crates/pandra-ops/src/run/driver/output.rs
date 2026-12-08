//! Reading the harness's output: its standard output a line at a time, and a bounded tail of its
//! standard error.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use pandra_harness::{LineFramer, LineTooLong};
use pandra_protocol::Event;
use tokio::io::AsyncReadExt;
use tokio::process::{ChildStderr, ChildStdout};
use tokio::sync::mpsc;

use super::READ_CHUNK;
use crate::events::EventSink;

/// Reads the harness's output into lines of at most `max_line` bytes and passes them on, until
/// the output ends, a line is too long, or nobody takes the lines any more.
pub(crate) async fn read_lines(
    mut stdout: ChildStdout,
    max_line: usize,
    lines: mpsc::Sender<Result<Vec<u8>, LineTooLong>>,
) {
    let mut framer = LineFramer::new(max_line);
    let mut chunk = vec![0; READ_CHUNK];
    loop {
        // A pipe that cannot be read is as good as closed.
        let read = match stdout.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        let complete = match framer.push(&chunk[..read]) {
            Ok(complete) => complete,
            Err(too_long) => {
                let _ = lines.send(Err(too_long)).await;
                return;
            }
        };
        for line in complete {
            if lines.send(Ok(line)).await.is_err() {
                return;
            }
        }
    }
    // A last line without its line end is still a line.
    if let Some(rest) = framer.finish() {
        let _ = lines.send(Ok(rest)).await;
    }
}

/// Keeps the last bytes of the harness's error output in `tail`, and with `echo` passes them on
/// as events, until the output ends.
pub(crate) async fn read_tail(
    mut stderr: ChildStderr,
    tail: Arc<Mutex<Tail>>,
    echo: Option<Arc<dyn EventSink>>,
) {
    let mut chunk = vec![0; READ_CHUNK];
    loop {
        let read = match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        let bytes = &chunk[..read];
        lock(&tail).push(bytes);
        if let Some(echo) = &echo {
            echo.emit(Event::HarnessStderr(bytes.to_vec()));
        }
    }
}

/// The last bytes of a stream, at most a fixed number.
#[derive(Debug)]
pub(crate) struct Tail {
    bytes: VecDeque<u8>,
    limit: usize,
}

impl Tail {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            limit,
        }
    }

    /// Adds `chunk`, dropping the oldest bytes beyond the limit.
    fn push(&mut self, chunk: &[u8]) {
        let kept = &chunk[chunk.len().saturating_sub(self.limit)..];
        let excess = (self.bytes.len() + kept.len()).saturating_sub(self.limit);
        self.bytes.drain(..excess);
        self.bytes.extend(kept);
    }

    /// The bytes as text, with invalid UTF-8 replaced.
    pub(crate) fn lossy_text(&mut self) -> String {
        String::from_utf8_lossy(self.bytes.make_contiguous()).into_owned()
    }
}

/// Locks the tail; pushing to it cannot panic, so no holder ever poisons the lock.
pub(crate) fn lock(tail: &Mutex<Tail>) -> MutexGuard<'_, Tail> {
    tail.lock().expect("the tail's lock is never poisoned")
}
