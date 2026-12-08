//! The text of a log's entries, as `pandra logs` prints them.

use std::fmt::Write as _;
use std::io;

use pandra_package::LogText;
use pandra_protocol::{
    ActivityKind, LogActivity, LogEvent, LogRun, Outcome, PlanStatus, ToolStatus,
};

/// The indent of a message's later lines, and of the label of an entry's block.
const LINES: &str = "    ";
/// The indent of the lines of a failed call's output and of an entry's block.
const BLOCK: &str = "      ";

/// The lines that show `event` to people, as `pandra logs` prints them: a run's header, or an
/// entry with its number; nothing for a warning.
#[must_use]
pub fn log_text(event: &LogEvent) -> String {
    match event {
        LogEvent::Run(run) => header(run),
        LogEvent::Activity(activity) => entry(activity),
        _ => String::new(),
    }
}

/// A run's summary fields: `run`, the first 8 digits of its ID, when it started, its mode, its
/// outcome or `running`, and its cost when known, separated by two spaces.
#[must_use]
pub fn log_run_summary(run: &LogRun) -> String {
    let id = run.run_id.to_string();
    let mut line = format!(
        "run {}  {}  {}  {}",
        id.get(..8).unwrap_or(&id),
        run.started_at,
        run.mode.as_str(),
        run.outcome.map_or("running", Outcome::as_str),
    );
    if let Some(cost) = run.usage.cost_usd {
        let _ = write!(line, "  ${cost:.4}");
    }
    line
}

/// The single-character status mark of a tool call entry.
#[must_use]
pub fn tool_status_mark(status: Option<ToolStatus>) -> char {
    match status {
        Some(ToolStatus::Completed) => '✓',
        Some(ToolStatus::Failed) => '✗',
        _ => '…',
    }
}

/// A plan's summary line: how many entries are done, and the entry in progress formatted by
/// `format_now`.
#[must_use]
pub fn log_plan_line(
    entries: &[pandra_protocol::PlanEntry],
    format_now: impl FnOnce(&str) -> String,
) -> String {
    let done = entries
        .iter()
        .filter(|entry| entry.status == PlanStatus::Completed)
        .count();
    let mut line = format!("Plan: {done} of {} done", entries.len());
    if let Some(now) = entries
        .iter()
        .find(|entry| entry.status == PlanStatus::InProgress)
    {
        let _ = write!(line, "; now: {}", format_now(&now.content));
    }
    line
}

/// A run's header line: `── run`, the first 8 digits of its ID, when it started, its mode, its
/// outcome or `running`, and its cost when known.
fn header(run: &LogRun) -> String {
    format!("── {}\n", log_run_summary(run))
}

/// An entry's lines: its number, what it is, and, for a failed call or an entry in full, more
/// lines indented under it.
fn entry(activity: &LogActivity) -> String {
    let event = &activity.activity;
    let text = |text: &Option<String>| continued(text.as_deref().unwrap_or_default(), LINES);
    let what = match event.update {
        ActivityKind::UserMessage => format!("> {}", text(&event.text)),
        // A log has no quest command's line, which only a quest's stream carries.
        ActivityKind::AgentMessage | ActivityKind::Output => text(&event.text),
        ActivityKind::ToolCall | ActivityKind::ToolCallUpdate => {
            format!("{} {}", tool_status_mark(event.status), text(&event.title))
        }
        ActivityKind::Plan => log_plan_line(event.entries.as_deref().unwrap_or_default(), |now| {
            continued(now, LINES)
        }),
    };
    let mut lines = format!("{:>3} {what}\n", format!("#{}", activity.seq));
    // A failed call in full shows its whole output instead of its last lines.
    if activity.output.is_none()
        && let Some(error) = &activity.error
    {
        let _ = writeln!(lines, "{BLOCK}{}", continued(error, BLOCK));
    }
    let input = activity.input.as_ref().map(indented);
    for (label, block) in [
        ("thinking", activity.thought.as_deref()),
        ("input", input.as_deref()),
        ("output", activity.output.as_deref()),
    ] {
        if let Some(block) = block {
            let _ = writeln!(lines, "{LINES}{label}:\n{BLOCK}{}", continued(block, BLOCK));
        }
    }
    lines
}

/// The most bytes of a tool call's indented input that human output shows: indenting a deeply
/// nested input makes it many times longer than the record's line.
const INPUT_SHOWN: usize = 1 << 20;

/// `input` as indented JSON, cut at [`INPUT_SHOWN`] bytes with a line that says so.
fn indented(input: &serde_json::Value) -> String {
    /// Bytes that stop growing at [`INPUT_SHOWN`], as a full sink does.
    struct Capped(Vec<u8>);
    impl io::Write for Capped {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let taken = bytes.len().min(INPUT_SHOWN - self.0.len());
            self.0.extend_from_slice(&bytes[..taken]);
            Ok(taken)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut shown = Capped(Vec::new());
    // Writing a JSON value fails only when the cap is reached.
    let cut = serde_json::to_writer_pretty(&mut shown, input).is_err();
    let mut bytes = shown.0;
    // The cut can fall inside a character: keep the whole characters before it.
    if let Err(error) = std::str::from_utf8(&bytes) {
        bytes.truncate(error.valid_up_to());
    }
    let mut text = String::from_utf8(bytes).expect("whole characters of JSON text");
    if cut {
        text.push_str("\n… input cut at 1 MiB; --json shows it whole");
    }
    text
}

/// `text` from the record, escaped as [`LogText`] escapes it, without its last newlines, and with
/// each later line that is not empty after `indent`.
fn continued(text: &str, indent: &str) -> String {
    let escaped = LogText(text).to_string();
    let mut lines = escaped.trim_end_matches('\n').split('\n');
    let mut shown = lines.next().unwrap_or_default().to_owned();
    for line in lines {
        shown.push('\n');
        if !line.is_empty() {
            shown.push_str(indent);
        }
        shown.push_str(line);
    }
    shown
}

#[cfg(test)]
mod tests;
