//! A session's `Log` tab: the entries `pandra logs SESSION --tail 100 --follow` shows, laid out
//! for the pane from the `LogEvent`s `session_logs_read` gives, each text escaped by `LogText` as the
//! command escapes it, with the end in sight until the tab is scrolled.

#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};

use pandra_ops::session::{
    LogSelection, LogsRequest, log_plan_line, log_run_summary, session_logs_read, tool_status_mark,
};
use pandra_package::LogText;
use pandra_protocol::{
    ActivityKind, LogActivity, LogEvent, LogRun, Outcome, SessionId, ToolStatus,
};
use ratatui::Frame;
use ratatui::buffer::CellWidth as _;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_segmentation::UnicodeSegmentation as _;

use crate::forms::unset::{NOTHING_TO_UNSET, U_UNSET};
use crate::item::Item;
use crate::jobs::{Job, JobOutput};
use crate::mouse::Wheel;
use crate::paging::{Paging, paging};
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::sessions::Named;
use crate::style::{Styles, Tone, outcome_tone};
use crate::text::{Naming, warning_view, wrap_words};

/// How many of the last entries the tab starts from, as `pandra logs --tail 100`.
pub(crate) const LOG_TAIL: usize = 100;

/// The most lines the tab keeps, the oldest dropped first.
pub(crate) const LOG_KEPT_LINES: usize = 5_000;

/// The most bytes of text the tab keeps, counted by each line's capacity.
pub(crate) const LOG_KEPT_BYTES: usize = 8 << 20;

/// The width of the column an entry's number stands in, right-aligned.
const NUMBER_WIDTH: usize = 6;

/// The column an entry's text, and its later lines, start at: after its number and a space.
const TEXT_COLUMN: usize = NUMBER_WIDTH + 1;

/// What a line of the tab is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineKind {
    /// A run's header, drawn between `──` runs across the pane, its outcome toned.
    Rule { outcome: Option<Outcome> },
    /// An entry's first line, its number beside it, its call's mark toned.
    Entry { seq: u64, mark: Option<ToolStatus> },
    /// A later line of an entry, at the entry's text column.
    Under,
    /// A warning of the reader, such as a record it cut.
    Warning,
}

/// A line of the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LogLine {
    pub(crate) text: String,
    pub(crate) kind: LineKind,
}

/// What the stream gives for one event: its lines within the tab's bounds, and, for an entry,
/// its `seq` and the hash of the lines it gives, which the tab keeps for a restart even when the
/// bounds dropped the entry's numbered row; for a run's header, its run and outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Framed {
    pub(crate) seq: Option<u64>,
    pub(crate) hash: u64,
    pub(crate) run: Option<(String, Option<Outcome>)>,
    pub(crate) lines: Vec<LogLine>,
}

/// What a stream started again skips: what the tab already shows.
#[derive(Debug, Clone, Default)]
pub(crate) struct Shown {
    /// The highest `seq` the tab has shown.
    pub(crate) highest: Option<u64>,
    /// The hash of the lines it drew last for each `seq` it keeps.
    pub(crate) hashes: BTreeMap<u64, u64>,
    /// The runs and outcomes whose headers it keeps.
    pub(crate) runs: Vec<(String, Option<Outcome>)>,
}

/// The hash of `lines`, their text and their kind.
fn hash(lines: &[LogLine]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for line in lines {
        line.text.hash(&mut hasher);
        // The kind's words name its outcome and its mark, which have no hash of their own.
        format!("{:?}", line.kind).hash(&mut hasher);
    }
    hasher.finish()
}

/// Lines built within the tab's bounds: past [`LOG_KEPT_LINES`] lines or [`LOG_KEPT_BYTES`] of
/// text, the earliest are dropped as each is added, as the tab would drop them.
#[derive(Default)]
struct Bounded {
    lines: VecDeque<LogLine>,
    bytes: usize,
}

impl Bounded {
    fn push(&mut self, mut line: LogLine) {
        if line.text.len() > LOG_KEPT_BYTES {
            let mut end = LOG_KEPT_BYTES;
            while !line.text.is_char_boundary(end) {
                end -= 1;
            }
            line.text.truncate(end);
            line.text.shrink_to_fit();
        }
        self.bytes += line.text.capacity();
        self.lines.push_back(line);
        while self.lines.len() > LOG_KEPT_LINES || self.bytes > LOG_KEPT_BYTES {
            let Some(dropped) = self.lines.pop_front() else {
                break;
            };
            self.bytes -= dropped.text.capacity();
        }
    }
}

/// The lines of `text`, escaped, its first of `first`'s kind and each later one `Under`.
fn text_lines(into: &mut Bounded, text: &str, first: LineKind) {
    let escaped = LogText(text).to_string();
    for (index, line) in escaped.trim_end_matches('\n').split('\n').enumerate() {
        into.push(LogLine {
            text: line.to_owned(),
            kind: if index == 0 { first } else { LineKind::Under },
        });
    }
}

/// A run's header: its first 8 digits, when it started, its mode, its outcome or `running`, and
/// its cost when known, each a field the frame wraps between.
fn header(run: &LogRun) -> LogLine {
    let mut text = log_run_summary(run);
    // Charge only the header's byte length against the retention budget.
    text.shrink_to_fit();
    LogLine {
        text,
        kind: LineKind::Rule {
            outcome: run.outcome,
        },
    }
}

/// An entry's lines: what it is, after its number, and a failed call's error under it.
fn entry(activity: &LogActivity, into: &mut Bounded) {
    let event = &activity.activity;
    let text = |text: &Option<String>| text.clone().unwrap_or_default();
    let (what, mark) = match event.update {
        ActivityKind::UserMessage => (format!("> {}", text(&event.text)), None),
        ActivityKind::AgentMessage | ActivityKind::Output => (text(&event.text), None),
        ActivityKind::ToolCall | ActivityKind::ToolCallUpdate => (
            format!("{} {}", tool_status_mark(event.status), text(&event.title)),
            event.status,
        ),
        ActivityKind::Plan => (
            log_plan_line(event.entries.as_deref().unwrap_or_default(), str::to_owned),
            None,
        ),
    };
    let kind = LineKind::Entry {
        seq: activity.seq,
        mark,
    };
    text_lines(into, &what, kind);
    if let Some(error) = &activity.error {
        text_lines(into, error, LineKind::Under);
    }
}

/// What the stream gives of `event`, or `None` for one `shown` says the tab already shows.
pub(crate) fn frame(event: &LogEvent, shown: &Shown) -> Option<Framed> {
    let mut lines = Bounded::default();
    let (seq, run) = match event {
        LogEvent::Run(run) => {
            let key = (run.run_id.to_string(), run.outcome);
            if shown.runs.contains(&key) {
                return None;
            }
            lines.push(header(run));
            (None, Some(key))
        }
        LogEvent::Activity(activity) => {
            entry(activity, &mut lines);
            (Some(activity.seq), None)
        }
        LogEvent::Warning(issue) => {
            for line in warning_view(issue).lines() {
                lines.push(LogLine {
                    text: line,
                    kind: LineKind::Warning,
                });
            }
            (None, None)
        }
        _ => return None,
    };
    let lines: Vec<LogLine> = lines.lines.into();
    let hash = hash(&lines);
    if let Some(seq) = seq
        && shown.highest.is_some_and(|highest| seq <= highest)
        // An entry shown before is sent again only when the tab still keeps it and its lines
        // changed, such as a call that has since completed.
        && shown.hashes.get(&seq).is_none_or(|&kept| kept == hash)
    {
        return None;
    }
    Some(Framed {
        seq,
        hash,
        run,
        lines,
    })
}

/// The frames a stream gave its tab: those its last read published, which the tab takes whole,
/// and those of the read under way. Together they keep the tab's bounds, [`LOG_KEPT_LINES`] lines
/// and [`LOG_KEPT_BYTES`] bytes counted as [`LogTab::push`] counts them, the oldest dropped first.
#[derive(Default)]
pub(crate) struct Inbox {
    frames: VecDeque<Framed>,
    /// How many frames at the front are published.
    published: usize,
    lines: usize,
    bytes: usize,
}

/// The bytes `framed`'s lines take, as the tab counts them.
fn framed_bytes(framed: &Framed) -> usize {
    framed.lines.iter().map(|line| line.text.capacity()).sum()
}

impl Inbox {
    /// Adds `framed` to the frames not published yet, dropping the oldest frames past the bounds.
    pub(crate) fn put(&mut self, framed: Framed) {
        self.lines += framed.lines.len();
        self.bytes += framed_bytes(&framed);
        self.frames.push_back(framed);
        while self.lines > LOG_KEPT_LINES || self.bytes > LOG_KEPT_BYTES {
            let Some(dropped) = self.frames.pop_front() else {
                break;
            };
            self.lines -= dropped.lines.len();
            self.bytes -= framed_bytes(&dropped);
            self.published = self.published.saturating_sub(1);
        }
    }

    /// Makes every frame put so far takeable.
    pub(crate) fn publish(&mut self) {
        self.published = self.frames.len();
    }

    /// Takes every published frame.
    pub(crate) fn take(&mut self) -> Vec<Framed> {
        let taken: Vec<Framed> = self.frames.drain(..self.published).collect();
        self.published = 0;
        for framed in &taken {
            self.lines -= framed.lines.len();
            self.bytes -= framed_bytes(framed);
        }
        taken
    }
}

/// What a stream gives its tab's inbox.
pub(crate) enum Step {
    /// A frame of the read under way.
    Put(Framed),
    /// The read is shown whole.
    Publish,
}

/// Gives `step` to `inbox`; `Break` once the tab has dropped its share of it, which ends the
/// stream.
pub(crate) fn deliver(inbox: &Arc<Mutex<Inbox>>, step: Step) -> ControlFlow<()> {
    if Arc::strong_count(inbox) == 1 {
        return ControlFlow::Break(());
    }
    let mut inbox = inbox.lock().expect("lock poisoned");
    match step {
        Step::Put(framed) => inbox.put(framed),
        Step::Publish => inbox.publish(),
    }
    ControlFlow::Continue(())
}

/// The job that streams the log of `session` into `inbox`, each event framed and each read
/// published once shown, skipping what `shown` says the tab shows; it ends once the tab drops
/// its share of the inbox.
fn stream(session: SessionId, shown: Shown, inbox: Arc<Mutex<Inbox>>) -> Job {
    Job::new(move |cx| async move {
        // The first frame says the stream started.
        let started = Framed {
            seq: None,
            hash: 0,
            run: None,
            lines: Vec::new(),
        };
        if deliver(&inbox, Step::Put(started)).is_break()
            || deliver(&inbox, Step::Publish).is_break()
        {
            return Ok(());
        }
        let request = LogsRequest {
            session: session.to_string(),
            selection: LogSelection::Default,
            tail: Some(LOG_TAIL),
            since: None,
            follow: true,
        };
        session_logs_read(
            &cx,
            &request,
            &mut |event| match frame(&event, &shown) {
                Some(framed) => deliver(&inbox, Step::Put(framed)),
                None => ControlFlow::Continue(()),
            },
            &mut || deliver(&inbox, Step::Publish),
        )
        .await
    })
    .streaming()
}

/// A session's `Log` tab.
pub(crate) struct LogTab {
    session: Named,
    /// Whether the next reload starts the stream: at first, when the session's row changes its
    /// status or when it was last active, after a handoff, and after a change, until the stream
    /// says it started.
    stale: Cell<bool>,
    /// The inbox of the stream started last, shared with it.
    inbox: RefCell<Option<Arc<Mutex<Inbox>>>>,
    lines: VecDeque<LogLine>,
    /// The entry each kept line belongs to, beside it, and how many lines each entry keeps, so an
    /// entry's hash leaves with its last line, even when the bounds cut its numbered row.
    owners: VecDeque<Option<u64>>,
    owned: BTreeMap<u64, usize>,
    /// Whether the stream that was started last still runs.
    streaming: Cell<bool>,
    bytes: usize,
    /// How many lines were dropped from the front, so an anchor stays on its line.
    dropped: usize,
    shown: Shown,
    /// The line, counted from the first ever kept, and the row within it the view starts at once
    /// scrolled; `None` while the end is in sight.
    anchor: Cell<Option<(usize, usize)>>,
    /// The rows and the columns of the last frame: a page, and the width rows are counted at.
    page: Cell<usize>,
    width: Cell<usize>,
    /// Where the last page starts, kept for the lines kept and the size it was found at, so that
    /// keys taken between two frames count the last page's rows once.
    last_page: Cell<Option<(LastPageOf, (usize, usize))>>,
    failed: Option<crate::text::ErrorView>,
}

/// What the last page's start depends on: the lines dropped and kept, the width, and the page.
type LastPageOf = (usize, usize, usize, usize);

impl LogTab {
    pub(crate) fn new(session: Named) -> Self {
        Self {
            session,
            stale: Cell::new(true),
            inbox: RefCell::new(None),
            lines: VecDeque::new(),
            owners: VecDeque::new(),
            owned: BTreeMap::new(),
            streaming: Cell::new(false),
            bytes: 0,
            dropped: 0,
            shown: Shown::default(),
            anchor: Cell::new(None),
            page: Cell::new(1),
            width: Cell::new(1),
            last_page: Cell::new(None),
            failed: None,
        }
    }

    /// Keeps `framed`'s lines within the bounds, the oldest dropped first, and what a restart
    /// skips.
    pub(crate) fn push(&mut self, framed: Framed) {
        if let Some(seq) = framed.seq {
            self.shown.hashes.insert(seq, framed.hash);
            self.shown.highest = Some(self.shown.highest.map_or(seq, |highest| highest.max(seq)));
        }
        if let Some(run) = framed.run {
            self.shown.runs.push(run);
        }
        for line in framed.lines {
            let mut bounded = Bounded::default();
            bounded.push(line);
            for line in bounded.lines {
                self.bytes += line.text.capacity();
                self.lines.push_back(line);
                self.owners.push_back(framed.seq);
                if let Some(seq) = framed.seq {
                    *self.owned.entry(seq).or_default() += 1;
                }
            }
        }
        while self.lines.len() > LOG_KEPT_LINES || self.bytes > LOG_KEPT_BYTES {
            let Some(dropped) = self.lines.pop_front() else {
                break;
            };
            self.bytes -= dropped.text.capacity();
            self.dropped += 1;
            // An entry's hash leaves with its last kept line.
            if let Some(Some(seq)) = self.owners.pop_front()
                && let Some(count) = self.owned.get_mut(&seq)
            {
                *count -= 1;
                if *count == 0 {
                    self.owned.remove(&seq);
                    self.shown.hashes.remove(&seq);
                }
            }
        }
        if self.shown.runs.len() > LOG_KEPT_LINES {
            let extra = self.shown.runs.len() - LOG_KEPT_LINES;
            self.shown.runs.drain(..extra);
        }
    }

    /// `at`, a line counted from the first ever kept and a row within it, as a place the tab
    /// still keeps at the last frame's width: the first row kept for a line dropped since, and
    /// the line's last row for a row past it, as after the pane widened.
    fn normal(&self, at: (usize, usize)) -> (usize, usize) {
        self.place(at)
            .map_or((self.dropped, 0), |(line, row, _)| (line, row))
    }

    /// [`Self::normal`]'s place of `at` with the rows its line takes, or none when no line is
    /// kept.
    fn place(&self, at: (usize, usize)) -> Option<(usize, usize, usize)> {
        let (line, row) = at;
        if self.lines.is_empty() {
            return None;
        }
        let last = self.dropped + self.lines.len() - 1;
        let (line, row) = if line < self.dropped {
            (self.dropped, 0)
        } else {
            (line.min(last), row)
        };
        let rows = row_count(&self.lines[line - self.dropped], self.width.get()).max(1);
        Some((line, row.min(rows - 1), rows))
    }

    /// The place `count` rows above `at`, at most the first row kept; each line's rows counted
    /// once.
    fn rows_up(&self, at: (usize, usize), count: usize) -> (usize, usize) {
        let (mut line, mut row) = self.normal(at);
        let mut left = count;
        while left > 0 {
            if row >= left {
                return (line, row - left);
            }
            left -= row;
            if line == self.dropped {
                return (line, 0);
            }
            left -= 1;
            line -= 1;
            row = row_count(&self.lines[line - self.dropped], self.width.get()).saturating_sub(1);
        }
        (line, row)
    }

    /// The place `count` rows below `at`, at most the last row kept; each line's rows counted
    /// once.
    fn rows_down(&self, at: (usize, usize), count: usize) -> (usize, usize) {
        let Some((mut line, mut row, mut rows)) = self.place(at) else {
            return (self.dropped, 0);
        };
        let end = self.dropped + self.lines.len();
        let mut left = count;
        loop {
            let within = rows - 1 - row;
            if within >= left {
                return (line, row + left);
            }
            if line + 1 == end {
                return (line, rows - 1);
            }
            left -= within + 1;
            line += 1;
            row = 0;
            rows = row_count(&self.lines[line - self.dropped], self.width.get()).max(1);
        }
    }

    /// Where a frame that follows the end starts at the last frame's size: `page - 1` rows above
    /// the last row kept.
    fn last_top(&self) -> (usize, usize) {
        let of = (
            self.dropped,
            self.lines.len(),
            self.width.get(),
            self.page.get(),
        );
        if let Some((found, top)) = self.last_page.get()
            && found == of
        {
            return top;
        }
        let Some(last) = self.lines.back() else {
            return (self.dropped, 0);
        };
        let rows = row_count(last, self.width.get()).max(1);
        let end = (self.dropped + self.lines.len() - 1, rows - 1);
        let top = self.rows_up(end, self.page.get().saturating_sub(1));
        self.last_page.set(Some((of, top)));
        top
    }

    /// Whether `at`, a kept place, is at or past the last page's top. Each line takes a row at
    /// least, so with a page of lines below `at`'s the end is out of sight, and the rows of the
    /// end, which can be a long entry far below, are not counted.
    fn at_last_page(&self, at: (usize, usize)) -> bool {
        let below = (self.dropped + self.lines.len()).saturating_sub(at.0 + 1);
        below < self.page.get() && at >= self.last_top()
    }

    /// The rows of `line` within `width` columns.
    fn rows(line: &LogLine, width: usize, styles: &Styles) -> Vec<Line<'static>> {
        let tone = |status: Option<ToolStatus>| match status {
            Some(ToolStatus::Completed) => Tone::Ready,
            Some(ToolStatus::Failed) => Tone::Failed,
            _ => Tone::Plain,
        };
        match line.kind {
            LineKind::Rule { outcome } => rule(line, outcome, width, styles),
            LineKind::Entry { seq, mark } => {
                let number = format!("{:>NUMBER_WIDTH$} ", format!("#{seq}"));
                let mut spans = Vec::new();
                let mut text = line.text.as_str();
                if mark.is_some()
                    && let Some(first) = text.chars().next()
                {
                    let (head, rest) = text.split_at(first.len_utf8());
                    spans.push(Span::styled(head.to_owned(), styles.tone(tone(mark))));
                    text = rest;
                }
                spans.push(Span::raw(text.to_owned()));
                wrap_words(
                    vec![Span::raw(number)],
                    &" ".repeat(TEXT_COLUMN),
                    &spans,
                    width,
                )
            }
            LineKind::Under => {
                let indent = " ".repeat(TEXT_COLUMN);
                wrap_words(
                    vec![Span::raw(indent.clone())],
                    &indent,
                    &[Span::raw(line.text.clone())],
                    width,
                )
            }
            LineKind::Warning => wrap_words(Vec::new(), "", &[Span::raw(line.text.clone())], width),
        }
    }
}

/// A run's header between `──` runs across `width` columns, its outcome toned; when its fields
/// do not fit, they wrap between fields onto the rows under the first field.
fn rule(
    line: &LogLine,
    outcome: Option<Outcome>,
    width: usize,
    styles: &Styles,
) -> Vec<Line<'static>> {
    let tone = outcome_tone(outcome);
    let word = outcome.map_or("running", Outcome::as_str);
    let fields: Vec<&str> = line.text.split("  ").collect();
    let mut spans = Vec::new();
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("  "));
        }
        let style = if *field == word {
            styles.tone(tone)
        } else {
            Style::new()
        };
        spans.push(Span::styled((*field).to_owned(), style));
    }
    let mut rows = wrap_words(vec![Span::raw("── ")], "   ", &spans, width);
    // The rule goes on to the pane's edge after the last field.
    if let Some(last) = rows.last_mut() {
        let used = last.width();
        if used + 1 < width {
            last.push_span(Span::raw(format!(" {}", "─".repeat(width - used - 1))));
        }
    }
    rows
}

/// The length past which a line is cut into rows by characters rather than wrapped between
/// words, so a frame's work for one long line is bounded by the rows it draws.
const LONG_LINE: usize = 64 << 10;

/// The column a line's text starts at, and its later rows.
fn indent_of(kind: LineKind) -> usize {
    match kind {
        LineKind::Rule { .. } => 3,
        LineKind::Entry { .. } | LineKind::Under => TEXT_COLUMN,
        LineKind::Warning => 0,
    }
}

/// How many rows `line` takes within `width` columns.
fn row_count(line: &LogLine, width: usize) -> usize {
    if line.text.len() <= LONG_LINE {
        return LogTab::rows(line, width, &Styles::new(crate::style::Coloring::Off)).len();
    }
    long_rows(line, width, 0, usize::MAX, |_, _| {}).max(1)
}

/// Walks the rows of a long `line` within `width` columns, cut between graphemes by the cells
/// they take, and gives `each` the rows `from` to `from + count` with their index; returns how
/// many rows the line takes, past `from + count` when there are more. No row outside that range
/// is built.
fn long_rows(
    line: &LogLine,
    width: usize,
    from: usize,
    count: usize,
    mut each: impl FnMut(usize, &str),
) -> usize {
    let room = width.saturating_sub(indent_of(line.kind)).max(1);
    let (mut row, mut used, mut start) = (0, 0, 0);
    let end = from.saturating_add(count);
    for (at, grapheme) in line.text.grapheme_indices(true) {
        // The terminal draws nothing of a control character, such as a tab the log keeps.
        let cells = if grapheme.contains(char::is_control) {
            0
        } else {
            usize::from(grapheme.cell_width())
        };
        if used + cells > room && used > 0 {
            if (from..end).contains(&row) {
                each(row, &line.text[start..at]);
            }
            row += 1;
            used = 0;
            start = at;
        }
        used += cells;
    }
    if (from..end).contains(&row) {
        each(row, &line.text[start..]);
    }
    row + 1
}

/// The rows `from` to `from + count` of `line` within `width` columns: a long line is cut
/// between graphemes by the cells they take, without its words, building only the rows asked
/// for.
fn row_range(
    line: &LogLine,
    width: usize,
    styles: &Styles,
    from: usize,
    count: usize,
) -> Vec<Line<'static>> {
    if line.text.len() <= LONG_LINE {
        return LogTab::rows(line, width, styles)
            .into_iter()
            .skip(from)
            .take(count)
            .collect();
    }
    let indent = indent_of(line.kind);
    let mut rows = Vec::new();
    long_rows(line, width, from, count, |at, text| {
        let lead = match line.kind {
            LineKind::Entry { seq, .. } if at == 0 => {
                format!("{:>NUMBER_WIDTH$} ", format!("#{seq}"))
            }
            _ => " ".repeat(indent),
        };
        rows.push(Line::from(vec![
            Span::raw(lead),
            Span::raw(text.to_owned()),
        ]));
    });
    rows
}

impl Screen for LogTab {
    fn title(&self) -> Naming {
        self.session.id.short().into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        vec![U_UNSET]
    }

    fn unavailable(&self) -> Vec<&'static str> {
        vec![U_UNSET.key]
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        if let Some(lines) = &self.failed {
            crate::list::draw_error(frame, area, lines, styles);
            return;
        }
        let width = usize::from(area.width);
        let height = usize::from(area.height);
        self.page.set(height.max(1));
        self.width.set(width);
        // A pane grown since the last move, such as by a zoom, can put the anchor past the last
        // page: the end is then in sight, and the view follows it again.
        if let Some(anchor) = self.anchor.get()
            && self.at_last_page(self.normal(anchor))
        {
            self.anchor.set(None);
        }
        // Only the rows drawn are built: from the anchor down, or from the end up.
        let rows: Vec<Line<'static>> = if let Some(anchor) = self.anchor.get() {
            // At this frame's width, as the pane may have changed since the anchor was set.
            let (line, row) = self.normal(anchor);
            let first = line - self.dropped;
            let mut rows = Vec::new();
            for (at, line) in self.lines.iter().enumerate().skip(first) {
                if rows.len() >= height {
                    break;
                }
                let from = if at == first { row } else { 0 };
                rows.extend(row_range(line, width, styles, from, height - rows.len()));
            }
            rows
        } else {
            let mut rows: VecDeque<Line<'static>> = VecDeque::new();
            for line in self.lines.iter().rev() {
                if rows.len() >= height {
                    break;
                }
                let count = row_count(line, width);
                let need = (height - rows.len()).min(count);
                let from = count - need;
                for shown in row_range(line, width, styles, from, need).into_iter().rev() {
                    rows.push_front(shown);
                }
            }
            rows.into()
        };
        frame.render_widget(Paragraph::new(rows), area);
    }

    fn wheel(&mut self, wheel: Wheel) {
        // A text scrolls two lines.
        for _ in 0..2 {
            let _ = self.handle(wheel.key());
        }
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        let page = self.page.get();
        // Where the moves start, the end's page while following; each counts the rows of the
        // line it starts on once.
        let anchor = self.anchor.get();
        let start = anchor.unwrap_or_else(|| self.last_top());
        // A move down stops at the last page, where the view follows the end again.
        let down = |rows: usize| {
            anchor.and_then(|_| {
                let to = self.rows_down(start, rows);
                (!self.at_last_page(to)).then_some(to)
            })
        };
        if let Some(paging) = paging(key) {
            let to = match paging {
                Paging::Up(amount) => Some(self.rows_up(start, amount.rows(page))),
                Paging::Down(amount) => down(amount.rows(page)),
            };
            self.anchor.set(to);
            return Action::None;
        }
        let to = match key.code {
            KeyCode::Up | KeyCode::Char('k') => Some(self.rows_up(start, 1)),
            KeyCode::Home => Some((self.dropped, 0)),
            KeyCode::Down | KeyCode::Char('j') => down(1),
            // The end comes back in sight, and stays there as entries arrive.
            KeyCode::End => None,
            // A log holds no key of the file.
            KeyCode::Char('U') => return Action::Say(NOTHING_TO_UNSET.to_owned()),
            _ => return Action::Unhandled,
        };
        self.anchor.set(to);
        Action::None
    }

    fn loaded(&mut self, output: JobOutput) {
        // The stream ended: the history read, and the run, when one owned the session, ended.
        self.streaming.set(false);
        if let Err(error) = output {
            self.failed = Some(crate::text::error_view(&error));
        }
    }

    fn reload(&self) -> Option<Job> {
        if !self.stale.get() {
            return None;
        }
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        // A restart drops the earlier stream's inbox, which ends that stream.
        *self.inbox.borrow_mut() = Some(Arc::clone(&inbox));
        self.streaming.set(true);
        Some(stream(self.session.id, self.shown.clone(), inbox))
    }

    fn drain(&mut self) -> bool {
        let Some(inbox) = self.inbox.get_mut() else {
            return false;
        };
        let taken = inbox.lock().expect("lock poisoned").take();
        let arrived = !taken.is_empty();
        for framed in taken {
            self.push(framed);
        }
        if arrived {
            self.stale.set(false);
            self.failed = None;
        }
        arrived
    }

    fn refreshed(&mut self, item: &Item) -> bool {
        let Item::Session(named) = item else {
            return false;
        };
        // A new status or a later activity starts the stream again once it ended, as a run that
        // ended does; a stream that still follows its run is never replaced, since the new one
        // would start from the tail and lose what the old one had not read yet.
        // The row is kept as the stream last started from, so a change seen while the stream
        // still runs starts it again once it ended.
        let changed = !self.streaming.get()
            && (named.status != self.session.status || named.updated != self.session.updated);
        if changed {
            self.session = named.clone();
            self.stale.set(true);
        }
        changed
    }

    fn handed_back(&mut self) {
        self.stale.set(true);
    }

    fn changed(&mut self) {
        self.stale.set(true);
    }
}
