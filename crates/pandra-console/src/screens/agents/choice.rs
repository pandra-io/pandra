//! A removal's question as a list of choices chosen with Enter, `Cancel` first and selected at
//! first, so that a held `y` that answered an earlier question cannot answer it: whether to force
//! a removal that `agent remove` refused, and whether to remove an agent's settings with it.

use pandra_ops::{Answer, Choice, Question, Selection};
use ratatui::Frame;
use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::Rect;

use crate::jobs::{JobOutput, value};
use crate::mouse::Click;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::confirm::{Changed, MakeJob, OnRefusal};
use crate::style::Styles;
use crate::text::{ErrorView, Naming};
use crate::widgets::question::{Asked, Escape, QuestionBox, QuestionView, Reply};
use crate::widgets::typed::Typed;

/// What a choice does.
pub(super) enum Then {
    /// Nothing: the pop-up closes.
    Cancel,
    /// Runs the job `change` makes, whose value is [`Changed`]; its refusal, or a removal that
    /// fails, opens the pop-up `on_refusal` makes in this one's place.
    Run {
        change: MakeJob,
        on_refusal: OnRefusal,
    },
    /// Opens the pop-up it makes in this one's place.
    Open(Box<dyn Fn() -> Box<dyn Screen>>),
}

/// The question: its message over the list of its choices, each with what it does.
pub(super) struct ChoiceScreen {
    questions: QuestionBox,
    choices: Vec<Then>,
    /// The choice whose change runs or ran.
    chosen: Option<usize>,
    running: bool,
    finished: Option<String>,
    next: Option<Box<dyn Screen>>,
}

impl ChoiceScreen {
    /// `message`, escaped by its maker, over `choices`, each a label and what it does: one
    /// question whose message gives way before its list, so a long refusal never hides the
    /// choices.
    pub(super) fn new(message: String, choices: Vec<(&str, Then)>) -> Self {
        let mut questions = QuestionBox::default();
        let (labels, choices): (Vec<_>, Vec<_>) = choices.into_iter().unzip();
        questions.ask(QuestionView::new(
            Asked::Question(Question::Select {
                message,
                header: Vec::new(),
                choices: labels
                    .into_iter()
                    .map(|label: &str| Choice {
                        cells: vec![label.to_owned()],
                    })
                    .collect(),
                selection: Selection::One,
                cuttable: Vec::new(),
                checked: vec![0],
                kept: 0,
            }),
            Escape::Cancels,
        ));
        Self {
            questions,
            choices,
            chosen: None,
            running: false,
            finished: None,
            next: None,
        }
    }

    /// `Remove it anyway?` after a refusal shown as `context`, the refusal's message and its
    /// step's description, escaped by the operation, whose `Remove it anyway` runs the job
    /// `change` makes, its refusal opening the pop-up `on_refusal` makes.
    pub(super) fn force(context: &ErrorView, change: MakeJob, on_refusal: OnRefusal) -> Self {
        let message = context
            .lines()
            .into_iter()
            .chain(["Remove it anyway?".to_owned()])
            .collect::<Vec<_>>()
            .join("\n");
        Self::new(
            message,
            vec![
                ("Cancel", Then::Cancel),
                ("Remove it anyway", Then::Run { change, on_refusal }),
            ],
        )
    }
}

impl Screen for ChoiceScreen {
    fn title(&self) -> Naming {
        "Remove".into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        self.questions.current().map_or_default(QuestionView::keys)
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        self.questions.draw(frame, area, styles);
    }

    fn height(&self, width: u16, styles: &Styles) -> usize {
        self.questions.height(width, styles)
    }

    fn click(&mut self, _area: Rect, column: u16, row: u16) -> Click {
        if self.running {
            return Click::Missed;
        }
        self.questions
            .click(ratatui::layout::Position::new(column, row))
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.running {
            return Action::None;
        }
        let chosen = match self.questions.handle(key) {
            None => return Action::None,
            Some(Reply::Answer(Answer::Selected(chosen))) => chosen.first().copied(),
            // Escape, Ctrl-C, and Ctrl-D change nothing.
            Some(_) => None,
        };
        match chosen.and_then(|index| Some((index, self.choices.get(index)?))) {
            Some((index, Then::Run { change, .. })) => {
                self.running = true;
                self.chosen = Some(index);
                Action::Run(change().failing::<Changed>())
            }
            Some((_, Then::Open(open))) => Action::Replace(open()),
            Some((_, Then::Cancel)) | None => Action::Pop,
        }
    }

    fn loaded(&mut self, output: JobOutput) {
        self.running = false;
        match value::<Changed>(output) {
            Ok(Changed(Ok(notice))) => self.finished = Some(notice),
            Ok(Changed(Err(error))) => {
                if let Some(Then::Run { on_refusal, .. }) =
                    self.chosen.and_then(|index| self.choices.get(index))
                {
                    self.next = Some(on_refusal(&error));
                }
            }
            Err(lines) => {
                self.next = Some(Box::new(crate::screens::message::NoticeScreen::error(
                    lines,
                )));
            }
        }
    }

    fn reload(&self) -> Option<crate::jobs::Job> {
        None
    }

    fn finished(&self) -> Option<Vec<ErrorView>> {
        self.finished.as_deref().map(ErrorView::notices)
    }

    fn replaced(&mut self) -> Option<Box<dyn Screen>> {
        self.next.take()
    }

    fn not_started(&mut self) {
        self.running = false;
    }

    fn asking(&self) -> bool {
        !self.running
    }

    fn filter(&self) -> Option<&Typed> {
        self.questions.current().and_then(QuestionView::filter)
    }

    fn kept(&self) -> Option<&str> {
        self.questions.current().and_then(QuestionView::kept_filter)
    }

    fn paste(&mut self, text: &str) {
        self.questions.paste(text);
    }
}
