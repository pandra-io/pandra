//! `s` on an agent: the questions of `pandra config setup` for it, asked in the questions'
//! pop-up, then the save pop-up of what they would write, or the allowance pop-up when the walk
//! allows a server; an error ends it in the error pop-up. A fix walks only the questions of its
//! scope, with its checklist, and goes on to its next step once the save is done.

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex};

use pandra_ops::{OpError, SetupAnswers, SetupScope, ask_setup, check_setup, finish_setup};
use pandra_protocol::ErrorCode;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::text::Span;

use crate::jobs::{Job, JobOutput};
use crate::mouse::Wheel;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::common::take_output;
use crate::screens::message::NoticeScreen;
use crate::screens::save::{Checked, Ended, Save, SaveKey, Saved};
use crate::style::Styles;
use crate::text::{ErrorView, Naming, error_view};
use crate::widgets::question::zones::Checklist;

/// The answers of a setup walk, which its check borrows and its save takes.
type Walked = Arc<Mutex<Option<SetupAnswers>>>;

/// The result of the questions of `config setup`.
struct Asked(Result<SetupAnswers, OpError>);

impl crate::jobs::Failure for Asked {
    fn failure(&self) -> Option<&OpError> {
        self.0.as_ref().err()
    }
}

/// Where the walk is.
enum Stage {
    /// Its questions are asked.
    Asking,
    /// What its answers would write.
    Saving { answers: Walked, save: Save },
}

/// The fix a walk is a step of.
struct Fixing {
    scope: SetupScope,
    checklist: Checklist,
    /// What follows once the save is done.
    then: Option<Box<dyn Screen>>,
}

/// The setup walk of one agent.
pub(crate) struct SetupScreen {
    reference: String,
    title: String,
    /// The fix it is a step of; `None` for `s`, which asks every question.
    fixing: Option<Fixing>,
    /// Whether its save is done.
    saved: bool,
    stage: Stage,
    /// What closing it says: `Saved`, or nothing once a question was cancelled.
    finished: Option<Vec<ErrorView>>,
    /// The error it ended on, which the error pop-up shows in its place.
    failed: Option<ErrorView>,
}

impl SetupScreen {
    /// The walk of the agent `reference` names, titled by `title`, already escaped.
    pub(crate) fn new(reference: String, title: String) -> Self {
        Self {
            reference,
            title,
            fixing: None,
            saved: false,
            stage: Stage::Asking,
            finished: None,
            failed: None,
        }
    }

    /// The walk of a fix of the agent `reference` names, titled `Fix TITLE` by `title`, already
    /// escaped: only `scope`'s questions, with the fix's `checklist` on top of them and of the
    /// save, followed by `then` once the save is done.
    pub(crate) fn fixing(
        reference: String,
        title: String,
        scope: SetupScope,
        checklist: Checklist,
        then: Box<dyn Screen>,
    ) -> Self {
        Self {
            fixing: Some(Fixing {
                scope,
                checklist,
                then: Some(then),
            }),
            ..Self::new(reference, title)
        }
    }

    fn end(&mut self, error: Option<ErrorView>) {
        match error {
            Some(error) => self.failed = Some(error),
            None => self.finished = Some(Vec::new()),
        }
    }
}

impl Screen for SetupScreen {
    fn title(&self) -> Naming {
        let words = if self.fixing.is_some() {
            "Fix "
        } else {
            "Set up "
        };
        Naming::new(words, &self.title, "")
    }

    fn wheel(&mut self, wheel: Wheel) {
        // Its questions are the console's own, which take the wheel themselves.
        if let Stage::Saving { save, .. } = &mut self.stage {
            save.wheel(wheel);
        }
    }

    fn keys(&self) -> Vec<KeyHint> {
        match &self.stage {
            Stage::Saving { save, .. } => save.keys(),
            Stage::Asking => Vec::new(),
        }
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        match &self.stage {
            Stage::Asking => frame.render_widget(Span::styled("Asking...", styles.secondary), area),
            Stage::Saving { save, .. } => save.draw(frame, area, styles),
        }
    }

    fn height(&self, width: u16, styles: &Styles) -> usize {
        match &self.stage {
            Stage::Asking => 1,
            Stage::Saving { save, .. } => save.height(width, styles),
        }
    }

    fn start(&mut self) -> Option<Job> {
        let reference = self.reference.clone();
        let scope = self
            .fixing
            .as_ref()
            .map_or(SetupScope::All, |fixing| fixing.scope.clone());
        let job =
            Job::new(move |cx| async move { Ok(Asked(ask_setup(&cx, reference, scope).await)) })
                .failing::<Asked>()
                .titled(self.title());
        Some(match &self.fixing {
            Some(fixing) => job.with_checklist(fixing.checklist.clone()),
            None => job,
        })
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        let Stage::Saving { answers, save } = &mut self.stage else {
            return if key.code == KeyCode::Esc {
                Action::Pop
            } else {
                Action::None
            };
        };
        match save.handle(key) {
            SaveKey::None => Action::None,
            // Escape writes nothing.
            SaveKey::Back => Action::Pop,
            SaveKey::Save(reviewed) => {
                let answers = Arc::clone(answers);
                Action::Run(
                    Job::new(move |cx| async move {
                        // Taken for the save and put back, so a file that changed meanwhile is
                        // checked again with the same answers.
                        let taken = answers.lock().expect("the setup's answers").take();
                        let Some(held) = taken else {
                            return Ok(Saved(Err(OpError::new(
                                ErrorCode::Interrupted,
                                "the setup was saved already",
                            ))));
                        };
                        let saved = finish_setup(&cx, &held, Some(reviewed)).await;
                        *answers.lock().expect("the setup's answers") = Some(held);
                        Ok(Saved(saved.map(|document| document.warnings)))
                    })
                    .failing::<Saved>(),
                )
            }
        }
    }

    fn loaded(&mut self, output: JobOutput) {
        let output = match take_output::<Asked>(output) {
            Ok(asked) => {
                match asked.0 {
                    Ok(answers) => {
                        let save = Save::new();
                        // The walk's questions are over, so no row of the checklist is current.
                        let save = match &self.fixing {
                            Some(fixing) => save.with_checklist(fixing.checklist.clone()),
                            None => save,
                        };
                        self.stage = Stage::Saving {
                            answers: Arc::new(Mutex::new(Some(answers))),
                            save,
                        };
                    }
                    // A question cancelled writes nothing and says nothing more.
                    Err(error) if error.code() == ErrorCode::Interrupted => self.end(None),
                    Err(error) => self.end(Some(error_view(&error))),
                }
                return;
            }
            Err(Err(error)) => return self.end(Some(error_view(&error))),
            Err(output) => output,
        };
        let Stage::Saving { save, .. } = &mut self.stage else {
            return;
        };
        let output = match take_output::<Checked>(output) {
            Ok(checked) => {
                if let Err(lines) = save.checked(checked) {
                    self.end(Some(lines));
                }
                return;
            }
            Err(output) => output,
        };
        if let Ok(saved) = take_output::<Saved>(output) {
            match save.saved(saved) {
                Ended::Saved(notice) => {
                    self.saved = true;
                    self.finished = Some(notice);
                }
                // Checked again with the same answers, as the file now is.
                Ended::Again => {}
                Ended::Refused(lines) => self.end(Some(lines)),
            }
        }
    }

    fn reload(&self) -> Option<Job> {
        let Stage::Saving { answers, save } = &self.stage else {
            return None;
        };
        if !save.checking() {
            return None;
        }
        let answers = Arc::clone(answers);
        Some(Job::new(move |cx| async move {
            // Taken for the check and put back, since only a check runs while it is shown.
            let taken = answers.lock().expect("the setup's answers").take();
            let Some(held) = taken else {
                return Ok(Checked(Err(OpError::new(
                    ErrorCode::Interrupted,
                    "the setup was saved already",
                ))));
            };
            let checked = check_setup(&cx, &held).await;
            *answers.lock().expect("the setup's answers") = Some(held);
            Ok(Checked(checked))
        }))
    }

    fn finished(&self) -> Option<Vec<ErrorView>> {
        self.finished.clone()
    }

    fn replaced(&mut self) -> Option<Box<dyn Screen>> {
        // An error ends the walk in the error pop-up, with its steps and the key that closes it.
        if let Some(error) = self.failed.take() {
            return Some(Box::new(NoticeScreen::error(error)));
        }
        // A fix goes on once the save is done; a cancelled question ends it.
        if self.saved {
            return self.fixing.as_mut().and_then(|fixing| fixing.then.take());
        }
        None
    }

    fn not_started(&mut self) {
        if let Stage::Saving { save, .. } = &mut self.stage {
            save.not_started();
        }
    }

    fn typing(&self) -> bool {
        // Escape is the save pop-up's.
        matches!(self.stage, Stage::Saving { .. })
    }
}
