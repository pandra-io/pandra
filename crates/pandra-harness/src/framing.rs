//! Splitting bytes into lines with a bound on each line: a harness's standard output, which
//! refuses a longer line, and a record read for a session's log, which skips it.

/// A line of harness output longer than the limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the harness wrote a line longer than {max_line} bytes")]
pub struct LineTooLong {
    /// The most bytes a line may have.
    pub max_line: usize,
}

/// Turns the bytes a harness writes, in whatever pieces they arrive, into lines.
///
/// A line is the bytes before a `\n`; one `\r` before the `\n` is removed. A line may have at most
/// `max_line` bytes before its `\n`, and a longer one is refused as soon as its bytes exceed the
/// limit, so the framer never holds more than `max_line` bytes of a line. Output is untrusted, so
/// nothing here panics on it.
#[derive(Debug, Clone)]
pub struct LineFramer {
    max_line: usize,
    partial: Vec<u8>,
}

impl LineFramer {
    /// Creates a framer whose lines have at most `max_line` bytes.
    pub fn new(max_line: usize) -> Self {
        Self {
            max_line,
            partial: Vec::new(),
        }
    }

    /// Adds `bytes` and returns the lines they complete, in order, without their line ends.
    ///
    /// # Errors
    ///
    /// Returns [`LineTooLong`] when a line exceeds the limit. The lines completed earlier in the
    /// same `bytes` are not returned, and the framer does not resynchronize: the caller stops
    /// reading, because the harness broke its protocol.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, LineTooLong> {
        let (ended, rest) = split_lines(bytes);
        let mut lines = Vec::new();
        for head in ended {
            self.check(head.len())?;
            lines.push(end_line(&mut self.partial, head));
        }
        self.check(rest.len())?;
        self.partial.extend_from_slice(rest);
        Ok(lines)
    }

    /// Returns the bytes after the last `\n`, which the harness left when its output ended, or
    /// `None` when there are none.
    pub fn finish(self) -> Option<Vec<u8>> {
        Some(self.partial).filter(|partial| !partial.is_empty())
    }

    /// Checks that `more` bytes added to the current line keep it within the limit.
    fn check(&self, more: usize) -> Result<(), LineTooLong> {
        if self.partial.len().saturating_add(more) > self.max_line {
            return Err(LineTooLong {
                max_line: self.max_line,
            });
        }
        Ok(())
    }
}

/// Turns bytes read in pieces into lines as [`LineFramer`] does, except that a line longer than
/// the limit is skipped and counted instead of refused.
///
/// The bytes of a skipped line are dropped as they arrive, up to its `\n`, so the framer never
/// holds more than `max_line` bytes of a line. The bytes after the last `\n` wait for the rest of
/// their line, and are neither returned nor counted until its `\n` arrives.
#[derive(Debug, Clone)]
pub struct SkippingFramer {
    max_line: usize,
    partial: Vec<u8>,
    /// Whether the current line is past the limit, so its bytes are dropped up to its `\n`.
    skipping: bool,
    skipped: u64,
}

impl SkippingFramer {
    /// Creates a framer that skips lines of more than `max_line` bytes.
    pub fn new(max_line: usize) -> Self {
        Self {
            max_line,
            partial: Vec::new(),
            skipping: false,
            skipped: 0,
        }
    }

    /// Adds `bytes` and returns the lines they complete that are within the limit, in order,
    /// without their line ends.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let (ended, rest) = split_lines(bytes);
        let mut lines = Vec::new();
        for head in ended {
            if self.skipping || !self.fits(head.len()) {
                self.skipped += 1;
                self.skipping = false;
                self.partial.clear();
            } else {
                lines.push(end_line(&mut self.partial, head));
            }
        }
        if !self.skipping && !self.fits(rest.len()) {
            self.skipping = true;
            self.partial = Vec::new();
        }
        if !self.skipping {
            self.partial.extend_from_slice(rest);
        }
        lines
    }

    /// How many lines past the limit were skipped.
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Reports whether `more` bytes added to the current line keep it within the limit.
    fn fits(&self, more: usize) -> bool {
        self.partial.len().saturating_add(more) <= self.max_line
    }
}

/// Splits `bytes` into the pieces that each `\n` ends and the bytes after the last `\n`.
fn split_lines(bytes: &[u8]) -> (impl Iterator<Item = &[u8]>, &[u8]) {
    let (ended, rest) = match bytes.iter().rposition(|&byte| byte == b'\n') {
        Some(end) => (Some(&bytes[..end]), &bytes[end + 1..]),
        None => (None, bytes),
    };
    let pieces = ended
        .into_iter()
        .flat_map(|ended| ended.split(|&byte| byte == b'\n'));
    (pieces, rest)
}

/// Ends the line whose start is `partial` with `head`, leaving `partial` empty, and removes one
/// `\r` from its end.
fn end_line(partial: &mut Vec<u8>, head: &[u8]) -> Vec<u8> {
    let mut line = std::mem::take(partial);
    line.extend_from_slice(head);
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    line
}

#[cfg(test)]
mod tests {
    use super::SkippingFramer;

    /// What the framer holds is its documented bound, which no returned line shows: a line past
    /// the limit, in any number of pieces, is dropped as it arrives.
    #[test]
    fn a_skipped_line_is_not_held() {
        let mut framer = SkippingFramer::new(8);
        for _ in 0..1024 {
            assert_eq!(framer.push(&[b'x'; 1024]), Vec::<Vec<u8>>::new());
            assert!(
                framer.partial.len() <= 8,
                "held {} bytes",
                framer.partial.len()
            );
        }
        assert_eq!(framer.push(b"\nafter\n"), [b"after"]);
        assert_eq!(framer.skipped(), 1);
    }
}
