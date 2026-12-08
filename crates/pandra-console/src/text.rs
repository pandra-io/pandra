//! How text reaches the screen: what a package, a registry, a repository, or the configuration
//! chose is escaped, one cell at a time, so that it can neither act on the terminal nor hide.

#[cfg(test)]
mod tests;

use pandra_ops::OpError;
use pandra_package::{ShellCommand, ShownCommand, Untrusted};
use pandra_protocol::Issue;
use ratatui::buffer::CellWidth;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::list::Cut;
use crate::style::{Styles, Tone};

/// `text` as a cell of a screen: escaped as [`Untrusted`] escapes it. The one way a screen turns
/// text it was given into something it draws.
pub(crate) fn cell(text: &str) -> String {
    Untrusted(text).to_string()
}

/// A dotted key of the configuration file, each name in it a segment `key_segment` wrote, as a
/// cell: what could act on the terminal escaped, the quotes and backslashes of a quoted segment
/// kept, so that it reads as the file holds it.
pub(crate) fn key_cell(key: &str) -> String {
    ShellCommand(key).to_string()
}

/// A text that may name a part, such as `Set up ghcr.io/acme/notifier`: cut to a width, it cuts
/// the name first, with `…`, keeping the name's end, as a table's cell of names is cut, so that
/// the words around it stay; a text that names no part keeps its start.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Naming {
    text: String,
    /// Where the name is in `text`; empty for a text that names no part.
    name: std::ops::Range<usize>,
}

impl Naming {
    /// `before`, then the part's name, then `after`, each escaped already.
    pub(crate) fn new(before: &str, name: &str, after: &str) -> Self {
        Self {
            text: format!("{before}{name}{after}"),
            name: before.len()..before.len() + name.len(),
        }
    }

    /// The whole text.
    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    /// The text cut to `columns`: the name first, down to `least` columns, then the text's end,
    /// so that its first words stay.
    pub(crate) fn cut(&self, columns: usize, least: usize) -> String {
        let excess = width(&self.text).saturating_sub(columns);
        if excess == 0 {
            return self.text.clone();
        }
        if self.name.is_empty() {
            return crate::list::cut(&self.text, columns, Cut::KeepStart);
        }
        let name = &self.text[self.name.clone()];
        let kept = width(name).saturating_sub(excess).max(least).max(1);
        let text = format!(
            "{}{}{}",
            &self.text[..self.name.start],
            crate::list::cut(name, kept, Cut::KeepEnd),
            &self.text[self.name.end..]
        );
        match columns.checked_sub(1) {
            _ if width(&text) <= columns => text,
            Some(room) => format!("{}…", start_within(&text, room)),
            None => String::new(),
        }
    }
}

impl From<String> for Naming {
    fn from(text: String) -> Self {
        Self { text, name: 0..0 }
    }
}

impl From<&str> for Naming {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

impl std::fmt::Display for Naming {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// An error, a warning, or a notice as the console lays it out: its message, each of its
/// problems, and the steps that fix it, from the fields of the operation's error or issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ErrorView {
    /// The message, escaped by the operation.
    pub(crate) message: String,
    /// Each problem's message, escaped by the operation.
    pub(crate) problems: Vec<String>,
    pub(crate) steps: Vec<Step>,
    /// How the message is drawn: an error's in red and bold, a warning's and a notice's plain.
    pub(crate) tone: Tone,
}

/// A step that fixes an error: its description, escaped, and its command, as a shell reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) description: String,
    pub(crate) command: Option<String>,
}

impl ErrorView {
    /// An error the console itself found, such as a value of the wrong kind: `message` alone.
    pub(crate) fn failed(message: &str) -> Self {
        Self {
            message: message.to_owned(),
            problems: Vec::new(),
            steps: Vec::new(),
            tone: Tone::Failed,
        }
    }

    /// A notice of `text`, such as `Saved` and the warnings of a save: its first line the message,
    /// each later line a problem.
    pub(crate) fn notice(text: &str) -> Self {
        let mut lines = text.lines().map(str::to_owned);
        Self {
            message: lines.next().unwrap_or_default(),
            problems: lines.collect(),
            steps: Vec::new(),
            tone: Tone::Plain,
        }
    }

    /// The notice of `text` as [`ErrorView::notice`] lays it out, or none for empty `text`, such
    /// as a screen that closes with nothing to say.
    pub(crate) fn notices(text: &str) -> Vec<Self> {
        if text.is_empty() {
            Vec::new()
        } else {
            vec![Self::notice(text)]
        }
    }

    /// Whether it says only its message, which fits the bottom line.
    pub(crate) fn is_one_line(&self) -> bool {
        self.problems.is_empty() && self.steps.is_empty() && !self.message.contains('\n')
    }

    /// Its lines unwrapped, in the order and at the depths [`ErrorView::rows`] draws them, for a
    /// notice that joins it with other lines.
    pub(crate) fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = std::iter::once(&self.message)
            .filter(|message| !message.is_empty())
            .chain(&self.problems)
            .cloned()
            .collect();
        for step in &self.steps {
            lines.push(step.description.clone());
            lines.extend(step.command.iter().map(|command| format!("  {command}")));
        }
        lines
    }

    /// Its rows within `width` columns, as the error pop-up lays them out: the message, in red and
    /// bold for an error, then each problem, then each step's description with its command on the
    /// row under it, two columns deeper; each wrapped between words, its later rows under its own
    /// text, and a command cut between characters.
    pub(crate) fn rows(&self, width: u16, styles: &Styles) -> Vec<Line<'static>> {
        let columns = usize::from(width.max(1));
        let wrapped = |text: &str, indent: &str, style: Style| {
            text.lines()
                .flat_map(|line| {
                    wrap_words(
                        vec![Span::raw(indent.to_owned())],
                        indent,
                        &[Span::styled(line.to_owned(), style)],
                        columns,
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut rows = Vec::new();
        if !self.message.is_empty() {
            let style = match self.tone {
                // Bold as well, as lazygit's error pop-up shows its message.
                Tone::Failed => styles.problem.add_modifier(ratatui::style::Modifier::BOLD),
                _ => Style::default(),
            };
            rows.extend(wrapped(&self.message, "", style));
        }
        for problem in &self.problems {
            rows.extend(wrapped(problem, "", Style::default()));
        }
        for step in &self.steps {
            rows.extend(wrapped(&step.description, "", Style::default()));
            if let Some(command) = &step.command {
                rows.extend(hanging("  ", "  ", command, width, Style::default()));
            }
        }
        rows
    }
}

/// `error` as the console shows it: the operation's message and problems as they arrive, escaped
/// by the operation, a problem that only repeats the message's end left out, and each step that
/// fixes it, its command as a shell reads it.
pub(crate) fn error_view(error: &OpError) -> ErrorView {
    let error = error.to_error_object();
    let problems = error
        .issues
        .iter()
        // A single problem is often the end of the message already.
        .filter(|issue| !error.message.ends_with(issue.message.as_str()))
        .map(|issue| issue.message.clone())
        .collect();
    let steps = error
        .remediation
        .iter()
        .map(|step| Step {
            description: step.description.clone(),
            command: step
                .command
                .as_deref()
                .map(|command| ShownCommand(command).to_string()),
        })
        .collect();
    ErrorView {
        message: error.message,
        problems,
        steps,
        tone: Tone::Failed,
    }
}

/// `warning` as the console shows it: its message, escaped by the operation, then each step its
/// details give, its description through [`cell`] and its command as a shell reads it.
pub(crate) fn warning_view(warning: &Issue) -> ErrorView {
    let steps = warning
        .details
        .as_ref()
        .and_then(|details| details.get("remediation"))
        .and_then(|steps| steps.as_array())
        .into_iter()
        .flatten()
        .filter_map(|step| {
            let description = step.get("description")?.as_str()?;
            Some(Step {
                description: cell(description),
                command: step
                    .get("command")
                    .and_then(|command| command.as_str())
                    .map(|command| ShownCommand(command).to_string()),
            })
        })
        .collect();
    ErrorView {
        message: warning.message.clone(),
        problems: Vec::new(),
        steps,
        tone: Tone::Plain,
    }
}

/// `bytes` as the command line shows a size: bytes below 1 KiB, otherwise the largest unit that
/// keeps the number below 1,024, with one decimal.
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

/// The cells a terminal draws `text` in: ratatui draws each grapheme in cells of its own, so a
/// pair a font joins, such as lam and alef, takes two, as Codex's TUI measures a line.
pub(crate) fn width(text: &str) -> usize {
    Span::raw(text)
        .styled_graphemes(Style::default())
        .map(|grapheme| usize::from(grapheme.symbol.cell_width()))
        .sum()
}

/// The longest start of `text` within `columns` cells, cut between graphemes.
pub(crate) fn start_within(text: &str, columns: usize) -> String {
    let mut used = 0;
    let mut kept = String::new();
    for grapheme in Span::raw(text).styled_graphemes(Style::default()) {
        used += usize::from(grapheme.symbol.cell_width());
        if used > columns {
            break;
        }
        kept.push_str(grapheme.symbol);
    }
    kept
}

/// The longest end of `text` within `columns` cells, cut between graphemes.
pub(crate) fn end_within(text: &str, columns: usize) -> String {
    // What must go is the start whose width is at least the excess.
    let excess = width(text).saturating_sub(columns);
    let mut dropped = 0;
    let mut kept = String::new();
    for grapheme in Span::raw(text).styled_graphemes(Style::default()) {
        if dropped < excess {
            dropped += usize::from(grapheme.symbol.cell_width());
        } else {
            kept.push_str(grapheme.symbol);
        }
    }
    kept
}

/// `text` cut between graphemes into lines of at most `columns` cells; a grapheme wider than
/// `columns` is a line of its own.
pub(crate) fn lines_within(text: &str, columns: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for grapheme in Span::raw(text).styled_graphemes(Style::default()) {
        let cells = usize::from(grapheme.symbol.cell_width());
        if used + cells > columns && !line.is_empty() {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        line.push_str(grapheme.symbol);
        used += cells;
    }
    lines.push(line);
    lines
}

/// `text` after `lead`, cut between graphemes into lines of `columns` cells, each line after the
/// first after `indent`, so that a line wider than the screen reads as one: a command stays where it
/// starts.
pub(crate) fn hanging(
    lead: &str,
    indent: &str,
    text: &str,
    columns: u16,
    style: Style,
) -> Vec<Line<'static>> {
    let columns = usize::from(columns);
    let first = start_within(text, columns.saturating_sub(width(lead)).max(1));
    let mut lines = vec![Line::styled(format!("{lead}{first}"), style)];
    let rest = &text[first.len()..];
    if !rest.is_empty() {
        let room = columns.saturating_sub(width(indent)).max(1);
        lines.extend(
            lines_within(rest, room)
                .into_iter()
                .map(|part| Line::styled(format!("{indent}{part}"), style)),
        );
    }
    lines
}

/// The longest run of spaces a line drops where it breaks: a longer one, such as a package's
/// spaces in a description, is text of its own.
pub(crate) const BREAK_SPACES: usize = 2;

/// `spans` after `lead`, wrapped between words into lines of at most `columns` cells, each line
/// after the first after `indent`, their styles kept, as Codex's TUI wraps with an initial and a
/// subsequent indent. The run of one or two spaces where a line breaks is dropped; a longer run is
/// kept, as a word of its own. A word wider than a line is cut between graphemes, from where it
/// starts, so a long value stays beside its label; a lead that leaves no room for the value's
/// first grapheme keeps its line alone, the value starting on the next.
pub(crate) fn wrap_words(
    lead: Vec<Span<'static>>,
    indent: &str,
    spans: &[Span<'_>],
    columns: usize,
) -> Vec<Line<'static>> {
    let mut words = Words {
        lines: Wrapped::new(lead, indent),
        columns,
        room: columns.saturating_sub(width(indent)),
        gap: Vec::new(),
        start: Graphemes::new(&[]),
        count: 0,
        space: false,
        cells: 0,
    };
    let mut graphemes = Graphemes::new(spans);
    loop {
        let before = graphemes.clone();
        let Some(grapheme) = graphemes.next() else {
            break;
        };
        words.add(grapheme, before);
    }
    words.end_run();
    let Words { mut lines, gap, .. } = words;
    // Spaces at the end, such as those typed into a field, stay where they fit.
    if lines.used + gap.iter().map(|grapheme| grapheme.2).sum::<usize>() <= columns {
        lines.push_all(&gap);
    }
    lines.finish()
}

/// A grapheme as [`wrap_words`] reads it: its text, its style, its cells, and whether it is a space.
type Grapheme<'a> = (&'a str, Style, usize, bool);

/// The graphemes of spans as ratatui's `Span::styled_graphemes` gives them, those that hold a
/// control character left out, each a space where ratatui's `StyledGrapheme::is_whitespace` says
/// so, as its own wrapping reads one. A copy reads them again from where it was made, so a run
/// costs a copy and a count, never a list of its graphemes.
#[derive(Clone)]
struct Graphemes<'a> {
    /// The spans after the one being read.
    spans: std::slice::Iter<'a, Span<'a>>,
    /// The style of the span being read.
    style: Style,
    /// The graphemes left of the span being read.
    span: unicode_segmentation::Graphemes<'a>,
}

impl<'a> Graphemes<'a> {
    fn new(spans: &'a [Span<'a>]) -> Self {
        Self {
            spans: spans.iter(),
            style: Style::default(),
            span: "".graphemes(true),
        }
    }
}

impl<'a> Iterator for Graphemes<'a> {
    type Item = Grapheme<'a>;

    fn next(&mut self) -> Option<Grapheme<'a>> {
        loop {
            if let Some(symbol) = self.span.next() {
                if symbol.contains(char::is_control) {
                    continue;
                }
                let space = symbol == "\u{200b}"
                    || symbol.chars().all(char::is_whitespace) && symbol != "\u{a0}";
                let cells = usize::from(symbol.cell_width());
                return Some((symbol, self.style, cells, space));
            }
            let span = self.spans.next()?;
            self.style = Style::default().patch(span.style);
            self.span = span.content.as_ref().graphemes(true);
        }
    }
}

/// The state of [`wrap_words`], which places each run of spaces or of a word once it ends, from
/// its width, reading its graphemes again from where it starts.
struct Words<'a> {
    lines: Wrapped,
    columns: usize,
    /// The cells a line after the first has after its indent.
    room: usize,
    /// The spaces before the next word, which wait for it, so the spaces where a line breaks go.
    gap: Vec<Grapheme<'a>>,
    /// The graphemes from the run's first.
    start: Graphemes<'a>,
    /// How many graphemes the run has.
    count: usize,
    /// Whether the run is of spaces.
    space: bool,
    /// The cells of the run.
    cells: usize,
}

impl<'a> Words<'a> {
    /// Takes the next grapheme, `before` reading from it.
    fn add(&mut self, grapheme: Grapheme<'a>, before: Graphemes<'a>) {
        if self.count > 0 && grapheme.3 != self.space {
            self.end_run();
        }
        if self.count == 0 {
            self.start = before;
            self.space = grapheme.3;
        }
        self.count += 1;
        self.cells += grapheme.2;
    }

    /// Ends the run: a run of one or two spaces waits for the next word, and any other is placed.
    fn end_run(&mut self) {
        let run = std::mem::replace(&mut self.start, Graphemes::new(&[])).take(self.count);
        if self.space && self.count <= BREAK_SPACES {
            self.gap = run.collect();
        } else if self.count > 0 {
            self.place(run);
        }
        self.count = 0;
        self.cells = 0;
    }

    /// Puts the run's graphemes, its spaces before it first, or on a line of its own.
    fn place(&mut self, run: impl Iterator<Item = Grapheme<'a>>) {
        let lines = &mut self.lines;
        let gap_cells: usize = self.gap.iter().map(|grapheme| grapheme.2).sum();
        if lines.used + gap_cells + self.cells <= self.columns {
            lines.push_all(&self.gap);
        } else if self.cells <= self.room && lines.own {
            lines.next_line();
        } else if lines.used + gap_cells < self.columns {
            // A word wider than a line starts where it is, after its spaces.
            lines.push_all(&self.gap);
        } else if lines.own {
            lines.next_line();
        }
        self.gap.clear();
        for grapheme in run {
            // A lead that leaves no room for the grapheme keeps its line, so the value starts
            // under it whole rather than cut off at the pane's edge.
            let lead_only = !lines.own && lines.lines.is_empty() && grapheme.2 <= self.room;
            if lines.used + grapheme.2 > self.columns && (lines.own || lead_only) {
                lines.next_line();
            }
            lines.push(&grapheme);
        }
    }
}

/// `spans` wrapped between graphemes into lines of at most `columns` cells, each line after the
/// first after `indent`, their styles and every space kept, as a field wraps what is typed into it.
pub(crate) fn wrap_characters(
    indent: &str,
    spans: &[Span<'_>],
    columns: usize,
) -> Vec<Line<'static>> {
    let mut lines = Wrapped::new(Vec::new(), indent);
    for grapheme in spans
        .iter()
        .flat_map(|span| span.styled_graphemes(Style::default()))
    {
        let cells = usize::from(grapheme.symbol.cell_width());
        if lines.used + cells > columns && lines.own {
            lines.next_line();
        }
        lines.push(&(grapheme.symbol, grapheme.style, cells, false));
    }
    lines.finish()
}

/// The lines [`wrap_words`] and [`wrap_characters`] build.
struct Wrapped {
    lines: Vec<Line<'static>>,
    spans: Vec<Span<'static>>,
    indent: String,
    /// The cells the line being built takes.
    used: usize,
    /// Whether the line being built holds text after its lead or indent.
    own: bool,
}

impl Wrapped {
    fn new(lead: Vec<Span<'static>>, indent: &str) -> Self {
        let used = lead.iter().map(|span| width(&span.content)).sum();
        Self {
            lines: Vec::new(),
            spans: lead,
            indent: indent.to_owned(),
            used,
            own: false,
        }
    }

    fn push(&mut self, &(symbol, style, cells, _): &Grapheme<'_>) {
        match self.spans.last_mut() {
            Some(last) if self.own && last.style == style => last.content.to_mut().push_str(symbol),
            _ => self.spans.push(Span::styled(symbol.to_owned(), style)),
        }
        self.used += cells;
        self.own = true;
    }

    fn push_all(&mut self, graphemes: &[Grapheme<'_>]) {
        for grapheme in graphemes {
            self.push(grapheme);
        }
    }

    fn next_line(&mut self) {
        let spans = std::mem::replace(&mut self.spans, vec![Span::raw(self.indent.clone())]);
        self.lines.push(Line::from(spans));
        self.used = width(&self.indent);
        self.own = false;
    }

    fn finish(mut self) -> Vec<Line<'static>> {
        self.lines.push(Line::from(self.spans));
        self.lines
    }
}
