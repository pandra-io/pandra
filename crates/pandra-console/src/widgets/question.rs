//! An operation's question in the console: a list, a text field, a hidden field, or a yes or no
//! question with its two choices, in the zones of its pop-up: a fix's checklist,
//! the header of the part and the item asked about, then a trail of steps: each answered question
//! about the part marked `◇` with its answer, then the question asked now marked `◆` with what
//! answers it in its gutter.
//!
//! The keys are in the footer and leave with the question; they are those of the command line's
//! questions on a terminal. A question the operation framed is drawn from its
//! framing: the part and the item in the header, and the question alone; one without a framing
//! shows its message's lines in its step. No question starts with `?` and no row with `>`: the
//! selected row has the bar of a panel's selected row.

pub(crate) mod pair;
#[cfg(test)]
mod tests;
mod trail;
pub(crate) mod zones;

use std::cell::{Cell, Ref, RefCell};
use std::sync::Arc;

use pandra_ops::{
    AllowanceView, Answer, ConfirmDefault, Framing, ItemFraming, ItemKind, PartFraming, Question,
    SecretAnswer, Selection,
};
use pandra_secrets::SecretValue;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use self::pair::{Labels, Pair};
use self::trail::{GUTTER, MARK};
use self::zones::{Checklist, Drawn, Step, Terminal, Zones};
use crate::frame::Placement;
use crate::list::Cut;
use crate::mouse::Click;
use crate::prompt_state::{HIDDEN_MASK, ListPromptState};
use crate::screen::KeyHint;
use crate::style::Styles;
use crate::text::{self, cell};
use crate::widgets::typed::{Edit, FieldRow, Shown, Typed};
use crate::widgets::viewport::{Keep, Viewport};

/// A question as the operation asked it.
#[derive(Debug, Clone)]
pub(crate) enum Asked {
    /// A question of [`Prompter::ask`](pandra_ops::Prompter::ask).
    Question(Question),
    /// A hidden value, with its message.
    Secret(String),
}

impl Asked {
    /// What it asks, as the operation wrote it.
    pub(crate) fn message(&self) -> &str {
        match self {
            Asked::Question(
                Question::Confirm { message, .. }
                | Question::Text { message, .. }
                | Question::Select { message, .. },
            )
            | Asked::Secret(message) => message,
        }
    }
}

/// The answer to an [`Asked`].
#[derive(Debug)]
pub(crate) enum Reply {
    Answer(Answer),
    Secret(SecretAnswer),
}

/// What Escape does at a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Escape {
    /// It goes back to the question before, in a sequence.
    GoesBack,
    /// It cancels, at a question asked on its own.
    Cancels,
}

/// What a question's lines go under.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Context {
    /// The part and the item the operation's framing names.
    Framed {
        part: Option<Arc<PartFraming>>,
        item: Option<ItemFraming>,
    },
    /// The lines the message starts with, before its question.
    Lines(Vec<String>),
}

/// A question that was answered, as one line under its heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Answered {
    context: Context,
    question: String,
    answer: String,
}

/// The heading lines and the question of `message`: the question is its last line.
fn split(message: &str) -> (Vec<String>, String) {
    let mut lines: Vec<String> = message.lines().map(str::to_owned).collect();
    let question = lines.pop().unwrap_or_default();
    (lines, question)
}

/// Whether a typed field needs an answer, which its question's row says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Need {
    /// The field refuses an empty answer.
    Required,
    /// The field may be left empty, which `placeholder` says what it means while it is.
    Optional { placeholder: String },
}

/// A question being answered.
#[derive(Debug)]
pub(crate) struct QuestionView {
    asked: Asked,
    /// For a text or hidden field, whether it needs an answer.
    need: Option<Need>,
    context: Context,
    question: String,
    /// What a server would receive, which `Allow it?` asks about.
    allowance: Option<AllowanceView>,
    /// For a yes or no question, its choices.
    pair: Option<Pair>,
    escape: Escape,
    /// For a list question, its selection, cursor, checked rows, and narrowed row indices.
    list: Option<ListPromptState>,
    /// The text typed: an answer, a hidden value, or what narrows a list.
    typed: Typed,
    /// Why the text typed was refused.
    refused: Option<String>,
    /// The words that narrow a list that typing does not narrow, after `/`, as a panel's filter;
    /// `None` without one.
    filter: Option<Typed>,
    /// Whether the filter is being typed.
    filtering: bool,
    /// How many rows of its list the last frame showed, which Page Up and Page Down move the cursor
    /// by.
    page: usize,
}

/// The arrows in a list question.
const MOVE: KeyHint = KeyHint::new(
    "↑↓",
    "move",
    "Move",
    "Moves to the previous or next choice.",
);

/// Enter in a list question of one choice.
const CHOOSE: KeyHint = KeyHint::new("enter", "choose", "Choose", "Chooses the selected choice.");

/// `q` in a list question.
const QUIT: KeyHint = KeyHint::new(
    "q",
    "cancel",
    "Cancel",
    "Cancels the question, and the change that asks it.",
);

/// Escape at a question that cancels it.
const CANCEL: KeyHint = KeyHint::new(
    "esc",
    "cancel",
    "Cancel",
    "Cancels the question, and the change that asks it.",
);

/// The start of a text field's row, which marks where typing goes.
const FIELD: &str = "› ";

/// Page Up and Page Down at a list.
const PAGE: KeyHint = KeyHint::new(
    "pgup/pgdn",
    "page",
    "Page the list",
    "Moves the selection a page of the rows in sight.",
);

/// Page Up and Page Down at a question without a list whose rows do not all fit.
const SCROLL: KeyHint = KeyHint::new(
    "pgup/pgdn",
    "scroll",
    "Scroll",
    "Scrolls what the question shows a page.",
);

/// A question's own lines, before they wrap, without the gutter they stand in.
struct Own {
    /// The question being asked.
    question: String,
    /// Whether its field needs an answer, after it.
    mark: Option<&'static str>,
    /// The field typing goes in, laid out before `answers`: a text or hidden field, or the words
    /// that narrow a list.
    field: Option<FieldRow>,
    /// What answers it, after the field.
    answers: Vec<Line<'static>>,
    /// Which of `answers` must stay in sight: the cursor's row of a list, otherwise the last, the
    /// two choices.
    focus: usize,
    /// Why the text typed was refused, under the field, a line for each of its lines.
    refusal: Vec<Line<'static>>,
    /// The line of `answers` each choice a list shows starts at, with its place among them.
    starts: Vec<(usize, usize)>,
}

/// The number `1` to `9` that `code` chooses in a numbered list; `None` for any other key.
pub(crate) fn number_key(code: KeyCode) -> Option<usize> {
    match code {
        KeyCode::Char(digit @ '1'..='9') => digit
            .to_digit(10)
            .and_then(|digit| usize::try_from(digit).ok()),
        _ => None,
    }
}

impl QuestionView {
    /// A view of `asked`, at which Escape does what `escape` says.
    pub(crate) fn new(asked: Asked, escape: Escape) -> Self {
        let (heading, question) = split(asked.message());
        // The field starts with its current value, or its default, as text to edit.
        let initial = match &asked {
            Asked::Question(Question::Text {
                initial, default, ..
            }) => match default {
                Some(default) if initial.is_empty() => default.as_str(),
                _ => initial.as_str(),
            },
            _ => "",
        };
        let mut list = None;
        let mut pair = None;
        match &asked {
            Asked::Question(Question::Select {
                choices,
                selection,
                checked: start,
                kept,
                ..
            }) => {
                list = Some(ListPromptState::new(choices, *selection, start, *kept));
            }
            Asked::Question(Question::Confirm { default, .. }) => {
                pair = Some(Pair::new(Labels::YesNo, *default));
            }
            Asked::Question(Question::Text { .. }) | Asked::Secret(_) => {}
        }
        let need = match &asked {
            Asked::Question(Question::Text { default, check, .. }) => {
                Some(if default.is_some() || check.check("").is_err() {
                    Need::Required
                } else {
                    Need::Optional {
                        placeholder: "unset".to_owned(),
                    }
                })
            }
            Asked::Secret(_) => Some(Need::Required),
            Asked::Question(Question::Select { .. } | Question::Confirm { .. }) => None,
        };
        let typed = Typed::new(initial);
        Self {
            asked,
            need,
            context: Context::Lines(heading),
            question,
            allowance: None,
            pair,
            escape,
            list,
            typed,
            refused: None,
            filter: None,
            filtering: false,
            page: 0,
        }
    }

    /// The view with `need` in place of the need it derived from its question, when it is `Some`.
    pub(crate) fn with_need(mut self, need: Option<Need>) -> Self {
        self.need = need.or(self.need.take());
        self
    }

    /// The view drawn from `framing`, when the operation gave one, instead of its message.
    pub(crate) fn framed(mut self, framing: Option<Framing>) -> Self {
        if let Some(Framing {
            part,
            item,
            question,
            allowance,
            refused,
            placeholder,
        }) = framing
        {
            self.context = Context::Framed { part, item };
            if let (Some(placeholder), Some(Need::Optional { .. })) = (placeholder, &self.need) {
                self.need = Some(Need::Optional { placeholder });
            }
            self.question = question;
            self.refused = refused;
            // `Allow it?` is answered with the action it asks about, and since it grants a server
            // the values shown, `Don't allow` is selected at first, whatever the command line's
            // default.
            if allowance.is_some() {
                self.pair = self
                    .pair
                    .map(|_| Pair::new(Labels::Allow, ConfirmDefault::No));
            }
            self.allowance = allowance;
        }
        self
    }

    /// The words a list's filter keeps rows by while they are typed, with their cursor, which the
    /// bottom line shows in place of the keys.
    pub(crate) fn filter(&self) -> Option<&Typed> {
        self.filter.as_ref().filter(|_| self.filtering)
    }

    /// The words of a list's filter that Enter kept, which the bottom line starts with, as a
    /// panel's kept filter, until Escape clears them.
    pub(crate) fn kept_filter(&self) -> Option<&str> {
        self.filter
            .as_ref()
            .map(Typed::text)
            .filter(|_| !self.filtering)
    }

    /// The keys of the question, which the footer shows while it is open; Escape is left out
    /// while a kept filter takes it.
    pub(crate) fn keys(&self) -> Vec<KeyHint> {
        let mut keys = self.own_keys();
        if self.kept_filter().is_some() {
            keys.retain(|hint| hint.key != "esc");
        }
        keys
    }

    fn own_keys(&self) -> Vec<KeyHint> {
        let escape = match self.escape {
            Escape::GoesBack => KeyHint::new(
                "esc",
                "back",
                "Go back",
                "Goes back to the question before, keeping its answer.",
            ),
            Escape::Cancels => CANCEL,
        };
        if self.filtering {
            return crate::list::FILTER_KEYS.to_vec();
        }
        match &self.asked {
            Asked::Question(Question::Confirm { .. }) => vec![
                pair::KEYS[0],
                pair::KEYS[1],
                KeyHint::new(
                    "ctrl+c",
                    "cancel",
                    "Cancel",
                    "Cancels the question, and the change that asks it.",
                ),
            ],
            Asked::Question(Question::Select { selection, .. }) => match selection {
                Selection::One => vec![MOVE, PAGE, CHOOSE, escape, QUIT],
                Selection::Narrowed => vec![
                    KeyHint::new(
                        "type",
                        "narrow",
                        "Narrow the list",
                        "Keeps the choices that hold every word typed.",
                    ),
                    MOVE,
                    PAGE,
                    CHOOSE,
                    escape,
                ],
                Selection::Many => vec![
                    MOVE,
                    PAGE,
                    KeyHint::new(
                        "space",
                        "toggle",
                        "Toggle the choice",
                        "Checks or unchecks the selected choice.",
                    ),
                    KeyHint::new(
                        "enter",
                        "confirm",
                        "Confirm",
                        "Answers with the checked choices.",
                    ),
                    QUIT,
                ],
            },
            Asked::Question(Question::Text { .. }) | Asked::Secret(_) => {
                vec![
                    KeyHint::new("enter", "answer", "Answer", "Answers with what is typed."),
                    KeyHint::new(
                        "ctrl+u",
                        "clear",
                        "Clear the field",
                        "Clears what is typed.",
                    ),
                    escape,
                ]
            }
        }
    }

    /// Takes a key; returns the answer once the question is answered, cancelled, or left.
    pub(crate) fn handle(&mut self, key: KeyEvent) -> Option<Reply> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if control && matches!(key.code, KeyCode::Char('c' | 'd')) {
            return Some(self.cancelled());
        }
        // A list's filter is cleared before Escape goes back.
        if key.code == KeyCode::Esc && self.filter.is_some() {
            // The row the filter selected stays selected.
            self.filter = None;
            self.filtering = false;
            if let Some(list) = &mut self.list {
                list.clear_filter_keeping_selection();
            }
            return None;
        }
        if key.code == KeyCode::Esc {
            return Some(match self.escape {
                Escape::GoesBack => self.back(),
                Escape::Cancels => self.cancelled(),
            });
        }
        match &self.asked {
            Asked::Question(Question::Confirm { .. }) => {
                let yes = self.pair.as_mut()?.handle(key)?;
                Some(Reply::Answer(if yes { Answer::Yes } else { Answer::No }))
            }
            Asked::Question(Question::Select { selection, .. }) => {
                let selection = *selection;
                self.handle_list(key, selection)
            }
            Asked::Question(Question::Text { .. }) | Asked::Secret(_) => self.handle_text(key),
        }
    }

    /// Whether it is a list of rows to choose from.
    pub(crate) fn is_list(&self) -> bool {
        matches!(self.asked, Asked::Question(Question::Select { .. }))
    }

    /// Takes text the user pasted into a field, or into a list that typing narrows.
    pub(crate) fn paste(&mut self, text: &str) {
        let takes = matches!(
            &self.asked,
            Asked::Question(
                Question::Text { .. }
                    | Question::Select {
                        selection: Selection::Narrowed,
                        ..
                    }
            ) | Asked::Secret(_)
        );
        if self.filtering {
            if let Some(filter) = &mut self.filter
                && filter.paste(text) == Edit::Changed
            {
                self.apply_filter();
            }
        } else if takes {
            self.typed.paste(text);
            self.refused = None;
            if let Some(list) = &mut self.list {
                list.narrow(self.typed.text());
            }
        }
    }

    /// The question as one line under its heading, once `reply` answered it; `None` for an
    /// answer that leaves it, such as a cancel.
    pub(crate) fn answered(&self, reply: &Reply) -> Option<Answered> {
        let answer = match (reply, &self.asked) {
            (Reply::Answer(Answer::Yes), _) => "Yes".to_owned(),
            (Reply::Answer(Answer::No), _) => "No".to_owned(),
            (Reply::Answer(Answer::Text(text)), _) => cell(text),
            (
                Reply::Answer(Answer::Selected(rows)),
                Asked::Question(Question::Select { choices, .. }),
            ) => rows
                .iter()
                .filter_map(|&row| choices.get(row))
                .map(|choice| row_cells(&choice.cells, &[]).join("  "))
                .collect::<Vec<_>>()
                .join(", "),
            (Reply::Secret(SecretAnswer::Value(_)), _) => HIDDEN_MASK.to_owned(),
            _ => return None,
        };
        Some(Answered {
            context: self.context.clone(),
            question: self.question.clone(),
            answer,
        })
    }

    /// The question's own lines within `width` columns, without the gutter: the question, and
    /// what answers it: a list's rows, each after the column that marks the selected one `›` and,
    /// unless typing narrows the list, its number, after the words that narrow it; the field,
    /// after `›`; or the two choices.
    fn lines(&self, width: usize, styles: &Styles) -> Own {
        let mut question = self.question.clone();
        let mut field = None;
        let (lines, focus, starts) = match &self.asked {
            Asked::Question(Question::Confirm { .. }) => (
                self.pair.iter().map(|pair| pair.line(styles)).collect(),
                None,
                Vec::new(),
            ),
            Asked::Question(Question::Text { .. }) | Asked::Secret(_) => {
                let shown = if matches!(self.asked, Asked::Secret(_)) {
                    question.push_str(" (hidden)");
                    Shown::Masked
                } else {
                    Shown::Escaped
                };
                let mut row = self.typed.row(Span::raw(FIELD), shown, styles.answer);
                if let Some(Need::Optional { placeholder }) = &self.need {
                    row.placeholder = Some(Span::styled(cell(placeholder), styles.secondary));
                }
                field = Some(row);
                (Vec::new(), None, Vec::new())
            }
            Asked::Question(Question::Select {
                header,
                choices,
                selection,
                ..
            }) => {
                if *selection == Selection::Narrowed {
                    field = Some(self.typed.row(
                        Span::styled("/ ", styles.secondary),
                        Shown::Escaped,
                        Style::new(),
                    ));
                }
                self.list_lines(header, choices, *selection, width, styles)
            }
        };
        Own {
            question,
            mark: self.need.as_ref().map(|need| match need {
                Need::Required => "required",
                Need::Optional { .. } => "optional",
            }),
            field,
            focus: focus.unwrap_or(lines.len().saturating_sub(1)),
            answers: lines,
            starts,
            refusal: self.refused.as_deref().map_or_else(Vec::new, |reason| {
                reason
                    .lines()
                    .map(|line| Line::styled(line.to_owned(), styles.problem))
                    .collect()
            }),
        }
    }

    fn list_lines(
        &self,
        header: &[String],
        choices: &[pandra_ops::Choice],
        selection: Selection,
        width: usize,
        styles: &Styles,
    ) -> (Vec<Line<'static>>, Option<usize>, Vec<(usize, usize)>) {
        let mut lines = Vec::new();
        let mut focus = None;
        let mut starts = Vec::new();
        let list = self
            .list
            .as_ref()
            .expect("list state for a select question");
        let kept = list.rows();
        // A list that typing narrows has no numbers, since a digit typed narrows it.
        let digits = if selection == Selection::Narrowed {
            0
        } else {
            kept.len().max(1).to_string().len()
        };
        let number = |index: usize| {
            if digits == 0 {
                String::new()
            } else {
                format!("{:>digits$}. ", index + 1)
            }
        };
        // The selected row's mark, the number, and a box.
        let boxed = if selection == Selection::Many { 4 } else { 0 };
        let lead = 2 + number(0).len() + boxed;
        let widths = column_widths(header, choices, width.saturating_sub(lead));
        if !header.is_empty() {
            lines.push(Line::styled(
                format!(
                    "{}{}",
                    " ".repeat(lead),
                    row_cells(header, &widths).join("  ")
                ),
                styles.heading,
            ));
        }
        for (index, &row) in kept.iter().enumerate() {
            let selected = index == list.cursor();
            let mark = if selected { "› " } else { "  " };
            let checked = match selection {
                Selection::Many if list.is_checked(row) => "[x] ",
                Selection::Many => "[ ] ",
                Selection::One | Selection::Narrowed => "",
            };
            let mut spans = vec![Span::raw(format!("{mark}{}{checked}", number(index)))];
            spans.extend(row_text(&choices[row].cells, &widths, styles));
            let line = Line::from(spans);
            if selected {
                focus = Some(lines.len());
            }
            starts.push((lines.len(), index));
            // The selected row has the bar of a panel's selected row, its indent included.
            lines.push(if selected {
                line.style(styles.selected)
            } else {
                line
            });
        }
        if starts.is_empty() && self.filter.is_some() {
            lines.push(Line::styled(
                crate::list::NO_MATCHES.to_owned(),
                styles.secondary,
            ));
        }
        (lines, focus, starts)
    }

    /// Updates the list's visible rows for the active `/` filter, keeping the rows its question
    /// marks.
    fn apply_filter(&mut self) {
        let Some(list) = &mut self.list else {
            return;
        };
        let query = self.filter.as_ref().map_or("", Typed::text);
        list.narrow(query);
    }

    fn handle_list(&mut self, key: KeyEvent, selection: Selection) -> Option<Reply> {
        let narrowed = selection == Selection::Narrowed;
        if self.filtering {
            match key.code {
                KeyCode::Enter => {
                    self.filtering = false;
                    // Nothing typed keeps no filter, so the next Escape goes back.
                    self.filter = self.filter.take().filter(|filter| !filter.is_empty());
                    self.apply_filter();
                }
                _ => {
                    if self.filter.get_or_insert_default().edit(key) == Edit::Changed {
                        self.apply_filter();
                    }
                }
            }
            return None;
        }
        let list = self.list.as_mut()?;
        // A digit chooses the row of its number among those shown, as Enter on it does, or checks
        // it in a list of several choices, as Space does; in a list that typing narrows it is
        // text.
        if let Some(number) = number_key(key.code)
            && !narrowed
        {
            let &row = list.rows().get(number - 1)?;
            if selection != Selection::Many {
                return Some(Reply::Answer(Answer::Selected(vec![row])));
            }
            list.toggle_at(number - 1);
            return None;
        }
        match key.code {
            KeyCode::Char('/') if !narrowed => {
                self.filtering = true;
                self.filter.get_or_insert_default();
            }
            KeyCode::Up => list.move_up(1),
            KeyCode::PageUp => list.move_up(self.page.max(1)),
            KeyCode::PageDown => list.move_down(self.page.max(1)),
            KeyCode::Char('k') if !narrowed => list.move_up(1),
            KeyCode::Down => list.move_down(1),
            KeyCode::Char('j') if !narrowed => list.move_down(1),
            KeyCode::Char('q') if !narrowed => return Some(self.cancelled()),
            KeyCode::Char(' ') if selection == Selection::Many => list.toggle_current(),
            KeyCode::Enter => {
                let rows = if selection == Selection::Many {
                    list.selected_many()
                } else {
                    vec![list.selected_row()?]
                };
                return Some(Reply::Answer(Answer::Selected(rows)));
            }
            // The other keys edit the words of a list that typing narrows, and move in them
            // without moving the selection.
            _ if narrowed && self.typed.edit(key) == Edit::Changed => {
                list.narrow(self.typed.text());
            }
            _ => {}
        }
        None
    }

    fn handle_text(&mut self, key: KeyEvent) -> Option<Reply> {
        if key.code == KeyCode::Enter {
            return self.submit();
        }
        // A reason about text that is gone would mislead.
        if self.typed.edit(key) == Edit::Changed {
            self.refused = None;
        }
        None
    }

    /// The answer of a field on Enter, unless the question's check refuses it.
    fn submit(&mut self) -> Option<Reply> {
        match &self.asked {
            Asked::Secret(_) => {
                let value = self.typed.take();
                Some(Reply::Secret(SecretAnswer::Value(SecretValue::new(value))))
            }
            Asked::Question(Question::Text { default, check, .. }) => {
                // An empty field would read as the default the user deleted.
                if default.is_some() && self.typed.is_empty() {
                    self.refused = Some("Type a value".to_owned());
                    return None;
                }
                let text = self.typed.text().to_owned();
                match check.check(&text) {
                    Ok(()) => Some(Reply::Answer(Answer::Text(text))),
                    Err(reason) => {
                        self.refused = Some(reason);
                        None
                    }
                }
            }
            Asked::Question(_) => None,
        }
    }

    fn cancelled(&self) -> Reply {
        match self.asked {
            Asked::Question(_) => Reply::Answer(Answer::Cancelled),
            Asked::Secret(_) => Reply::Secret(SecretAnswer::Cancelled),
        }
    }

    fn back(&self) -> Reply {
        match self.asked {
            Asked::Question(_) => Reply::Answer(Answer::Back),
            Asked::Secret(_) => Reply::Secret(SecretAnswer::Back),
        }
    }
}

/// The width of each column of a list's `header` and `choices` that have more than one cell, in
/// `room` columns: each column's widest escaped cell, narrowed as a table's columns are when the
/// rows are wider than `room`, so that the cells after a column start at one column.
fn column_widths(header: &[String], choices: &[pandra_ops::Choice], room: usize) -> Vec<usize> {
    let mut wanted: Vec<usize> = Vec::new();
    let rows = std::iter::once(header).chain(choices.iter().map(|choice| choice.cells.as_slice()));
    for cells in rows.filter(|cells| cells.len() > 1) {
        if wanted.len() < cells.len() {
            wanted.resize(cells.len(), 0);
        }
        for (width, text) in wanted.iter_mut().zip(cells) {
            *width = (*width).max(text::width(&cell(text)));
        }
    }
    let spacing = 2 * wanted.len().saturating_sub(1);
    crate::list::narrowed(&wanted, room.saturating_sub(spacing))
}

/// A row's cells as a picker draws them: its first, the item's name, in the terminal's own
/// color, and the cells after it dim, such as a target's harness or a secret's store, as a
/// panel's columns after its item's name, apart by two spaces.
fn row_text(cells: &[String], widths: &[usize], styles: &Styles) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (column, text) in row_cells(cells, widths).into_iter().enumerate() {
        if column == 0 {
            spans.push(Span::raw(text));
        } else {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(text, styles.secondary));
        }
    }
    spans
}

/// A row's cells, each escaped and, in a row of several cells, cut to its column's width in
/// `widths` as a table's cell is and padded to it but the last; a row of one cell is kept whole,
/// to wrap.
fn row_cells(cells: &[String], widths: &[usize]) -> Vec<String> {
    let last = cells.len().saturating_sub(1);
    cells
        .iter()
        .enumerate()
        .map(|(column, text)| {
            let text = cell(text);
            match widths.get(column) {
                Some(&width) if last > 0 => {
                    // A part's name keeps its start, as in its panel.
                    let text = crate::list::cut(&text, width, Cut::KeepStart);
                    let pad = if column < last {
                        width.saturating_sub(text::width(&text))
                    } else {
                        0
                    };
                    format!("{text}{}", " ".repeat(pad))
                }
                _ => text,
            }
        })
        .collect()
}

/// The lines of what a server would receive within `width`: the heading in bold, the server's
/// rows, then the sentence on the server the configuration replaces.
pub(crate) fn allowance_lines(
    view: &AllowanceView,
    width: usize,
    styles: &Styles,
) -> Vec<Line<'static>> {
    let heading = view.heading();
    let rows = view.rows.shown();
    let mut lines = text::wrap_words(
        Vec::new(),
        "",
        &[Span::styled(heading, styles.heading)],
        width,
    );
    let label = |row: &pandra_ops::Row| row.label.text().trim_end_matches(':');
    let column = rows
        .iter()
        .map(|row| text::width(label(row)))
        .max()
        .unwrap_or_default();
    let indent = " ".repeat(2 + column + 2);
    for row in &rows {
        for (index, item) in row.items.iter().enumerate() {
            let lead = if index == 0 {
                format!("  {:<column$}  ", label(row))
            } else {
                indent.clone()
            };
            lines.extend(text::wrap_words(
                vec![Span::raw(lead)],
                &indent,
                &[Span::raw(item.clone())],
                width,
            ));
        }
    }
    if let Some(note) = view.replacement() {
        lines.extend(text::wrap_words(
            vec![Span::raw("  ")],
            "  ",
            &[Span::raw(note)],
            width,
        ));
    }
    lines
}

/// The fewest cells a question's wrapped line keeps for its text beside its indent and marks: on
/// a screen that leaves less, the line goes on from the box's edge, so the text is not read a few
/// characters a line.
const VALUE_ROOM: usize = 20;

/// The mark of a list's selected row and of a field, after the indent.
const SELECTED: &str = "› ";

/// The marks a line of the box starts with, after its indent, the selected row's mark, and a
/// row's number, which its later lines go under.
const MARKS: [&str; 2] = ["[x] ", "[ ] "];

/// `line` wrapped between words into lines of at most `width` columns, its styles kept, each
/// later line under the line's own text: after its indent and the marks it starts with, such as
/// the selected row's mark, a row's number, and a choice's box, unless that leaves fewer than
/// [`VALUE_ROOM`] columns, when they start at the box's edge. A word wider than the room is cut
/// between graphemes. A field is laid out by [`FieldRow::rows`] instead, between characters.
fn wrap(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    let columns: usize = line
        .spans
        .iter()
        .map(|span| text::width(&span.content))
        .sum();
    if width == 0 || columns <= width {
        return vec![line];
    }
    let style = line.style;
    let whole: String = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    let spaces = |at: usize| whole[at..].len() - whole[at..].trim_start_matches(' ').len();
    let mut lead = spaces(0);
    if whole[lead..].starts_with(SELECTED) {
        lead += SELECTED.len();
        lead += spaces(lead);
    }
    let digits = whole[lead..].bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && whole[lead + digits..].starts_with(". ") {
        lead += digits + 2;
    }
    for mark in MARKS {
        if whole[lead..].starts_with(mark) {
            lead += mark.len();
        }
    }
    // A lead that leaves too little room, such as a choice's own spaces, would put each cell on a
    // line of its own.
    if text::width(&whole[..lead]) + VALUE_ROOM > width {
        lead = 0;
    }
    let (lead_spans, rest) = split_spans(line.spans, lead);
    let indent = " ".repeat(text::width(&whole[..lead]));
    text::wrap_words(lead_spans, &indent, &rest, width)
        .into_iter()
        .map(|line| line.style(style))
        .collect()
}

/// `spans` split at byte `at` of the text they hold together, their styles kept.
fn split_spans(spans: Vec<Span<'static>>, at: usize) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut seen = 0;
    for span in spans {
        let length = span.content.len();
        if seen + length <= at {
            before.push(span);
        } else if seen >= at {
            after.push(span);
        } else {
            let (head, tail) = span.content.split_at(at - seen);
            before.push(Span::styled(head.to_owned(), span.style));
            after.push(Span::styled(tail.to_owned(), span.style));
        }
        seen += length;
    }
    (before, after)
}

/// The rows of an answered step, wrapped at one width: as it reads in the trail of its own item,
/// and, for a step about an item, with the item's name before the question, as it reads while
/// another item is asked.
#[derive(Debug)]
struct StepRows {
    plain: Vec<Line<'static>>,
    named: Option<Vec<Line<'static>>>,
}

/// The fewest rows of a terminal the question pop-up is laid out for; below it, the pop-up keeps
/// only the question and what answers it.
const SMALL_ROWS: u16 = 24;

/// The part `context` is about.
fn part_of(context: &Context) -> Option<&Arc<PartFraming>> {
    match context {
        Context::Framed { part, .. } => part.as_ref(),
        Context::Lines(_) => None,
    }
}

/// What a trail holds the steps about: the part of `context`, and for a question about no part,
/// whether it is about a variable, since the variables' questions are a part of their own, apart
/// from the target's that follow them.
fn trail_of(context: &Context) -> (Option<&Arc<PartFraming>>, bool) {
    let part = part_of(context);
    let variable = part.is_none()
        && trail::item_of(context).is_some_and(|item| item.kind == ItemKind::Variable);
    (part, variable)
}

/// The questions of a sequence in the zones of its pop-up: a fix's checklist, the header of what
/// they are about, and the trail of the answered steps about the part asked now and the question
/// being answered.
#[derive(Debug, Default)]
pub(crate) struct QuestionBox {
    answered: Vec<Answered>,
    current: Option<QuestionView>,
    /// The context of the question asked last, whose header and trail stand between two
    /// questions, and which holds the box open until it is cleared.
    last: Option<Context>,
    /// The blockers of the fix that asks, on top.
    checklist: Option<Checklist>,
    /// How many rows the rows a question without a list shows are scrolled down from their top,
    /// at most as far as the last frame clamped it to.
    scroll: Cell<usize>,
    /// Where a list's rows follow the selected one.
    viewport: Viewport,
    /// Where the pop-up of its sequence stands.
    placement: Placement,
    /// The title of the pop-up whose picker opened the form it asks, which its `For` row names.
    opener: Option<String>,
    /// Where the last frame drew it and the choice each of its rows belongs to, for a press of
    /// the mouse.
    drawn: RefCell<(Rect, Vec<Option<usize>>)>,
    /// What the last frame showed of the list or of the rows the question shows.
    shown: Cell<Drawn>,
    /// Each answered step's rows, wrapped at the width of the last frame, which a frame extends
    /// by the steps answered since.
    steps: RefCell<Option<(usize, Vec<StepRows>)>>,
}

impl QuestionBox {
    /// Names `opener`, the title of the pop-up whose picker opened the form it asks, in a `For`
    /// row above the header; `None` for a form no picker opened.
    pub(crate) fn set_opener(&mut self, opener: Option<String>) {
        self.opener = opener;
    }

    /// Shows `checklist` above the questions, its mark following the question asked.
    pub(crate) fn set_checklist(&mut self, checklist: Option<Checklist>) {
        self.checklist = checklist;
    }

    /// Whether it shows a fix's checklist.
    pub(crate) fn has_checklist(&self) -> bool {
        self.checklist.is_some()
    }

    /// Where the pop-up of its sequence stands, which the sequence keeps until it is cleared.
    pub(crate) fn placement(&self) -> &Placement {
        &self.placement
    }

    /// A box that shows `answered` in its trail before the question it is given to ask.
    pub(crate) fn after(answered: Vec<Answered>) -> Self {
        Self {
            answered,
            ..Self::default()
        }
    }

    /// Whether it shows anything.
    pub(crate) fn is_open(&self) -> bool {
        self.current.is_some() || !self.answered.is_empty() || self.last.is_some()
    }

    /// The question being answered.
    pub(crate) fn current(&self) -> Option<&QuestionView> {
        self.current.as_ref()
    }

    /// The keys of the question being answered; at the first question of a sequence, which has
    /// none answered before it, Escape cancels, as the operation reads it there.
    pub(crate) fn keys(&self) -> Vec<KeyHint> {
        let mut keys = self.current.as_ref().map_or_default(QuestionView::keys);
        if self.answered.is_empty() {
            for hint in &mut keys {
                if hint.key == "esc" && hint.label == "back" {
                    *hint = CANCEL;
                }
            }
        }
        if self.shown.get().hidden {
            keys.push(SCROLL);
        }
        keys
    }

    /// Shows `view` as the question being answered, the checklist's marks moving to the rows it
    /// is about.
    pub(crate) fn ask(&mut self, view: QuestionView) {
        if let Some(checklist) = &mut self.checklist {
            checklist.follow(&view.context);
        }
        self.last = Some(view.context.clone());
        self.current = Some(view);
        self.scroll.set(0);
        self.shown.set(Drawn::default());
        self.viewport.reset();
    }

    /// Takes a key for the question being answered; returns its answer once it has one, which
    /// adds it to the trail, or takes the step before it away when the answer goes back.
    pub(crate) fn handle(&mut self, key: KeyEvent) -> Option<Reply> {
        // PgUp and PgDn page a list, and otherwise scroll what the question shows.
        if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
            && !self.current.as_ref().is_some_and(QuestionView::is_list)
        {
            let page = self.shown.get().page.max(1);
            let scroll = self.scroll.get();
            self.scroll.set(if key.code == KeyCode::PageUp {
                scroll.saturating_sub(page)
            } else {
                scroll.saturating_add(page)
            });
            return None;
        }
        let page = self.shown.get().page;
        let view = self.current.as_mut()?;
        view.page = page;
        let reply = view.handle(key)?;
        self.finish(&reply);
        Some(reply)
    }

    /// Takes text the user pasted.
    pub(crate) fn paste(&mut self, text: &str) {
        if let Some(view) = &mut self.current {
            view.paste(text);
        }
    }

    /// Forgets every question, the checklist, and the pop-up's place, as a sequence ends.
    pub(crate) fn clear(&mut self) {
        self.answered.clear();
        self.current = None;
        self.last = None;
        self.checklist = None;
        self.steps.replace(None);
        self.placement.release();
    }

    /// Takes the last answered step away, as the operation took its answer back to ask the
    /// question again.
    pub(crate) fn take_back(&mut self) {
        self.answered.pop();
        if let Some((_, steps)) = self.steps.get_mut() {
            steps.truncate(self.answered.len());
        }
    }

    fn finish(&mut self, reply: &Reply) {
        let Some(view) = self.current.take() else {
            return;
        };
        match view.answered(reply) {
            Some(answered) if view.escape == Escape::GoesBack => self.answered.push(answered),
            Some(_) => {}
            None => {
                if matches!(
                    reply,
                    Reply::Answer(Answer::Back) | Reply::Secret(SecretAnswer::Back)
                ) {
                    self.take_back();
                }
            }
        }
    }

    /// How many rows the zones take at `width` columns, each row shown, wrapped as
    /// [`QuestionBox::draw`] wraps them.
    pub(crate) fn height(&self, width: u16, styles: &Styles) -> usize {
        let width = usize::from(width);
        let steps = self.wrap_steps(width, styles);
        let zones = self.zones(width, &steps, styles);
        zones::give_way(usize::MAX, Terminal::Tall, &zones).total()
    }

    /// Takes a press of the mouse at `point`: moves the cursor to the choice under it, or says it
    /// was the choice the cursor is on, which is Enter.
    pub(crate) fn click(&mut self, point: ratatui::layout::Position) -> Click {
        let choice = {
            let drawn = self.drawn.borrow();
            let (area, owners) = &*drawn;
            if !area.contains(point) {
                return Click::Missed;
            }
            owners.get(usize::from(point.y - area.y)).copied().flatten()
        };
        let (Some(choice), Some(list)) = (
            choice,
            self.current.as_mut().and_then(|view| view.list.as_mut()),
        ) else {
            return Click::Missed;
        };
        if list.cursor() == choice {
            return Click::OnSelected;
        }
        list.set_cursor(choice);
        Click::Selected
    }

    /// Draws the zones inside `area`, and nowhere else, the rows that do not fit giving way; on a
    /// terminal of fewer than [`SMALL_ROWS`] rows, only the question and what answers it stay.
    pub(crate) fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        let width = usize::from(area.width);
        let terminal = if frame.area().height < SMALL_ROWS {
            Terminal::Small
        } else {
            Terminal::Tall
        };
        let steps = self.wrap_steps(width, styles);
        let zones = self.zones(width, &steps, styles);
        let trail = self.trail();
        let fold = |count: usize| {
            trail::folded(
                count,
                trail.iter().take(count).map(|&at| &self.answered[at]),
                width,
                styles,
            )
        };
        let (owners, shown) = zones::draw(
            zones,
            (&self.scroll, &self.viewport, terminal),
            fold,
            frame,
            area,
            styles,
        );
        self.shown.set(shown);
        *self.drawn.borrow_mut() = (area, owners);
    }

    /// The context the header and the trail are about: the current question's, or between two
    /// questions, the last one's.
    fn about(&self) -> Option<&Context> {
        self.current
            .as_ref()
            .map(|view| &view.context)
            .or(self.last.as_ref())
    }

    /// The places in `answered` of the steps the trail holds: those about the part asked now,
    /// answered since the last question about another part.
    fn trail(&self) -> Vec<usize> {
        let about = self.about().map_or((None, false), trail_of);
        // Only the steps since the last question about another part, so that coming back to a
        // part after another starts its trail again, while `answered` keeps every step for Escape.
        let start = self
            .answered
            .iter()
            .rposition(|answered| trail_of(&answered.context) != about)
            .map_or(0, |at| at + 1);
        (start..self.answered.len()).collect()
    }

    /// Wraps each answered step at `width` columns, once: again for every step when the width
    /// changed, and otherwise only the steps answered since the last frame; returns the rows.
    fn wrap_steps(&self, width: usize, styles: &Styles) -> Ref<'_, [StepRows]> {
        {
            let mut steps = self.steps.borrow_mut();
            let rows = match &mut *steps {
                Some((wrapped, rows)) if *wrapped == width => rows,
                _ => &mut steps.insert((width, Vec::new())).1,
            };
            for answered in &self.answered[rows.len()..] {
                rows.push(StepRows {
                    plain: trail::step_rows(answered, None, width, styles),
                    named: trail::item_of(&answered.context)
                        .map(|item| trail::step_rows(answered, Some(&item.name), width, styles)),
                });
            }
        }
        Ref::map(self.steps.borrow(), |steps| {
            steps.as_ref().map_or(&[][..], |(_, rows)| rows.as_slice())
        })
    }

    /// The rows of each zone at `width` columns, the trail's steps taken from `steps`, the
    /// answered steps wrapped: each step about another item than the one asked now names it.
    fn zones<'a>(&self, width: usize, steps: &'a [StepRows], styles: &Styles) -> Zones<'a> {
        let mut zones = Zones::new(self.checklist.as_ref(), width);
        let about = self.about();
        let (part, item) = match about {
            Some(Context::Framed { part, item }) => (part.as_deref(), item.as_ref()),
            _ => (None, None),
        };
        zones.header = trail::header(self.opener.as_deref(), part, item, width, styles);
        let asked_item = about.and_then(trail::item_of).map(|item| item.key.as_str());
        zones.steps = self
            .trail()
            .into_iter()
            .filter_map(|at| {
                let rows = steps.get(at)?;
                let other = trail::item_of(&self.answered[at].context)
                    .is_some_and(|item| Some(item.key.as_str()) != asked_item);
                Some(match (&rows.named, other) {
                    (Some(named), true) => named.as_slice(),
                    _ => rows.plain.as_slice(),
                })
            })
            .collect();
        zones.asked = self
            .current
            .as_ref()
            .map(|view| Self::asked_step(view, width, styles));
        zones
    }

    /// The rows of the question `view` asks within `width` columns: `◆` and the question, then
    /// in its gutter the rows it shows, what answers it, and a refusal, then `└`.
    fn asked_step(view: &QuestionView, width: usize, styles: &Styles) -> Step {
        let room = width.saturating_sub(MARK);
        let gutter = || Span::styled(GUTTER, styles.gutter);
        let in_gutter = |lines: Vec<Line<'static>>| -> Vec<Line<'static>> {
            trail::marked(
                lines
                    .into_iter()
                    .flat_map(|line| wrap(line, room))
                    .collect(),
                (gutter(), gutter()),
            )
        };
        let own = view.lines(room, styles);
        let question = trail::asked(own.question, own.mark, room, styles);
        let shown = match (&view.allowance, &view.context) {
            (Some(allowance), _) => allowance_lines(allowance, room, styles),
            (None, Context::Lines(lines)) => {
                lines.iter().map(|line| Line::from(line.clone())).collect()
            }
            (None, Context::Framed { .. }) => Vec::new(),
        };
        let mut step = Step {
            question,
            shown: in_gutter(shown),
            list: view.is_list(),
            // A cursor's row taller than its room keeps its first line, which holds the cursor's
            // mark and the row's name; a field keeps its rows up to the cursor's row.
            keep: if view.is_list() {
                Keep::Start
            } else {
                Keep::End
            },
            refusal: in_gutter(own.refusal),
            answers: Vec::new(),
            focus: 0..=0,
            owners: Vec::new(),
            cursor: None,
        };
        let field = own.field.is_some();
        if let Some(field) = own.field {
            let (rows, (row, column)) = field.rows(room);
            step.owners.extend(std::iter::repeat_n(None, rows.len()));
            step.answers
                .extend(trail::marked(rows, (gutter(), gutter())));
            step.cursor = Some((row, MARK + column));
            // A field keeps its rows up to the cursor's in sight, the cursor's last.
            step.focus = 0..=row;
        }
        let mut starts = own.starts.into_iter().peekable();
        let (mut focus_start, mut focus_end) = (0, 0);
        for (index, line) in own.answers.into_iter().enumerate() {
            if index == own.focus {
                focus_start = step.answers.len();
            }
            let owner = starts
                .next_if(|&(line, _)| line == index)
                .map(|(_, choice)| choice);
            let wrapped = in_gutter(vec![line]);
            step.owners
                .extend(std::iter::repeat_n(owner, wrapped.len()));
            step.answers.extend(wrapped);
            if index == own.focus {
                focus_end = step.answers.len().saturating_sub(1);
            }
        }
        // A text or hidden field has no other answers; a narrowed list keeps its selected row.
        if !field || view.is_list() {
            step.focus = focus_start..=focus_end;
        }
        step
    }
}
