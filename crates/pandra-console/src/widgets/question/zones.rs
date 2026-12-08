//! The zones of a question pop-up, from the top: a fix's checklist and its rule, the header and
//! its rule, and the trail of the answered steps and the question asked now;
//! and which rows of each stay in sight when the pop-up cannot
//! hold them all.

use std::cell::Cell;
use std::ops::RangeInclusive;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::Context;
use crate::frame::rule;
use crate::style::Styles;
use crate::text;
use crate::widgets::viewport::{Keep, Viewport};

/// The columns of a row's mark, such as `→ `.
const MARK: usize = 2;

/// What a checklist's row is about, by its exact name, unescaped and uncut, which the framing of
/// the question asked is compared with and which is never drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Follow {
    /// An MCP server, which a question's part names.
    Server(String),
    /// A variable, which a question framed with no part names as its item.
    Variable(String),
    /// Nothing a question is about, such as an approval.
    Nothing,
}

/// The mark before a checklist's row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    /// The row being fixed, `→`.
    Current,
    /// A row fixed, `✓`.
    Done,
    /// A row not yet fixed, no mark.
    Waiting,
}

/// A row of a fix's checklist: the part a blocker is about and why it blocks, already escaped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChecklistRow {
    pub(crate) label: String,
    pub(crate) why: String,
    pub(crate) mark: Mark,
    pub(crate) follow: Follow,
}

/// The blockers a fix started from, each on a row of its own above its questions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Checklist {
    rows: Vec<ChecklistRow>,
}

impl Checklist {
    /// A checklist of `rows`, in their order.
    pub(crate) fn new(rows: Vec<ChecklistRow>) -> Self {
        Self { rows }
    }

    /// The rows being fixed, from the first to the last, by their places.
    fn current(&self) -> Option<RangeInclusive<usize>> {
        let first = self.rows.iter().position(|row| row.mark == Mark::Current)?;
        let last = self
            .rows
            .iter()
            .rposition(|row| row.mark == Mark::Current)?;
        Some(first..=last)
    }

    /// Marks every row `context` is about as being fixed: the server of its part, or without a
    /// part, the variable its item names; the rows it leaves wait again. A question about no row
    /// leaves the marks as they are, and a row fixed is never marked again.
    pub(super) fn follow(&mut self, context: &Context) {
        let about = match context {
            Context::Framed {
                part: Some(part), ..
            } => part.server.clone().map(Follow::Server),
            Context::Framed {
                part: None,
                item: Some(item),
            } => Some(Follow::Variable(item.key.clone())),
            Context::Framed { .. } | Context::Lines(_) => None,
        };
        let Some(about) = about else {
            return;
        };
        if !self
            .rows
            .iter()
            .any(|row| row.follow == about && row.mark != Mark::Done)
        {
            return;
        }
        for row in self.rows.iter_mut().filter(|row| row.mark != Mark::Done) {
            row.mark = if row.follow == about {
                Mark::Current
            } else {
                Mark::Waiting
            };
        }
    }

    /// Its rows within `width` columns: the mark, then the labels and the reasons in two columns,
    /// the reasons' column set by the rows that have one and at most half of what follows the
    /// mark, so a wide label leaves the reasons in sight; a label wider than its column is cut with
    /// `…` as a table's cell is, and a row wider than the width keeps its mark and its start, so
    /// that each takes one row.
    fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let column = self
            .rows
            .iter()
            .filter(|row| !row.why.is_empty())
            .map(|row| text::width(&row.label))
            .max()
            .unwrap_or_default()
            .min(width.saturating_sub(MARK) / 2);
        self.rows
            .iter()
            .map(|row| {
                let mark = match row.mark {
                    Mark::Current => "→ ",
                    Mark::Done => "✓ ",
                    Mark::Waiting => "  ",
                };
                let body = if row.why.is_empty() {
                    row.label.clone()
                } else {
                    let label = crate::list::cut(&row.label, column, crate::list::Cut::KeepStart);
                    let pad = " ".repeat(column.saturating_sub(text::width(&label)));
                    format!("{label}{pad}  {}", row.why)
                };
                // The start says which part the row is about, so a row too wide keeps it, even
                // a message that names a path.
                let room = width.saturating_sub(MARK);
                let body = if text::width(&body) <= room {
                    body
                } else {
                    format!("{}…", text::start_within(&body, room.saturating_sub(1)))
                };
                Line::from(format!("{mark}{body}"))
            })
            .collect()
    }

    /// How many rows it takes above the rest of a pop-up: one for each of its rows, and its rule.
    pub(crate) fn height(&self) -> usize {
        self.rows.len() + 1
    }

    /// Draws it at the top of `area`, the area inside a pop-up's border and padding, with a rule
    /// under it, and returns the area left under the rule. Its rows give way to the `keep` rows
    /// the rest of the pop-up needs, down to the row being fixed, as a question pop-up's do; the
    /// rows kept start at the row being fixed, or end at the last.
    pub(crate) fn draw_above(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        keep: usize,
        styles: &Styles,
    ) -> Rect {
        let height = usize::from(area.height);
        let room = height.saturating_sub(keep + 1);
        let floor = usize::from(self.current().is_some());
        let shown = self.rows.len().min(room.max(floor)).min(height);
        if shown == 0 {
            return area;
        }
        let first = self
            .current()
            .map_or(0, |current| *current.start())
            .min(self.rows.len() - shown);
        let lines: Vec<Line<'static>> = self
            .lines(usize::from(area.width))
            .into_iter()
            .skip(first)
            .take(shown)
            .collect();
        let rows = u16::try_from(shown).unwrap_or(u16::MAX);
        frame.render_widget(
            Paragraph::new(lines),
            Rect {
                height: rows,
                ..area
            },
        );
        if rows < area.height {
            rule(frame, area, area.y + rows, styles);
        }
        let taken = rows.saturating_add(1).min(area.height);
        Rect {
            y: area.y + taken,
            height: area.height - taken,
            ..area
        }
    }
}

/// The rows of the question asked now: the question after `◆`, then in its gutter what it shows,
/// what answers it, and a refusal, wrapped to the pop-up's width.
#[derive(Debug)]
pub(super) struct Step {
    /// The question.
    pub(super) question: Vec<Line<'static>>,
    /// The rows it shows, such as what a server would receive before `Allow it?`.
    pub(super) shown: Vec<Line<'static>>,
    /// What answers it: its field's rows, then a list's rows or the two choices of a yes or no
    /// question.
    pub(super) answers: Vec<Line<'static>>,
    /// Whether `answers` is a list, which Page Up and Page Down page.
    pub(super) list: bool,
    /// The rows of `answers` that never give way: the selected row, or the field's rows up to the
    /// cursor's.
    pub(super) focus: RangeInclusive<usize>,
    /// Which end of `focus` shows when it is taller than its room.
    pub(super) keep: Keep,
    /// The choice each row of `answers` belongs to.
    pub(super) owners: Vec<Option<usize>>,
    /// Why the text typed was refused, whose last row, which ends the reason, never gives way.
    pub(super) refusal: Vec<Line<'static>>,
    /// Where typing goes in its field: the row of `answers` and the column of that row.
    pub(super) cursor: Option<(usize, usize)>,
}

/// The rows of each zone of a question pop-up, wrapped to its width: the answered steps are
/// borrowed from the box, which keeps them wrapped.
#[derive(Debug)]
pub(super) struct Zones<'a> {
    /// The checklist's rows, and the places of the rows being fixed.
    pub(super) checklist: Vec<Line<'static>>,
    pub(super) current: Option<RangeInclusive<usize>>,
    /// The part's and the item's rows.
    pub(super) header: Vec<Line<'static>>,
    /// The rows of each answered step of the trail, the oldest first.
    pub(super) steps: Vec<&'a [Line<'static>]>,
    /// The question asked now; `None` between two questions.
    pub(super) asked: Option<Step>,
}

impl Zones<'_> {
    /// A checklist of `checklist`'s rows within `width` columns, with the zones of no question.
    pub(super) fn new(checklist: Option<&Checklist>, width: usize) -> Self {
        Self {
            checklist: checklist.map_or_else(Vec::new, |checklist| checklist.lines(width)),
            current: checklist.and_then(Checklist::current),
            header: Vec::new(),
            steps: Vec::new(),
            asked: None,
        }
    }
}

/// The terminal a question pop-up is drawn on, which the pop-up is laid out for from 24 rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Terminal {
    /// Fewer rows than the pop-up is laid out for, where only what answers the question stays.
    Small,
    /// The rows the pop-up is laid out for, or more.
    Tall,
}

/// How many rows of each zone fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Fit {
    checklist: usize,
    header: usize,
    /// The first answered step shown whole; those before it are folded into one row, or left
    /// out when `fold` is false.
    first: usize,
    fold: bool,
    /// The rows of the answered steps shown whole, from `first` on.
    steps: usize,
    question: usize,
    shown: usize,
    answers: usize,
    refusal: usize,
    end: usize,
}

impl Fit {
    /// The rows the zones take with their rules: a rule under the checklist and one under the
    /// header.
    pub(super) fn total(&self) -> usize {
        let one = |rows: usize| usize::from(rows > 0);
        self.checklist
            + one(self.checklist)
            + self.header
            + one(self.header)
            + usize::from(self.fold)
            + self.steps
            + self.question
            + self.shown
            + self.answers
            + self.refusal
            + self.end
    }
}

/// How many rows of each zone show in `rows` rows, the rows giving way in the spec's order: the
/// checklist down to its rows being fixed; the answered steps folded from the oldest, one more at
/// a time; the rows a question with a list shows down to one, the list down to its focus, the
/// rows a question without a list shows down to one, and a refusal down to its last row. When
/// that is still too tall, or on a [`Terminal::Small`], only the question's last rows, its focus,
/// a refusal's last row, and for a question without a list one row of what it shows stay.
pub(super) fn give_way(rows: usize, terminal: Terminal, zones: &Zones<'_>) -> Fit {
    let asked = zones.asked.as_ref();
    let list = asked.is_some_and(|step| step.list);
    let length = |pick: fn(&Step) -> usize| asked.map_or(0, pick);
    let mut shown = Fit {
        checklist: zones.checklist.len(),
        header: zones.header.len(),
        first: 0,
        fold: false,
        steps: zones.steps.iter().map(|rows| rows.len()).sum(),
        question: length(|step| step.question.len()),
        shown: length(|step| step.shown.len()),
        answers: length(|step| step.answers.len()),
        refusal: length(|step| step.refusal.len()),
        end: usize::from(asked.is_some()),
    };
    let over = |shown: &Fit| shown.total().saturating_sub(rows);
    // Each step takes what is still over from its zone, down to the rows it keeps.
    let cut = |rows: usize, floor: usize, over: usize| rows - over.min(rows.saturating_sub(floor));
    let fixed = zones
        .current
        .as_ref()
        .map_or(0, |current| current.end() + 1 - current.start());
    shown.checklist = cut(shown.checklist, fixed, over(&shown));
    while over(&shown) > 0 && shown.first < zones.steps.len() {
        shown.steps -= zones.steps[shown.first].len();
        shown.first += 1;
        shown.fold = true;
    }
    let focus = asked.map_or(0, |step| step.focus.end() + 1 - step.focus.start());
    // A list's rows stay before the rows its question shows, such as a refusal over `Cancel`
    // and `Remove it anyway`, so the choices stay in sight.
    if list {
        shown.shown = cut(shown.shown, 1, over(&shown));
    }
    shown.answers = cut(shown.answers, focus, over(&shown));
    shown.shown = cut(shown.shown, 1, over(&shown));
    shown.refusal = cut(shown.refusal, 1, over(&shown));
    if terminal == Terminal::Small || over(&shown) > 0 {
        let refusal = shown.refusal.min(1);
        let what = if list { 0 } else { shown.shown.min(1) };
        // The focus keeps the rows the refusal and what the question shows leave, so a field
        // taller than them keeps its end in sight.
        let answers = shown
            .answers
            .min(focus)
            .min(rows.saturating_sub(refusal + what));
        shown = Fit {
            checklist: 0,
            header: 0,
            first: zones.steps.len(),
            fold: false,
            steps: 0,
            question: 0,
            shown: what,
            answers,
            refusal,
            end: 0,
        };
        shown.question = length(|step| step.question.len()).min(rows.saturating_sub(shown.total()));
    }
    shown
}

/// The last `shown` of `lines`.
fn end(lines: Vec<Line<'static>>, shown: usize) -> impl Iterator<Item = Line<'static>> {
    let skip = lines.len() - shown;
    lines.into_iter().skip(skip)
}

/// What the last frame showed, for the keys that page and scroll.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Drawn {
    /// How many rows of the list, or of the rows a question without a list shows, were in sight.
    pub(super) page: usize,
    /// Whether some of the rows a question without a list shows were out of sight.
    pub(super) hidden: bool,
}

/// Draws `zones` inside `area`, the rows that do not fit giving way as [`give_way`] says, with
/// `terminal` saying whether it is smaller than the pop-up is laid out for: the folded steps' row from
/// `fold`, the rows a question without a list shows scrolled down `scroll` rows, which this clamps
/// to how far they scroll, and the answers following their focus in `viewport`; the terminal's
/// cursor stands on the field's cell while its row is in sight, and the frame hides it otherwise.
/// Returns the choice each row of `area` belongs to, and what it showed.
pub(super) fn draw(
    zones: Zones<'_>,
    (scroll, viewport, terminal): (&Cell<usize>, &Viewport, Terminal),
    fold: impl FnOnce(usize) -> Line<'static>,
    frame: &mut Frame<'_>,
    area: Rect,
    styles: &Styles,
) -> (Vec<Option<usize>>, Drawn) {
    let shown = give_way(usize::from(area.height), terminal, &zones);
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut rules = Vec::new();
    if shown.checklist > 0 {
        // The rows kept start at the first row being fixed, or end at the last.
        let first = zones
            .current
            .as_ref()
            .map_or(0, |current| *current.start())
            .min(zones.checklist.len() - shown.checklist);
        rows.extend(
            zones
                .checklist
                .into_iter()
                .skip(first)
                .take(shown.checklist),
        );
        rules.push(rows.len());
        rows.push(Line::default());
    }
    if shown.header > 0 {
        rows.extend(zones.header);
        rules.push(rows.len());
        rows.push(Line::default());
    }
    if shown.fold {
        rows.push(fold(shown.first));
    }
    for step in &zones.steps[shown.first..] {
        rows.extend(step.iter().cloned());
    }
    let mut owners = vec![None; rows.len()];
    let mut drawn = Drawn::default();
    if let Some(step) = zones.asked {
        rows.extend(end(step.question, shown.question));
        // What the question shows scrolls from its top.
        scroll.set(scroll.get().min(step.shown.len() - shown.shown));
        drawn.hidden = !step.list && shown.shown < step.shown.len();
        rows.extend(step.shown.into_iter().skip(scroll.get()).take(shown.shown));
        owners.resize(rows.len(), None);
        if shown.answers > 0 {
            let top = viewport.follow(step.answers.len(), shown.answers, step.focus, step.keep);
            // The terminal's cursor stands on the field's cell while its row is in sight, and
            // the frame hides it otherwise.
            if let Some((row, column)) = step.cursor
                && (top..top + shown.answers).contains(&row)
                && let (Ok(x), Ok(y)) =
                    (u16::try_from(column), u16::try_from(rows.len() + row - top))
                && x < area.width
                && y < area.height
            {
                frame.set_cursor_position((area.x + x, area.y + y));
            }
            rows.extend(step.answers.into_iter().skip(top).take(shown.answers));
            owners.extend(step.owners.into_iter().skip(top).take(shown.answers));
        }
        rows.extend(end(step.refusal, shown.refusal));
        if shown.end > 0 {
            rows.push(Line::styled(super::trail::END, styles.gutter));
        }
        drawn.page = if step.list {
            shown.answers
        } else {
            shown.shown
        };
    }
    owners.resize(usize::from(area.height), None);
    frame.render_widget(Paragraph::new(rows), area);
    for at in rules {
        if let Ok(at) = u16::try_from(at)
            && at < area.height
        {
            rule(frame, area, area.y + at, styles);
        }
    }
    (owners, drawn)
}
