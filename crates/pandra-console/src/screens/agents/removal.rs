//! `x` on a stored agent, when its removal would leave nothing of the agent that `agent list`
//! lists and the configuration holds its settings: `Cancel`, `Remove it`, and
//! `Remove it and its settings`, whose save pop-up shows the settings' removal and whose Enter
//! removes the agent and then its settings, as one operation held to the file the pop-up showed.

use pandra_ops::{
    Force, ListScope, Reviewed, SettingsLeft, agent_ls, agent_settings, check_settings_removal,
    leaves_identity, pandra_words, remove_with_settings,
};
use pandra_protocol::{CommandLine, ErrorCode};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::choice::{ChoiceScreen, Then};
use super::{confirm_removal, refused, removal_error, remove_job, removed_before, removed_text};
use crate::jobs::{Job, JobOutput, value};
use crate::mouse::Wheel;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::confirm::Changed;
use crate::screens::save::{Checked, Save, SaveKey};
use crate::style::Styles;
use crate::text::{ErrorView, Naming, cell};

/// What a removal of a reference leaves to ask: the agent's settings and the command that removes
/// the agent, when nothing of the agent stays and the file holds its settings.
struct Probed(Option<(SettingsLeft, CommandLine)>);

/// The settings the file holds now, and the check of their removal.
struct PurgeChecked(SettingsLeft, Checked);

/// The job that checks the removal of the settings of `settings`' agent as the file holds them
/// when the check reads it, so the preview, and the save held to it, remove what that file holds.
fn purge_check_job(settings: SettingsLeft) -> Job {
    Job::new(move |cx| async move {
        let (settings, checked) = check_settings_removal(&cx, settings).await;
        Ok(PurgeChecked(settings, Checked(checked)))
    })
}

/// The pop-up `x` opens while it reads whether the removal leaves the agent's settings; it gives
/// way to the removal's question.
pub(super) struct Probe {
    reference: String,
    identity: String,
    read: bool,
    next: Option<Box<dyn Screen>>,
}

impl Probe {
    /// The question of removing `reference`, a reference or local name of `identity`.
    pub(super) fn new(reference: &str, identity: &str) -> Self {
        Self {
            reference: reference.to_owned(),
            identity: identity.to_owned(),
            read: false,
            next: None,
        }
    }
}

/// The job that reads what the removal of `reference` leaves of `identity`. A list or a file it
/// cannot read offers no settings, so the removal is still asked.
fn probe_job(reference: String, identity: String) -> Job {
    Job::new(move |cx| async move {
        let Ok(listed) = agent_ls(&cx, ListScope::Held).await else {
            return Ok(Probed(None));
        };
        if !leaves_identity(&listed.agents, &identity, &[reference.as_str()]) {
            return Ok(Probed(None));
        }
        let removal = CommandLine::new(pandra_words(&cx).into_iter().chain([
            "agent".to_owned(),
            "remove".to_owned(),
            reference,
        ]));
        let settings = agent_settings(&cx, &identity).ok().flatten();
        Ok(Probed(settings.map(|settings| (settings, removal))))
    })
}

impl Screen for Probe {
    fn title(&self) -> Naming {
        "Remove".into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        Vec::new()
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        frame.render_widget(
            Paragraph::new(Line::styled("Checking...", styles.secondary)),
            area,
        );
    }

    fn height(&self, _width: u16, _styles: &Styles) -> usize {
        1
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Esc => Action::Pop,
            _ => Action::None,
        }
    }

    fn loaded(&mut self, output: JobOutput) {
        self.read = true;
        let reference = self.reference.clone();
        self.next = Some(match value::<Probed>(output) {
            Ok(Probed(Some((settings, removal)))) => {
                Box::new(choices(&reference, settings, removal))
            }
            Ok(Probed(None)) | Err(_) => confirm_removal(&reference),
        });
    }

    fn reload(&self) -> Option<Job> {
        (!self.read).then(|| probe_job(self.reference.clone(), self.identity.clone()))
    }

    fn replaced(&mut self) -> Option<Box<dyn Screen>> {
        self.next.take()
    }
}

/// `Remove REFERENCE?` as `Cancel`, `Remove it`, which leaves `settings` and says so, and
/// `Remove it and its settings`, which opens their removal's save pop-up.
fn choices(reference: &str, settings: SettingsLeft, removal: CommandLine) -> ChoiceScreen {
    let (input, asked) = (reference.to_owned(), reference.to_owned());
    let stay = Some(settings.file.clone());
    let forced_stay = stay.clone();
    let purged = reference.to_owned();
    ChoiceScreen::new(
        format!("Remove {}?", cell(reference)),
        vec![
            ("Cancel", Then::Cancel),
            (
                "Remove it",
                Then::Run {
                    change: Box::new(move || remove_job(input.clone(), Force::No, stay.clone())),
                    on_refusal: Box::new(move |error| {
                        let (input, stay) = (asked.clone(), forced_stay.clone());
                        refused(
                            error,
                            Box::new(move || remove_job(input.clone(), Force::Yes, stay.clone())),
                            Box::new(|error| removal_error(error, &removed_before(error))),
                        )
                    }),
                },
            ),
            (
                "Remove it and its settings",
                Then::Open(Box::new(move || {
                    Box::new(Purge::new(&purged, settings.clone(), removal.clone()))
                })),
            ),
        ],
    )
}

/// The removal of an agent with its settings: the save pop-up of the settings' removal, with the
/// agent's removal as its first command, whose Enter removes both.
pub(super) struct Purge {
    reference: String,
    settings: SettingsLeft,
    removal: CommandLine,
    save: Save,
    /// What the removal was held to, which a forced removal is held to as well.
    reviewed: Option<Reviewed>,
    finished: Option<String>,
    next: Option<Box<dyn Screen>>,
}

impl Purge {
    /// The removal of `reference` with `settings`, shown with `removal` first.
    fn new(reference: &str, settings: SettingsLeft, removal: CommandLine) -> Self {
        Self {
            reference: reference.to_owned(),
            settings,
            removal,
            save: Save::new(),
            reviewed: None,
            finished: None,
            next: None,
        }
    }

    /// The pop-up a refusal of the removal held to `reviewed` opens: the forced removal's
    /// question, held to the same, or the error pop-up.
    fn refusal(&self, error: &pandra_ops::OpError, reviewed: Reviewed) -> Box<dyn Screen> {
        let (reference, settings) = (self.reference.clone(), self.settings.clone());
        let again = (
            self.reference.clone(),
            self.settings.clone(),
            self.removal.clone(),
        );
        refused(
            error,
            Box::new(move || {
                purge_job(
                    reference.clone(),
                    settings.clone(),
                    Force::Yes,
                    reviewed.clone(),
                )
            }),
            Box::new(move |error| {
                if error.code() != ErrorCode::ConfigurationChanged {
                    return removal_error(error, &removed_before(error));
                }
                // A file changed since the pop-up removes nothing and shows the pop-up again.
                let (reference, settings, removal) = again.clone();
                let mut purge = Purge::new(&reference, settings, removal);
                purge.save.changed_since();
                Box::new(purge)
            }),
        )
    }
}

/// The job that removes `reference` with `force`, then its `settings`, held to `reviewed`.
fn purge_job(reference: String, settings: SettingsLeft, force: Force, reviewed: Reviewed) -> Job {
    Job::new(move |cx| async move {
        let removed = remove_with_settings(&cx, &reference, force, &settings, &reviewed).await;
        Ok(Changed(removed.map(|document| removed_text(&document))))
    })
}

impl Screen for Purge {
    fn title(&self) -> Naming {
        "Remove".into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        self.save.keys()
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        self.save.draw(frame, area, styles);
    }

    fn height(&self, width: u16, styles: &Styles) -> usize {
        self.save.height(width, styles)
    }

    fn wheel(&mut self, wheel: Wheel) {
        self.save.wheel(wheel);
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        match self.save.handle(key) {
            SaveKey::None => Action::None,
            SaveKey::Back => Action::Pop,
            SaveKey::Save(reviewed) => {
                self.reviewed = Some(reviewed.clone());
                let job = purge_job(
                    self.reference.clone(),
                    self.settings.clone(),
                    Force::No,
                    reviewed,
                );
                Action::Run(job.failing::<Changed>())
            }
        }
    }

    fn loaded(&mut self, output: JobOutput) {
        let value = match output {
            Ok(value) => value,
            Err(error) => {
                self.next = Some(removal_error(&error, &removed_before(&error)));
                return;
            }
        };
        let value = match value.downcast::<PurgeChecked>() {
            Ok(purge_checked) => {
                let PurgeChecked(settings, mut checked) = *purge_checked;
                self.settings = settings;
                // The agent's removal comes first, as the save runs it first.
                if let Ok(outcome) = &mut checked.0
                    && let Some(preview) = &mut outcome.preview
                {
                    preview.commands.insert(0, self.removal.clone());
                }
                if let Err(lines) = self.save.checked(checked) {
                    self.next = Some(Box::new(crate::screens::message::NoticeScreen::error(
                        lines,
                    )));
                }
                return;
            }
            Err(value) => value,
        };
        match value.downcast::<Changed>().map(|changed| changed.0) {
            Ok(Ok(notice)) => self.finished = Some(notice),
            Ok(Err(error)) if error.code() == ErrorCode::ConfigurationChanged => {
                self.save.changed_since();
            }
            Ok(Err(error)) => {
                self.next = Some(match self.reviewed.clone() {
                    Some(reviewed) => self.refusal(&error, reviewed),
                    None => removal_error(&error, &removed_before(&error)),
                });
            }
            Err(_) => {}
        }
    }

    fn reload(&self) -> Option<Job> {
        (self.next.is_none() && self.save.checking())
            .then(|| purge_check_job(self.settings.clone()))
    }

    fn not_started(&mut self) {
        self.save.not_started();
    }

    fn finished(&self) -> Option<Vec<ErrorView>> {
        self.finished.as_deref().map(ErrorView::notices)
    }

    fn replaced(&mut self) -> Option<Box<dyn Screen>> {
        self.next.take()
    }
}
