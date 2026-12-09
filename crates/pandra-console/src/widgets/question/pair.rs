//! A yes or no question's two choices, side by side in the question's gutter, such as
//! `○ Allow    ● Don't allow`: `●` marks the selected one and `○` the other, so the selection reads
//! with color off too. Left and Right, `y`, and `n` select a
//! choice and answer nothing; only Enter answers, with the choice selected, so neither a typed `y`
//! nor an arrow saves, approves, or removes anything by itself.

use pandra_ops::ConfirmDefault;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::{Line, Span};

use super::trail::{self, END, GUTTER, MARK};
use crate::screen::KeyHint;
use crate::style::Styles;
use crate::text;

/// Between the two choices.
const APART: &str = "    ";

/// The words of the two choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Labels {
    /// `Yes` and `No`, for a question that names no action.
    YesNo,
    /// `Allow` and `Don't allow`, for an MCP server's allowance.
    Allow,
    /// `Approve` and `Don't approve`, for a package's approval.
    Approve,
}

impl Labels {
    /// The choice that answers yes, then the one that answers no.
    fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::YesNo => ("Yes", "No"),
            Self::Allow => ("Allow", "Don't allow"),
            Self::Approve => ("Approve", "Don't approve"),
        }
    }
}

/// The keys of a pair, which the footer shows while it is asked.
pub(crate) const KEYS: [KeyHint; 2] = [
    KeyHint::new(
        "←→",
        "select",
        "Select a choice",
        "Selects the choice on the left or on the right; y and n select them too.",
    ),
    KeyHint::new(
        "enter",
        "confirm",
        "Confirm",
        "Answers with the selected choice.",
    ),
];

/// The two choices of a yes or no question and which one is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pair {
    labels: Labels,
    yes: bool,
}

impl Pair {
    /// The choices `labels` names, the one `default` answers selected.
    pub(crate) fn new(labels: Labels, default: ConfirmDefault) -> Self {
        Self {
            labels,
            yes: default == ConfirmDefault::Yes,
        }
    }

    /// Takes a key: Left or `y` selects the choice that answers yes, Right or `n` the other, and
    /// Enter returns whether the selected choice answers yes. A key with Control is no answer.
    pub(crate) fn handle(&mut self, key: KeyEvent) -> Option<bool> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return None;
        }
        match key.code {
            KeyCode::Left | KeyCode::Char('y' | 'Y') => self.yes = true,
            KeyCode::Right | KeyCode::Char('n' | 'N') => self.yes = false,
            KeyCode::Enter => return Some(self.yes),
            _ => {}
        }
        None
    }

    /// The row of the two choices, the selected one after `●` in the answer's style and the other
    /// after `○`, dim.
    pub(crate) fn line(self, styles: &Styles) -> Line<'static> {
        let (yes, no) = self.labels.words();
        let choice = |label: &str, selected: bool| {
            if selected {
                Span::styled(format!("● {label}"), styles.answer)
            } else {
                Span::styled(format!("○ {label}"), styles.secondary)
            }
        };
        Line::from(vec![
            choice(yes, self.yes),
            Span::raw(APART),
            choice(no, !self.yes),
        ])
    }

    /// The rows of `question`, escaped, asked with these choices within `width` columns, marked as
    /// the trail marks the question asked now: `◆` and the question, then the choices in the
    /// gutter, each wrapped within it, then the trail's end.
    pub(crate) fn lines(self, question: &str, width: u16, styles: &Styles) -> Vec<Line<'static>> {
        let room = usize::from(width).saturating_sub(MARK);
        let mut lines = trail::asked(question.to_owned(), None, room, styles);
        let gutter = || Span::styled(GUTTER, styles.gutter);
        lines.extend(trail::marked(
            text::wrap_words(Vec::new(), "", &self.line(styles).spans, room),
            (gutter(), gutter()),
        ));
        lines.push(Line::styled(END, styles.gutter));
        lines
    }
}
