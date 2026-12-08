//! A yes or no question before a change, such as stopping a session's run, with its two choices,
//! `No` selected at first: Enter on `Yes` runs the change, and Enter on `No`, Escape, Ctrl-C, and
//! Ctrl-D run nothing, the last two cancelling the question without closing the console.

use pandra_ops::{ConfirmDefault, OpError};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::text::Line;

use crate::jobs::{Failure, Job, JobOutput, value};
use crate::list::paragraph_height;
use crate::mouse::Wheel;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::common::Scroll;
use crate::style::Styles;
use crate::text::{ErrorView, Naming, error_view};
use crate::widgets::question::pair::{self, Labels, Pair};

/// What a confirmed change gives: what the bottom line says once it ended, or its error.
pub(crate) struct Changed(pub(crate) Result<String, OpError>);

impl Failure for Changed {
    fn failure(&self) -> Option<&OpError> {
        self.0.as_ref().err()
    }
}

/// What the bottom line says once the change of `output` ended, or the lines of its error.
pub(crate) fn changed(output: JobOutput) -> Result<String, ErrorView> {
    value::<Changed>(output).and_then(|changed| changed.0.map_err(|error| error_view(&error)))
}

/// The job that runs a change; it is built again when the change could not start.
pub(crate) type MakeJob = Box<dyn Fn() -> Job>;

/// The pop-up that takes a question's place once its change was refused, such as a second
/// question that forces the change.
pub(crate) type OnRefusal = Box<dyn Fn(&OpError) -> Box<dyn Screen>>;

/// A question and the change its `Yes` runs.
pub(crate) struct ConfirmScreen {
    title: Naming,
    /// The question without its choices, escaped.
    question: String,
    pair: Pair,
    change: MakeJob,
    /// The pop-up a refusal of the change opens in its place; without one, the refusal is shown
    /// under the question.
    on_refusal: Option<OnRefusal>,
    /// The pop-up the last refusal opened, taken once.
    next: Option<Box<dyn Screen>>,
    running: bool,
    problem: Option<ErrorView>,
    finished: Option<String>,
    scroll: Scroll,
}

impl ConfirmScreen {
    /// A screen titled `title` that asks `question`, whose values are escaped, and on `Yes` runs the
    /// job `change` makes, whose value is [`Changed`].
    pub(crate) fn new(title: impl Into<Naming>, question: String, change: MakeJob) -> Self {
        Self {
            title: title.into(),
            question,
            pair: Pair::new(Labels::YesNo, ConfirmDefault::No),
            change,
            on_refusal: None,
            next: None,
            running: false,
            problem: None,
            finished: None,
            scroll: Scroll::default(),
        }
    }
}

impl ConfirmScreen {
    /// It, with the pop-up `on_refusal` makes of a refusal of its change opened in its place.
    pub(crate) fn on_refusal(self, on_refusal: OnRefusal) -> Self {
        Self {
            on_refusal: Some(on_refusal),
            ..self
        }
    }

    /// Its question, what it is doing, and how it failed.
    fn text(&self, width: u16, styles: &Styles) -> Vec<Line<'_>> {
        let mut lines = self.pair.lines(&self.question, width, styles);
        if self.running {
            lines.push(Line::styled("Working...", styles.secondary));
        }
        if let Some(problem) = &self.problem {
            lines.push(Line::from(""));
            lines.extend(problem.rows(width, styles));
        }
        lines
    }
}

impl Screen for ConfirmScreen {
    fn title(&self) -> Naming {
        self.title.clone()
    }

    fn keys(&self) -> Vec<KeyHint> {
        pair::KEYS.to_vec()
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        self.scroll
            .draw_wrapped(frame, area, self.text(area.width, styles));
    }

    fn height(&self, width: u16, styles: &Styles) -> usize {
        paragraph_height(self.text(width, styles), width)
    }

    fn wheel(&mut self, wheel: Wheel) {
        self.scroll.wheel(wheel);
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.running {
            return Action::None;
        }
        if self.scroll.handle_page(key) {
            return Action::None;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            // Ctrl-C, Ctrl-D, and Escape cancel, as at any question.
            KeyCode::Esc => Action::Pop,
            KeyCode::Char('c' | 'd') if control => Action::Pop,
            _ => match self.pair.handle(key) {
                Some(true) => {
                    self.running = true;
                    self.problem = None;
                    Action::Run((self.change)().failing::<Changed>())
                }
                Some(false) => Action::Pop,
                None => Action::None,
            },
        }
    }

    fn loaded(&mut self, output: JobOutput) {
        self.running = false;
        match value::<Changed>(output) {
            Ok(Changed(Ok(notice))) => self.finished = Some(notice),
            Ok(Changed(Err(error))) => match &self.on_refusal {
                Some(on_refusal) => self.next = Some(on_refusal(&error)),
                None => self.problem = Some(error_view(&error)),
            },
            Err(lines) => self.problem = Some(lines),
        }
    }

    fn replaced(&mut self) -> Option<Box<dyn Screen>> {
        self.next.take()
    }

    fn reload(&self) -> Option<Job> {
        None
    }

    fn finished(&self) -> Option<Vec<ErrorView>> {
        self.finished.as_deref().map(ErrorView::notices)
    }

    fn not_started(&mut self) {
        self.running = false;
    }

    fn asking(&self) -> bool {
        !self.running
    }
}
