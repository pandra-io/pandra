//! The lines of a quest's commands in the quest's lines file: each marked as a command's, and
//! the last of a running command check's kept as where they lie in the file, to be read back
//! under the check's verdict when it asks for changes.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::FileExt as _;
use std::sync::{Arc, Mutex, MutexGuard};

use pandra_ops::QuestLineMark;
use pandra_package::shell_command_escapes;

use crate::render::command_line;

/// How many of a failed command check's last lines that are not blank go under its verdict.
const TAIL_LINES: usize = 3;

/// The most bytes a byte read back takes once escaped: `\u{1b}` for one control byte, and less
/// for a longer character or an invalid byte, which becomes the 3-byte U+FFFD.
const MAX_ESCAPED_PER_BYTE: usize = 6;

/// Where the text of a line a command wrote lies in the lines file, as it was written there.
#[derive(Debug, Clone, Copy)]
struct Span {
    /// The offset of its first byte.
    start: u64,
    /// Its length in bytes.
    len: usize,
}

/// Writes each line of a quest's commands to the quest's lines file, marked as a command's, and
/// keeps where the last lines of each running command check lie, so that what it keeps does not
/// grow with what the scripts write.
#[derive(Debug)]
pub(super) struct CommandTails {
    /// The lines file, opened to append, shared with the quest's other lines.
    file: Arc<Mutex<File>>,
    /// The lines file opened to read, when it could be; without it, verdicts get no lines.
    reader: Option<File>,
    /// The last lines that are not blank of each running command check, by the check's name.
    checks: Mutex<HashMap<String, VecDeque<Span>>>,
}

impl CommandTails {
    /// Writes to `file` and reads the kept lines back through `reader`.
    pub(super) fn new(file: Arc<Mutex<File>>, reader: Option<File>) -> Self {
        Self {
            file,
            reader,
            checks: Mutex::new(HashMap::new()),
        }
    }

    /// Starts keeping the last lines of the command check `check`, forgetting those of its
    /// earlier turn.
    pub(super) fn start(&self, check: String) {
        self.checks()
            .insert(check, VecDeque::with_capacity(TAIL_LINES + 1));
    }

    /// Writes `text`, a line that the command of the step or check `step` wrote, under `label`
    /// and marked as a command's; keeps where it lies when `step` is a running command check
    /// and `text` is not blank.
    ///
    /// # Errors
    ///
    /// The error of the write.
    pub(super) fn output(&self, step: &str, label: &str, text: &str) -> io::Result<()> {
        let mark = QuestLineMark::CommandOutput.mark();
        let marked = format!("{mark}{}", command_line(Some(label), text));
        // The text starts after the mark and `[label] `, and ends before the newline.
        let prefix = mark.len_utf8() + label.len() + 3;
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let end = file.seek(SeekFrom::End(0))?;
        file.write_all(marked.as_bytes())?;
        drop(file);
        if text.trim().is_empty() {
            return Ok(());
        }
        if let Some(spans) = self.checks().get_mut(step) {
            spans.push_back(Span {
                start: end + u64::try_from(prefix).expect("a label's length fits in u64"),
                len: marked.len() - prefix - 1,
            });
            if spans.len() > TAIL_LINES {
                spans.pop_front();
            }
        }
        Ok(())
    }

    /// Forgets the last lines of the command check `check` and, given the text of its verdict
    /// in `verdict`, appends them to it, each read back from the lines file as it was written
    /// and escaped again, two spaces in and marked as a verdict's; a line that cannot be read is
    /// left out.
    ///
    /// The verdict's text takes the most the lines can add once, before the first is read, so it
    /// never moves while a line is held; what is held at once is the verdict's text and one
    /// line's bytes.
    pub(super) fn tail(&self, check: &str, verdict: Option<&mut String>) {
        let spans = self.checks().remove(check);
        let (Some(spans), Some(verdict), Some(reader)) = (spans, verdict, &self.reader) else {
            return;
        };
        let mark = QuestLineMark::VerdictTail.mark();
        let most: usize = spans
            .iter()
            .map(|span| mark.len_utf8() + "  ".len() + MAX_ESCAPED_PER_BYTE * span.len + 1)
            .sum();
        verdict.reserve_exact(most);
        let reserved = verdict.capacity();
        for span in spans {
            let mut bytes = vec![0; span.len];
            if reader.read_exact_at(&mut bytes, span.start).is_err() {
                continue;
            }
            // As `ShellCommand` shows the line decoded lossily, without a copy of it.
            verdict.push(mark);
            verdict.push_str("  ");
            for c in decoded(&bytes) {
                if shell_command_escapes(c) {
                    verdict.extend(c.escape_debug());
                } else {
                    verdict.push(c);
                }
            }
            verdict.push('\n');
        }
        debug_assert_eq!(
            verdict.capacity(),
            reserved,
            "the lines fit what was reserved"
        );
    }

    fn checks(&self) -> MutexGuard<'_, HashMap<String, VecDeque<Span>>> {
        self.checks
            .lock()
            .expect("nothing panics while it holds the checks")
    }
}

/// The characters of `bytes` as `String::from_utf8_lossy` decodes them, each invalid sequence as
/// U+FFFD.
fn decoded(bytes: &[u8]) -> impl Iterator<Item = char> + '_ {
    bytes.utf8_chunks().flat_map(|chunk| {
        let invalid = (!chunk.invalid().is_empty()).then_some(char::REPLACEMENT_CHARACTER);
        chunk.valid().chars().chain(invalid)
    })
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File, OpenOptions};
    use std::os::unix::fs::FileExt as _;

    use pandra_protocol::{ConversationUpdate, Event, QuestNotice, Verdict};
    use pandra_test_support::TempDir;

    use super::super::QuestHuman;
    use crate::context::WriteFailure;

    fn started(check: &str) -> Event {
        Event::Quest(QuestNotice::RunStarted {
            step: check.to_owned(),
            check_of: Some("implement".to_owned()),
            member: None,
            run: Some(format!("check-{check}")),
            turn: 1,
        })
    }

    fn output(check: &str, text: &str) -> Event {
        Event::Step {
            step: check.to_owned(),
            event: Box::new(Event::Activity(ConversationUpdate::Output {
                text: text.to_owned(),
            })),
        }
    }

    /// The verdict of the command check `check` of `implement`, which exited with `status`.
    fn verdict(check: &str, status: i32) -> Event {
        Event::Quest(QuestNotice::Verdict {
            step: "implement".to_owned(),
            check: check.to_owned(),
            verdict: Verdict {
                approved: status == 0,
                findings: Vec::new(),
            },
            exit_status: Some(status),
        })
    }

    /// A lines file in `temp`, opened to append as a quest's owner opens it.
    fn lines_file(temp: &TempDir) -> (std::path::PathBuf, File) {
        let path = temp.path().join("lines.log");
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("the lines file");
        (path, file)
    }

    fn emit_all(lines: &QuestHuman, events: Vec<Event>) {
        for event in events {
            lines.emit(event, &WriteFailure::default());
        }
    }

    #[test]
    fn each_failed_check_ends_with_its_own_last_lines() {
        let temp = TempDir::new();
        let (path, file) = lines_file(&temp);
        let reader = File::open(&path).expect("the lines file, to read");
        let lines = QuestHuman::plain(file, Some(reader));

        emit_all(
            &lines,
            vec![
                started("a"),
                started("b"),
                output("a", "a1"),
                output("a", ""),
                output("a", "a2"),
                output("a", "a3"),
                output("a", "   "),
                output("a", "a4\u{1b}"),
                output("a", "a5"),
                output("b", "b1"),
                output("b", "b2"),
                output("b", "b3"),
                verdict("a", 1),
                verdict("b", 0),
            ],
        );

        assert_eq!(
            fs::read_to_string(&path).expect("the lines"),
            "[implement / a] $ check-a\n\
             [implement / b] $ check-b\n\
             \u{1e}[implement / a] a1\n\
             \u{1e}[implement / a] \n\
             \u{1e}[implement / a] a2\n\
             \u{1e}[implement / a] a3\n\
             \u{1e}[implement / a]    \n\
             \u{1e}[implement / a] a4\\u{1b}\n\
             \u{1e}[implement / a] a5\n\
             \u{1e}[implement / b] b1\n\
             \u{1e}[implement / b] b2\n\
             \u{1e}[implement / b] b3\n\
             [implement / a] changes requested (exit status 1)\n\
             \u{1f}  a3\n\
             \u{1f}  a4\\u{1b}\n\
             \u{1f}  a5\n\
             [implement / b] approved\n"
        );
    }

    #[test]
    fn a_line_changed_in_the_file_is_escaped_again_under_the_verdict() {
        // An agent rewrites the line's text in place, with as many bytes as it had.
        let rows: [(&str, Vec<u8>, String); 2] = [
            (
                // 64 escapes take 6 bytes each, and so more than a verdict's spare capacity.
                "an escape, an invalid byte, a quote, then 64 escapes",
                [&b"\x1b[2J\xff\"!"[..], &[0x1b; 64]].concat(),
                format!("\u{1f}  \\u{{1b}}[2J\u{fffd}\"!{}", r"\u{1b}".repeat(64)),
            ),
            (
                // Each byte takes the most an escaped byte can, so the line takes all the
                // verdict reserved for it.
                "only escapes",
                vec![0x1b; 71],
                format!("\u{1f}  {}", r"\u{1b}".repeat(71)),
            ),
        ];
        for (name, rewrite, expected) in rows {
            let temp = TempDir::new();
            let (path, file) = lines_file(&temp);
            let reader = File::open(&path).expect("the lines file, to read");
            let lines = QuestHuman::plain(file, Some(reader));
            let text = format!("abcdefg{}", "h".repeat(64));
            emit_all(&lines, vec![started("a"), output("a", &text)]);
            let written = fs::read(&path).expect("the lines");
            let at = written.len() - text.len() - 1;
            let changed = OpenOptions::new()
                .write(true)
                .open(&path)
                .expect("the lines file, to change");
            changed
                .write_all_at(&rewrite, u64::try_from(at).expect("an offset"))
                .expect("change the line");

            emit_all(&lines, vec![verdict("a", 1)]);

            let text = fs::read(&path).expect("the lines");
            let last = text
                .split(|byte| *byte == b'\n')
                .rev()
                .nth(1)
                .expect("a line under the verdict");
            assert_eq!(String::from_utf8_lossy(last), expected, "{name}");
        }
    }

    #[test]
    fn without_a_reader_the_lines_are_marked_and_verdicts_have_none_under_them() {
        let temp = TempDir::new();
        let (path, file) = lines_file(&temp);
        let lines = QuestHuman::plain(file, None);

        emit_all(
            &lines,
            vec![started("a"), output("a", "a1"), verdict("a", 1)],
        );

        assert_eq!(
            fs::read_to_string(&path).expect("the lines"),
            "[implement / a] $ check-a\n\
             \u{1e}[implement / a] a1\n\
             [implement / a] changes requested (exit status 1)\n"
        );
    }
}
