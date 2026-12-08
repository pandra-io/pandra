//! The approval screen: the summary a run shows and the command that approves the same package
//! from a shell, scrollable, then under a rule `Approve this agent?` with `Approve` and
//! `Don't approve`, the latter selected at first. Enter on `Approve` approves the package the
//! screen showed, by its digest, so a tag that moved meanwhile is not approved by it.

mod summary;
#[cfg(test)]
mod tests;

use std::cell::{Ref, RefCell};

use pandra_ops::{
    ApprovalQuestion, ConfirmDefault, OpError, approval_question, approve_shown, pandra_words,
};
use pandra_package::ShownCommand;
use pandra_protocol::{CommandLine, TrustDocument};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::item::Open;
use crate::jobs::{Job, JobOutput, value};
use crate::mouse::Wheel;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::common::{Scroll, modal_body, modal_height, take_output};
use crate::screens::package::{PackageRow, lines};
use crate::style::Styles;
use crate::text::{ErrorView, Naming, cell, error_view, hanging};
use crate::widgets::question::pair::{self, Labels, Pair};
use crate::widgets::question::zones::Checklist;

/// An agent's approval question, with the words `pandra` runs with, which its command names.
pub(crate) struct Asked {
    pub(crate) question: ApprovalQuestion,
    pub(crate) words: Vec<String>,
}

/// The job that reads the approval question of `reference`.
pub(crate) fn ask(reference: String) -> Job {
    Job::new(move |cx| async move {
        let question = approval_question(&cx, reference).await?;
        Ok(Asked {
            question,
            words: pandra_words(&cx),
        })
    })
}

/// The result of Enter on `Approve`.
struct Approved(Result<TrustDocument, OpError>);

impl crate::jobs::Failure for Approved {
    fn failure(&self) -> Option<&OpError> {
        self.0.as_ref().err()
    }
}

/// The approval screen of an agent.
pub(crate) struct ApprovalScreen {
    /// The agent as the user named it.
    reference: String,
    asked: Option<Asked>,
    /// The rows of the question shown, built once it is read.
    rows: Vec<PackageRow>,
    /// The body's lines at the width of the last frame, built once for that width.
    wrapped: RefCell<Option<(u16, Vec<Line<'static>>)>>,
    /// An error of reading or approving, in place of the summary or below it.
    problem: Option<ErrorView>,
    /// How far the summary is scrolled, at most as far as the last frame clamped it to.
    scroll: Scroll,
    /// Set once it approved the package, which opens the agent.
    approved: bool,
    /// What follows an approval once it is taken, the check of the run that needed it.
    next: Option<Box<dyn Screen>>,
    /// What follows an approval in place of the agent's screen, such as the check of the run
    /// that needed it.
    then: Option<Box<dyn Screen>>,
    /// The fix it is a step of: the agent's title, already escaped, and the fix's checklist,
    /// drawn above the summary.
    fixing: Option<(String, Checklist)>,
    /// The choices of `Approve this agent?`.
    pair: Pair,
    /// Set while the approval runs, when its choices take no key.
    approving: bool,
}

impl ApprovalScreen {
    /// The approval screen of `reference`, whose question its load reads.
    pub(crate) fn new(reference: String) -> Self {
        Self {
            reference,
            asked: None,
            rows: Vec::new(),
            wrapped: RefCell::new(None),
            problem: None,
            scroll: Scroll::default(),
            approved: false,
            next: None,
            then: None,
            fixing: None,
            pair: Pair::new(Labels::Approve, ConfirmDefault::No),
            approving: false,
        }
    }

    /// The screen, followed by `then` once it approved the package.
    pub(crate) fn then(self, then: Box<dyn Screen>) -> Self {
        Self {
            then: Some(then),
            ..self
        }
    }

    /// The screen, as the first step of the fix of the agent titled `title`, already escaped,
    /// with the fix's `checklist` above the summary.
    pub(crate) fn fixing(self, title: String, checklist: Checklist) -> Self {
        Self {
            fixing: Some((title, checklist)),
            ..self
        }
    }

    /// The approval screen of a question already read, such as a pull's.
    pub(crate) fn asked(asked: Asked) -> Self {
        let mut screen = Self {
            reference: asked.question.reference.clone(),
            ..Self::new(String::new())
        };
        screen.show(asked);
        screen
    }

    /// Shows `asked`, whose rows are built here, once.
    fn show(&mut self, asked: Asked) {
        self.rows = summary::approval_rows(&asked.question.view);
        self.wrapped.take();
        // A question read again is asked anew, `Don't approve` selected.
        self.pair = Pair::new(Labels::Approve, ConfirmDefault::No);
        self.asked = Some(asked);
    }
}

impl ApprovalScreen {
    /// The summary's lines at `width` columns, each within them: the summary's rows, then the
    /// command that approves from a shell, or that the agent is approved. They are built once for
    /// each width the pop-up is drawn at, and none before a question is read.
    fn body(&self, width: u16, styles: &Styles) -> Ref<'_, [Line<'static>]> {
        {
            let mut wrapped = self.wrapped.borrow_mut();
            if !matches!(&*wrapped, Some((at, _)) if *at == width) {
                *wrapped = Some((width, self.build_body(width, styles)));
            }
        }
        Ref::map(self.wrapped.borrow(), |wrapped| {
            wrapped
                .as_ref()
                .map_or(&[][..], |(_, lines)| lines.as_slice())
        })
    }

    /// The lines [`body`](Self::body) keeps for `width`.
    fn build_body(&self, width: u16, styles: &Styles) -> Vec<Line<'static>> {
        let Some(asked) = &self.asked else {
            return Vec::new();
        };
        let question = &asked.question;
        let (mut lines, _) = lines(&self.rows, usize::from(width), styles);
        lines.push(Line::from(""));
        if question.needed {
            lines.push(Line::styled(
                "To approve it from a shell:",
                styles.secondary,
            ));
            let command = CommandLine::new(asked.words.iter().cloned().chain([
                "agent".to_owned(),
                "trust".to_owned(),
                question.pinned.clone(),
            ]));
            let command = ShownCommand(command.render()).to_string();
            lines.extend(hanging("  ", "    ", &command, width, Style::default()));
        } else {
            let approved = format!("{} is approved.", cell(&question.reference));
            lines.extend(hanging("", "", &approved, width, styles.heading));
        }
        lines
    }

    /// `Approve this agent?` within `width` columns, while the package needs an approval.
    fn question(&self, width: u16, styles: &Styles) -> Option<Vec<Line<'static>>> {
        self.asked
            .as_ref()
            .filter(|asked| asked.question.needed)
            .map(|_| self.pair.lines("Approve this agent?", width, styles))
    }

    /// The lines under the body at `width` columns, each within them: an error of reading or
    /// approving, or that the question is loading.
    fn below(&self, width: u16, styles: &Styles) -> Vec<Line<'static>> {
        match (&self.asked, &self.problem) {
            (None, Some(problem)) => problem.rows(width, styles),
            (None, None) => vec![Line::styled("Loading...", styles.secondary)],
            (Some(_), Some(problem)) => std::iter::once(Line::from(""))
                .chain(problem.rows(width, styles))
                .collect(),
            (Some(_), None) => Vec::new(),
        }
    }
}

impl Screen for ApprovalScreen {
    fn title(&self) -> Naming {
        match &self.fixing {
            Some((title, _)) => Naming::new("Fix ", title, ""),
            None => "Approval".into(),
        }
    }

    fn keys(&self) -> Vec<KeyHint> {
        match &self.asked {
            Some(asked) if asked.question.needed => vec![
                pair::KEYS[0],
                KeyHint::new(
                    "enter",
                    "confirm",
                    "Confirm",
                    "On Approve, approves the package's digest, so it runs, and nothing else; on Don't approve, closes the pop-up without approving the agent.",
                ),
                KeyHint::new(
                    "↑↓",
                    "scroll",
                    "Scroll the summary",
                    "Moves the summary a line, so every change it lists can be read.",
                ),
            ],
            _ => Vec::new(),
        }
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        let below = self.below(area.width, styles);
        let question = self.question(area.width, styles);
        let checklist = self.fixing.as_ref().map(|(_, checklist)| checklist);
        let body = modal_body(frame, area, checklist, question, styles);
        let lines = self.body(body.width, styles);
        let scroll = self.scroll.clamp(lines.len() + below.len(), body.height);
        // Every line already fits the width, so only the lines in sight are copied and drawn.
        let shown: Vec<Line<'static>> = lines
            .iter()
            .chain(&below)
            .skip(scroll)
            .take(usize::from(body.height))
            .cloned()
            .collect();
        frame.render_widget(Paragraph::new(shown), body);
    }

    fn height(&self, width: u16, styles: &Styles) -> usize {
        let checklist = self.fixing.as_ref().map(|(_, checklist)| checklist);
        let question = self.question(width, styles);
        modal_height(
            checklist,
            self.body(width, styles).len() + self.below(width, styles).len(),
            question.as_deref(),
        )
    }

    fn wheel(&mut self, wheel: Wheel) {
        self.scroll.wheel(wheel);
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.scroll.handle_keys(key) {
            return Action::None;
        }
        // While the approval runs, its choices stay as they were when Enter started it.
        if self.approving {
            return Action::None;
        }
        let Some(asked) = self.asked.as_ref().filter(|asked| asked.question.needed) else {
            // Without a question, Enter and `n` close the pop-up.
            return if matches!(key.code, KeyCode::Enter | KeyCode::Char('n' | 'N')) {
                Action::Pop
            } else {
                Action::None
            };
        };
        // No is selected at first, and only Enter on `Approve` approves.
        match self.pair.handle(key) {
            Some(true) => {}
            Some(false) => return Action::Pop,
            None => return Action::None,
        }
        let question = asked.question.clone();
        self.problem = None;
        self.approving = true;
        Action::Run(
            Job::new(move |cx| async move { Ok(Approved(approve_shown(&cx, &question).await)) })
                .failing::<Approved>(),
        )
    }

    fn loaded(&mut self, output: JobOutput) {
        self.approving = false;
        let output = match take_output::<Approved>(output) {
            Ok(approved) => {
                match approved.0 {
                    Ok(_) => {
                        self.approved = true;
                        self.next = self.then.take();
                    }
                    Err(error) => self.problem = Some(error_view(&error)),
                }
                return;
            }
            Err(output) => output,
        };
        match value::<Asked>(output) {
            // The question the screen shows stays until it is answered, so `Approve` approves what
            // was read; a load reads it only while none is shown.
            Ok(asked) => self.show(asked),
            Err(lines) => self.problem = Some(lines),
        }
    }

    fn reload(&self) -> Option<Job> {
        (self.asked.is_none() && self.problem.is_none()).then(|| ask(self.reference.clone()))
    }

    fn replaced(&mut self) -> Option<Box<dyn Screen>> {
        self.next.take()
    }

    fn not_started(&mut self) {
        self.approving = false;
    }

    fn opens(&mut self) -> Option<Open> {
        std::mem::take(&mut self.approved).then(|| Open::Agent {
            reference: self.reference.clone(),
            focus: None,
        })
    }
}
