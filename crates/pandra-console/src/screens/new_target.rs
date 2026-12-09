//! A new target, from the Targets panel's `n` or a target picker's `+ New target`: the questions
//! of a new target in `pandra config setup`, asked by the same operation in the questions'
//! pop-up, then the save pop-up of what they would write; the install the answers chose follows
//! the save. Opened from a picker, the save writes the picker's choice too, and the picker closes
//! once it is done.

#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use pandra_ops::{
    NewTargetAnswers, NewTargetFor, NewTargetSaved, OpError, ask_new_target, check_new_target,
    finish_new_target,
};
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

/// The result of the walk's questions.
struct Asked(Result<NewTargetAnswers, OpError>);

impl crate::jobs::Failure for Asked {
    fn failure(&self) -> Option<&OpError> {
        self.0.as_ref().err()
    }
}

/// The result of the save, and of the install after it.
struct Finished(Result<NewTargetSaved, OpError>);

impl crate::jobs::Failure for Finished {
    fn failure(&self) -> Option<&OpError> {
        match &self.0 {
            Ok(saved) => saved.installed.as_ref().err(),
            Err(error) => Some(error),
        }
    }
}

/// Where the walk is.
enum Stage {
    Asking,
    Saving {
        answers: Arc<NewTargetAnswers>,
        save: Save,
    },
}

/// The walk of a new target.
pub(crate) struct NewTargetScreen {
    used_for: NewTargetFor,
    /// The title of the picker that opened it, which its questions name in a `For` row.
    opener: Option<String>,
    /// The picker's mark, set once the save is done, so the picker closes.
    saved: Option<Rc<Cell<bool>>>,
    stage: Stage,
    /// What closing it says: `Saved`, or nothing once a question was cancelled.
    finished: Option<Vec<ErrorView>>,
    /// The error it ended on, which the error pop-up shows in its place.
    failed: Option<ErrorView>,
}

impl NewTargetScreen {
    /// The walk of a target whose save writes what `used_for` names beside it.
    pub(crate) fn new(used_for: NewTargetFor) -> Self {
        Self {
            used_for,
            opener: None,
            saved: None,
            stage: Stage::Asking,
            finished: None,
            failed: None,
        }
    }

    /// The walk the picker titled `opener`, as drawn, opened, which sets `saved` once its save is
    /// done.
    pub(crate) fn from_picker(
        used_for: NewTargetFor,
        opener: String,
        saved: Rc<Cell<bool>>,
    ) -> Self {
        Self {
            opener: Some(opener),
            saved: Some(saved),
            ..Self::new(used_for)
        }
    }

    fn end(&mut self, error: Option<ErrorView>) {
        match error {
            Some(error) => self.failed = Some(error),
            None => self.finished = Some(Vec::new()),
        }
    }
}

impl Screen for NewTargetScreen {
    fn title(&self) -> Naming {
        "New target".into()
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
        let used_for = self.used_for.clone();
        let job = Job::new(move |cx| async move { Ok(Asked(ask_new_target(&cx, used_for).await)) })
            .failing::<Asked>()
            .titled(self.title());
        Some(match &self.opener {
            Some(opener) => job.with_opener(opener.clone()),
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
                        Ok(Finished(
                            finish_new_target(&cx, &answers, Some(reviewed)).await,
                        ))
                    })
                    .failing::<Finished>(),
                )
            }
        }
    }

    fn loaded(&mut self, output: JobOutput) {
        let output = match take_output::<Asked>(output) {
            Ok(asked) => {
                match asked.0 {
                    Ok(answers) => {
                        self.stage = Stage::Saving {
                            answers: Arc::new(answers),
                            save: Save::new(),
                        };
                    }
                    // A question cancelled, Escape at the first included, writes nothing and
                    // says nothing more.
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
        if let Ok(Finished(finished)) = take_output::<Finished>(output) {
            let (saved, installed) = match finished {
                Ok(NewTargetSaved {
                    warnings,
                    installed,
                }) => (Saved(Ok(warnings)), installed),
                Err(error) => (Saved(Err(error)), Ok(())),
            };
            match save.saved(saved) {
                Ended::Saved(notice) => {
                    // The edit is written, so the picker closes, also when the install failed.
                    if let Some(saved) = &self.saved {
                        saved.set(true);
                    }
                    match installed {
                        Ok(()) => self.finished = Some(notice),
                        Err(error) => self.end(Some(error_view(&error))),
                    }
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
            Ok(Checked(check_new_target(&cx, &answers).await))
        }))
    }

    fn finished(&self) -> Option<Vec<ErrorView>> {
        self.finished.clone()
    }

    fn replaced(&mut self) -> Option<Box<dyn Screen>> {
        // An error ends the walk in the error pop-up, with its steps and the key that closes it.
        let error = self.failed.take()?;
        Some(Box::new(NoticeScreen::error(error)))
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
