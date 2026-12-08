//! The log's entries: their numbers, the run each belongs to, which ones the selection shows and
//! how much of each, and the hold window that keeps the entries after a tool call until it ends.

use std::collections::VecDeque;
use std::io;
use std::ops::ControlFlow;
use std::time::SystemTime;

use pandra_harness::{EntryBody, RecordEntry};
use pandra_protocol::{
    ActivityEvent, ActivityKind, ErrorCode, Issue, IssueCode, LogActivity, LogEvent, LogRun,
    SessionId, Timestamp, ToolStatus,
};
use serde_json::{Value, json};

use super::entry_runs::EntryRuns;
use super::{LogSelection, LogsRequest};
use crate::OpError;
use crate::limits::exact_size;

/// How many entries a tool call that has not ended holds back.
const WINDOW_ENTRIES: usize = 1_000;
/// How many calls shown as not ended are remembered, so that their end still reaches them; their
/// bytes are bounded as the window's are.
const LATE_CALLS: usize = 1_024;
/// How many lines of a tool's output `--full` shows.
const FULL_LINES: usize = 200;
/// How many lines of a failed call's output its `error` holds.
const ERROR_LINES: usize = 3;

/// A run of the session, and the time from which the entries belong to it.
pub(super) struct Run {
    pub(super) activated_at: Timestamp,
    pub(super) header: LogRun,
}

/// An entry the selection shows, or a tool call it shows if the call fails.
struct Held {
    run: Option<usize>,
    activity: LogActivity,
    /// The bytes it holds in the window.
    bytes: usize,
    /// A tool call whose result has not been read.
    open: bool,
    /// A call that `--failed` shows only once it fails.
    candidate: bool,
}

/// The entries `--tail N` keeps until they are shown: the last N, within the window's bytes but
/// always the newest.
struct Ring {
    held: VecDeque<Held>,
    tail: usize,
    bytes: usize,
    /// Whether it let an entry go for its bytes rather than its number.
    cut: bool,
}

/// The entries of a session's log, assembled line by line of the harness's record and shown
/// through `show` as soon as the entries before them are.
pub(super) struct Assembler<'a> {
    session: &'a SessionId,
    selection: &'a LogSelection,
    since: Option<SystemTime>,
    /// Whether only the runs with an entry shown get a header.
    filtered: bool,
    /// Whether `--tail` was given, after whose entries every later run gets its header.
    tailed: bool,
    runs: Vec<Run>,
    /// The next run whose header has not been shown, and the run of the last header shown.
    next_header: usize,
    header: Option<usize>,
    /// The last entry's number.
    last: u64,
    /// The run of each entry, and the last time recorded.
    places: EntryRuns,
    /// The thinking before the next entry, when entries are shown in full.
    thought: Option<String>,
    held: VecDeque<Held>,
    held_bytes: usize,
    /// The entries `--tail` keeps, when given, until they are shown.
    ring: Option<Ring>,
    /// Whether the log follows the record, so that the end of a call shown as not ended is shown.
    follow: bool,
    /// The calls shown, or kept in the ring, as not ended, without their input, and their bytes.
    late: VecDeque<LogActivity>,
    late_bytes: usize,
    /// Lines that were not entries the adapter reads.
    unreadable: u64,
    /// How many bytes of entries and thinking the window holds; the ring and the calls
    /// remembered as not ended are bounded by it too.
    window: usize,
}

impl<'a> Assembler<'a> {
    /// An assembler of the log `request` asks for, of the runs `runs` of `session`, showing the
    /// entries recorded at or after `since`.
    pub(super) fn new(
        session: &'a SessionId,
        request: &'a LogsRequest,
        since: Option<SystemTime>,
        runs: Vec<Run>,
        window: usize,
    ) -> Self {
        Self {
            session,
            selection: &request.selection,
            since,
            filtered: matches!(
                request.selection,
                LogSelection::Items(_) | LogSelection::Failed
            ) || request.tail.is_some()
                || request.since.is_some(),
            tailed: request.tail.is_some(),
            places: EntryRuns::new(runs.iter().map(|run| run.activated_at).collect()),
            runs,
            next_header: 0,
            header: None,
            last: 0,
            thought: None,
            held: VecDeque::new(),
            held_bytes: 0,
            ring: request.tail.map(|tail| Ring {
                held: VecDeque::new(),
                tail,
                bytes: 0,
                cut: false,
            }),
            follow: request.follow,
            late: VecDeque::new(),
            late_bytes: 0,
            unreadable: 0,
            window,
        }
    }

    /// Replaces the header of the run `header` names with it, so that a run followed to its end
    /// shows how it ended where its header has not been shown yet.
    pub(super) fn ended(&mut self, header: LogRun) {
        if let Some(run) = self
            .runs
            .iter_mut()
            .find(|run| run.header.run_id == header.run_id)
        {
            run.header = header;
        }
    }

    /// Counts a line that is not an entry the adapter reads.
    pub(super) fn unreadable(&mut self) {
        self.unreadable += 1;
    }

    /// Whether the selection shows entries in full.
    fn in_full(&self) -> bool {
        *self.selection != LogSelection::Default
    }

    /// Takes the next entry of the record.
    pub(super) fn entry(&mut self, entry: RecordEntry, show: &mut Show<'_>) -> ControlFlow<()> {
        self.places.observe(entry.recorded_at);
        let body = match entry.body {
            EntryBody::Thought { text } => {
                self.think(&text);
                return self.settle(show);
            }
            EntryBody::ToolResult { id, failed, output } => {
                let status = if failed {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Completed
                };
                return self.result(&id, status, &output, show);
            }
            body => body,
        };
        let (activity, call) = match body {
            EntryBody::UserMessage { text } => (text_event(ActivityKind::UserMessage, text), None),
            EntryBody::AgentMessage { text } => {
                (text_event(ActivityKind::AgentMessage, text), None)
            }
            EntryBody::ToolCall {
                id,
                title,
                kind,
                input,
                ..
            } => {
                let event = ActivityEvent {
                    tool_call_id: Some(id.clone()),
                    title: Some(title),
                    kind: Some(kind),
                    status: Some(ToolStatus::InProgress),
                    ..empty(ActivityKind::ToolCall)
                };
                (event, Some((id, input)))
            }
            EntryBody::Plan { entries } => (
                ActivityEvent {
                    entries: Some(entries),
                    ..empty(ActivityKind::Plan)
                },
                None,
            ),
            _ => return ControlFlow::Continue(()),
        };
        self.last += 1;
        let seq = self.last;
        let run = self.places.place();
        let thought = self.thought.take();
        let candidate = *self.selection == LogSelection::Failed;
        let selected = match self.selection {
            LogSelection::Items(ranges) => ranges.iter().any(|range| range.contains(&seq)),
            LogSelection::Failed => call.is_some(),
            LogSelection::Default | LogSelection::Full => true,
        };
        let recent = self
            .since
            .is_none_or(|since| self.places.time().is_some_and(|time| time >= since));
        if !(selected && recent) {
            return ControlFlow::Continue(());
        }
        let in_full = self.in_full();
        let (open, input) = match call {
            Some((_, input)) => (true, input.filter(|_| in_full)),
            None => (false, None),
        };
        let activity = LogActivity {
            activity,
            seq,
            recorded_at: entry.recorded_at.map(Timestamp::from_system_time),
            error: None,
            input,
            output: None,
            thought,
        };
        let bytes = size(&activity);
        self.held_bytes += bytes;
        self.held.push_back(Held {
            run,
            activity,
            bytes,
            open,
            candidate: candidate && open,
        });
        self.settle(show)
    }

    /// Holds `text` as thinking before the next entry, up to what the window has room for.
    fn think(&mut self, text: &str) {
        if !self.in_full() {
            return;
        }
        let thought = self.thought.get_or_insert_with(String::new);
        let room = self.window.saturating_sub(self.held_bytes + thought.len());
        let separator = if thought.is_empty() { "" } else { "\n" };
        let mut text = format!("{separator}{text}");
        text.truncate(text.floor_char_boundary(room));
        thought.push_str(&text);
    }

    /// Ends the call `id` with its result.
    fn result(
        &mut self,
        id: &str,
        status: ToolStatus,
        output: &str,
        show: &mut Show<'_>,
    ) -> ControlFlow<()> {
        let failed = status == ToolStatus::Failed;
        let error = failed
            .then(|| last_lines(output))
            .filter(|lines| !lines.is_empty());
        let output = self.in_full().then(|| self.shown_output(output));
        let open = self.held.iter().position(|held| {
            held.open && held.activity.activity.tool_call_id.as_deref() == Some(id)
        });
        if let Some(index) = open {
            if self.held[index].candidate && !failed {
                let held = self.held.remove(index).expect("an index of the window");
                self.held_bytes -= held.bytes;
            } else {
                let held = &mut self.held[index];
                held.open = false;
                end(&mut held.activity, status, error, output);
                let bytes = size(&held.activity);
                self.held_bytes = self.held_bytes - held.bytes + bytes;
                held.bytes = bytes;
            }
            return self.settle(show);
        }
        let Some(index) = self
            .late
            .iter()
            .position(|late| late.activity.tool_call_id.as_deref() == Some(id))
        else {
            return ControlFlow::Continue(());
        };
        let mut late = self.late.remove(index).expect("an index of the late calls");
        self.late_bytes -= json_size(&late);
        if let Some(ring) = &mut self.ring {
            if let Ok(index) = ring
                .held
                .binary_search_by_key(&late.seq, |held| held.activity.seq)
            {
                let held = &mut ring.held[index];
                end(&mut held.activity, status, error, output);
                let bytes = size(&held.activity);
                ring.bytes = ring.bytes - held.bytes + bytes;
                held.bytes = bytes;
                self.trim_ring();
            }
            return ControlFlow::Continue(());
        }
        late.activity.update = ActivityKind::ToolCallUpdate;
        end(&mut late, status, error, output);
        show(LogEvent::Activity(late))
    }

    /// The output of a call shown in full: with `--full`, its first lines.
    fn shown_output(&self, output: &str) -> String {
        if *self.selection != LogSelection::Full {
            return output.to_owned();
        }
        let Some((cut, _)) = output.match_indices('\n').nth(FULL_LINES - 1) else {
            return output.to_owned();
        };
        let more = output[cut + 1..].lines().count();
        if more == 0 {
            return output.to_owned();
        }
        format!("{}\n… {more} more lines", &output[..cut])
    }

    /// Shows the entries at the front of the window that no open call holds back, and lets an
    /// open call go as not ended while the window is past its bounds.
    fn settle(&mut self, show: &mut Show<'_>) -> ControlFlow<()> {
        loop {
            let thought = self.thought.as_ref().map_or(0, String::len);
            let over =
                self.held.len() > WINDOW_ENTRIES + 1 || self.held_bytes + thought > self.window;
            match self.held.front() {
                Some(front) if !front.open || over => {
                    let held = self.held.pop_front().expect("a front");
                    self.held_bytes -= held.bytes;
                    self.release(held, show)?;
                }
                _ => return ControlFlow::Continue(()),
            }
        }
    }

    /// Shows `held`, or keeps it in the ring; a call `--failed` would show only once it fails
    /// goes unseen.
    fn release(&mut self, held: Held, show: &mut Show<'_>) -> ControlFlow<()> {
        if held.open && held.candidate {
            return ControlFlow::Continue(());
        }
        if held.open && (self.ring.is_some() || self.follow) {
            self.remember(&held.activity);
        }
        let Some(ring) = &mut self.ring else {
            return self.show(held, show);
        };
        ring.bytes += held.bytes;
        ring.held.push_back(held);
        self.trim_ring();
        ControlFlow::Continue(())
    }

    /// Lets the oldest entries of the ring go while it holds more than N, or more than the
    /// window's bytes and more than the newest.
    fn trim_ring(&mut self) {
        let Some(ring) = &mut self.ring else {
            return;
        };
        while ring.held.len() > ring.tail || (ring.held.len() > 1 && ring.bytes > self.window) {
            ring.cut |= ring.held.len() <= ring.tail;
            let gone = ring.held.pop_front().expect("an entry");
            ring.bytes -= gone.bytes;
            // A call the ring lets go is never shown, so its end is not remembered either.
            while let Some(late) = self.late.front()
                && late.seq <= gone.activity.seq
            {
                self.late_bytes -= json_size(late);
                self.late.pop_front();
            }
        }
    }

    /// Shows what the ring holds, and a warning when its bytes left it fewer than N entries.
    fn show_ring(&mut self, show: &mut Show<'_>) -> ControlFlow<()> {
        let Some(ring) = self.ring.take() else {
            return ControlFlow::Continue(());
        };
        let shown = ring.held.len();
        for held in ring.held {
            self.show(held, show)?;
        }
        if ring.cut && shown < ring.tail {
            show(LogEvent::Warning(Issue {
                code: IssueCode::LogTailShortened,
                message: format!(
                    "the log shows only the last {shown} of the {} entries asked for, as \
                     together they would hold more than {}",
                    ring.tail,
                    exact_size(self.window),
                ),
                details: Some(json!({ "requested": ring.tail, "shown": shown })),
            }))?;
        }
        ControlFlow::Continue(())
    }

    /// Remembers the call `activity` shows as not ended, forgetting the oldest past the bounds.
    fn remember(&mut self, activity: &LogActivity) {
        let late = LogActivity {
            input: None,
            thought: None,
            ..activity.clone()
        };
        self.late_bytes += json_size(&late);
        self.late.push_back(late);
        while self.late.len() > LATE_CALLS || self.late_bytes > self.window {
            let forgotten = self.late.pop_front().expect("a late call");
            self.late_bytes -= json_size(&forgotten);
        }
    }

    /// Shows, at the end of the record while it is followed, what the ring and the window hold,
    /// a call that has not ended as in progress; a call `--failed` would show only once it fails
    /// stays held.
    pub(super) fn pause(&mut self, show: &mut Show<'_>) -> ControlFlow<()> {
        for held in std::mem::take(&mut self.held) {
            if held.open && held.candidate {
                self.held.push_back(held);
            } else {
                self.held_bytes -= held.bytes;
                self.release(held, show)?;
            }
        }
        self.show_ring(show)
    }

    /// Shows `held` after the headers of the runs before it.
    fn show(&mut self, held: Held, show: &mut Show<'_>) -> ControlFlow<()> {
        if let Some(run) = held.run
            && self.header != Some(run)
        {
            // Under `--follow --failed`, a failed call can be shown after a later run's entries
            // while an earlier call is held, so a filtered entry gets its own run's header again.
            let first = if self.filtered { run } else { self.next_header };
            for shown in &self.runs[first..=run] {
                show(LogEvent::Run(shown.header.clone()))?;
            }
            self.next_header = self.next_header.max(run + 1);
            self.header = Some(run);
        }
        show(LogEvent::Activity(held.activity))
    }

    /// Shows what the window and the ring hold at the record's end, the headers of the runs
    /// without entries (with `--tail`, those after its last entry), how many lines were skipped,
    /// `skipped` of them by the framer, and, when the read stopped at the bound `cut` before the
    /// record's end, that the entries after it are not shown.
    ///
    /// # Errors
    ///
    /// `log_entry_not_found` when `--item` names a number past the last entry read.
    pub(super) fn finish(
        mut self,
        skipped: u64,
        cut: Option<usize>,
        show: &mut Show<'_>,
    ) -> Result<(), OpError> {
        if self.drain(skipped, cut, show).is_break() {
            return Ok(());
        }
        if let LogSelection::Items(ranges) = self.selection {
            let missing = ranges
                .iter()
                .filter(|range| *range.end() > self.last)
                .map(|range| (*range.start()).max(self.last + 1))
                .min();
            if let Some(requested) = missing {
                return Err(self.not_found(requested, cut));
            }
        }
        Ok(())
    }

    fn drain(&mut self, skipped: u64, cut: Option<usize>, show: &mut Show<'_>) -> ControlFlow<()> {
        while let Some(held) = self.held.pop_front() {
            self.release(held, show)?;
        }
        self.show_ring(show)?;
        // With `--tail`, the runs after the last entry it shows have their headers, as every run
        // of a log without one does; a run before its first entry has none.
        if !self.filtered || self.tailed {
            for run in &self.runs[self.next_header..] {
                show(LogEvent::Run(run.header.clone()))?;
            }
        }
        let skipped = skipped + self.unreadable;
        if skipped > 0 {
            show(LogEvent::Warning(Issue {
                code: IssueCode::LogEntriesSkipped,
                message: format!(
                    "{skipped} {} of the harness's record {} longer than 16 MiB or not in a form \
                     Pandra reads, so the log leaves {} out",
                    plural(skipped, "line", "lines"),
                    plural(skipped, "was", "were"),
                    plural(skipped, "it", "them"),
                ),
                details: Some(json!({ "count": skipped })),
            }))?;
        }
        if let Some(bytes) = cut {
            show(LogEvent::Warning(Issue {
                code: IssueCode::LogRecordCut,
                message: format!(
                    "the log read the first {} of the harness's record of the conversation, the \
                     most it reads, so the entries after them are not shown",
                    exact_size(bytes),
                ),
                details: Some(json!({ "bytes": bytes })),
            }))?;
        }
        ControlFlow::Continue(())
    }

    /// The error that the log has no entry `requested`, among the entries of the bound `cut` of
    /// the record when the read stopped there.
    fn not_found(&self, requested: u64, cut: Option<usize>) -> OpError {
        let within = cut.map_or_else(String::new, |bytes| {
            format!(
                " in the first {} of the harness's record, the most the log reads",
                exact_size(bytes)
            )
        });
        let message = if self.last == 0 {
            format!("the log of session {} has no entries{within}", self.session)
        } else {
            format!(
                "no entry #{requested} in the log of session {}{within}; the last is #{}",
                self.session, self.last
            )
        };
        let last = (self.last > 0).then_some(self.last);
        OpError::new(ErrorCode::LogEntryNotFound, message)
            .with_details(json!({ "requested": requested, "last": last }))
    }
}

/// Where the log's lines go; `Break` stops the command quietly.
pub(super) type Show<'a> = dyn FnMut(LogEvent) -> ControlFlow<()> + 'a;

/// An event of `update` with no fields.
fn empty(update: ActivityKind) -> ActivityEvent {
    ActivityEvent {
        update,
        text: None,
        tool_call_id: None,
        title: None,
        kind: None,
        status: None,
        entries: None,
    }
}

/// A message of `update` with `text`.
fn text_event(update: ActivityKind, text: String) -> ActivityEvent {
    ActivityEvent {
        text: Some(text),
        ..empty(update)
    }
}

/// Ends the call `activity` shows with `status`, `error`, and `output`.
fn end(
    activity: &mut LogActivity,
    status: ToolStatus,
    error: Option<String>,
    output: Option<String>,
) {
    activity.activity.status = Some(status);
    activity.error = error;
    activity.output = output;
}

/// The last lines of `output` that are not blank.
fn last_lines(output: &str) -> String {
    let mut lines: Vec<&str> = output
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(ERROR_LINES)
        .collect();
    lines.reverse();
    lines.join("\n")
}

/// The bytes the window counts for `activity`: its JSON, and its tool input as it lies in memory,
/// where each value of a short array such as `[0,0]` takes far more than its two bytes of text.
fn size(activity: &LogActivity) -> usize {
    json_size(activity) + activity.input.as_ref().map_or(0, value_size)
}

/// The bytes `value` takes in memory: each value, and the text of each string and key.
fn value_size(value: &Value) -> usize {
    let own = size_of::<Value>();
    match value {
        Value::String(text) => own + text.len(),
        Value::Array(values) => own + values.iter().map(value_size).sum::<usize>(),
        Value::Object(map) => {
            own + map
                .iter()
                .map(|(key, value)| size_of::<String>() + key.len() + value_size(value))
                .sum::<usize>()
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => own,
    }
}

/// The bytes `activity` takes as JSON.
fn json_size(activity: &LogActivity) -> usize {
    struct Count(usize);
    impl io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Writing to a counter fails only if serializing does, which a `LogActivity` never does.
    let _ = serde_json::to_writer(&mut count, activity);
    count.0
}

/// `one` when `count` is 1, otherwise `many`.
fn plural(count: u64, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}
