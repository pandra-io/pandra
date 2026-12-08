//! What a quest's runs left, and how the quest ends: its result, the removal `--rm` asks for, and
//! where its work stays.

use std::path::Path;

use pandra_package::AgentName;
use pandra_protocol::{
    ErrorCode, Event, FinalAnswer, Issue, IssueCode, Outcome, QuestId, QuestNotice, QuestOutcome,
    QuestResult, SessionId, Usage,
};
use pandra_state::{Force, QuestLock, QuestRecord, Sessions, WorkspaceRecord};
use serde_json::json;

use super::ask::quest_waiting;
use super::attempt::Asked;
use super::record::{Created, kept_for_work};
use super::workspace::{self, QuestRemoved, protection_unless_shared, workspace_users};
use super::{NO_USAGE, QuestEnded, QuestWork, Stop, quest_work};
use crate::run::{RemoveOnExit, RunOutcome, add_usage, notice, remove_released};
use crate::{Context, OpError};

/// What the quest's runs left: the quest's ID once it has one, their sessions in order, their
/// usage, and the quest's workspace.
#[derive(Default)]
pub(super) struct Runs {
    pub(super) quest_id: Option<QuestId>,
    /// The quest's name, once it has an ID.
    pub(super) name: Option<AgentName>,
    pub(super) sessions: Vec<SessionId>,
    /// The sum of every run's usage; `None` before the first run.
    usage: Option<Usage>,
    /// The quest's workspace once the quest has it, as planned before its agents ran.
    pub(super) workspace: Option<WorkspaceRecord>,
    /// Whether `--rm` removed every session.
    removed: bool,
    /// The quest's lock and control socket, once it is created.
    pub(super) created: Option<Created>,
    /// The turn a resume answers, until the answer's turn starts: a resume that stops before it
    /// leaves the quest waiting.
    pub(super) answering: Option<Asked>,
}

impl Runs {
    pub(super) fn record(&mut self, outcome: &RunOutcome) {
        // A resumed session is listed once, where it was created.
        if let Some(session) = outcome.result.session_id
            && !self.sessions.contains(&session)
        {
            self.sessions.push(session);
        }
        let turn = outcome.result.usage;
        self.usage = Some(self.usage.map_or(turn, |total| add_usage(total, turn)));
    }

    /// Removes the sessions when `remove` asks, then reports how the quest ended.
    pub(super) async fn conclude(
        mut self,
        cx: &Context,
        remove: RemoveOnExit,
        mut ended: Result<FinalAnswer, Stop>,
        fallback_root: &Path,
    ) -> QuestEnded {
        // A quest that waits for the user goes on in its sessions, also when a resume that
        // answers it stops before the answer's turn.
        let answering = self.answering.take();
        let waits = answering.is_some() || matches!(ended, Err(Stop::AskUser { .. }));
        if remove == RemoveOnExit::Remove
            && !waits
            && let Err(error) = self.remove(cx, fallback_root).await
            && ended.is_ok()
        {
            ended = Err(Stop::Error(error));
        }
        let mut asked = answering.map(|answering| answering.step);
        let (outcome, exit_code) = match ended {
            Ok(answer) => {
                cx.emit(Event::Answer(answer));
                (QuestOutcome::Completed, 0)
            }
            Err(Stop::AskUser { step, answer }) => {
                cx.emit(Event::Answer(answer));
                asked = Some(step.to_string());
                (QuestOutcome::InputRequired, 0)
            }
            // A run that completed and still failed afterward, such as one whose record could
            // not be written when it ended, fails the quest.
            Err(Stop::Run(result)) => match result.outcome {
                Outcome::Completed => (QuestOutcome::Failed, result.exit_code),
                outcome => (QuestOutcome::from(outcome), result.exit_code),
            },
            Err(Stop::Error(error)) => {
                cx.emit(Event::Error(error.to_error_object()));
                let outcome = if error.code() == ErrorCode::Interrupted {
                    QuestOutcome::Interrupted
                } else {
                    QuestOutcome::Failed
                };
                (outcome, i32::from(error.exit_code()))
            }
        };
        let result = QuestResult {
            quest_id: self.quest_id,
            outcome,
            exit_code,
            usage: self.usage.unwrap_or(NO_USAGE),
        };
        cx.emit(Event::Quest(QuestNotice::Ended(result.clone())));
        // Once the result is out, nothing stops the quest any more.
        let lock = self.created.take().map(|created| created.lock);
        let hold = match lock {
            // The quest's sessions are gone, so its record goes with them, and the workspace it
            // created unless a session still works in it; what stays is for the next prune to
            // remove, as nothing reports after the result.
            Some(lock) if self.removed => self.remove_record(cx, lock).await,
            lock => lock,
        };
        let workspace_notice = self.workspace.as_ref().and_then(notice);
        let work = match outcome {
            QuestOutcome::Failed | QuestOutcome::Interrupted if !waits => self.work(cx),
            _ => None,
        };
        let waiting = asked.and_then(|step| {
            let store = Sessions::open(cx.dirs()).ok()?;
            Some(quest_waiting(
                cx,
                &self.quest_record(&store)?,
                step.as_str(),
            ))
        });
        QuestEnded {
            result,
            workspace_notice,
            work,
            hold,
            waiting,
        }
    }

    /// Where the quest's work stays: its workspace, while a session of the quest remains or the
    /// workspace is one it created that remains. A session its run removed for never having had
    /// a conversation is gone; one whose record cannot be read stays.
    fn work(&self, cx: &Context) -> Option<QuestWork> {
        // A quest with no workspace has not started, and opening the sessions would create their
        // directories.
        let workspace = self.workspace.as_ref()?;
        quest_work(
            cx,
            self.name.as_ref()?,
            self.quest_id?,
            workspace,
            Sessions::open(cx.dirs()).ok().as_ref(),
            &self.sessions,
        )
    }

    /// Removes every session newest first, the first last; a session that has to stay is a
    /// warning. A worktree the quest created that holds work, and that no session outside the
    /// quest works in, keeps the session removed last, or with no session the quest's record,
    /// with a `workspace_protected` warning. A session that cannot be removed does not stop the
    /// others; the first such error is returned.
    async fn remove(&mut self, cx: &Context, fallback_root: &Path) -> Result<(), OpError> {
        let mut kept = false;
        let mut failed = None;
        let store = Sessions::open(cx.dirs())?;
        let mut order: Vec<SessionId> = self
            .sessions
            .iter()
            .skip(1)
            .rev()
            .chain(self.sessions.first())
            .copied()
            .collect();
        // A session its run removed for never having had a conversation is gone.
        order.retain(|session| !matches!(store.read(session), Ok(None)));
        // A check that cannot run leaves the workspace to the quest's record, which stays.
        if let Some((record, reasons)) = self.protected(cx, &store).ok().flatten() {
            kept = true;
            let warning = match order.pop() {
                Some(session) => Issue {
                    code: IssueCode::WorkspaceProtected,
                    message: format!(
                        "session {session} was kept: the quest's worktree holds work: {}",
                        reasons.join("; ")
                    ),
                    details: Some(json!({ "session_id": session })),
                },
                None => Issue {
                    code: IssueCode::WorkspaceProtected,
                    ..kept_for_work(cx, &record, &reasons)
                },
            };
            cx.emit(Event::Warning(warning));
        }
        for session in order {
            let warnings = match remove_released(cx, &session, fallback_root).await {
                Ok(warnings) => warnings,
                Err(error) => {
                    kept = true;
                    failed.get_or_insert(error);
                    continue;
                }
            };
            for warning in warnings {
                kept |= matches!(
                    warning.code,
                    IssueCode::WorkspaceProtected | IssueCode::SessionBusy
                );
                cx.emit(Event::Warning(warning));
            }
        }
        if !kept {
            self.removed = true;
        }
        failed.map_or(Ok(()), Err)
    }

    /// The quest's record and why the worktree it created holds work, when no session outside
    /// the quest works in it, so that the last of the quest's users is about to go; `None` when
    /// it may go.
    fn protected(
        &self,
        cx: &Context,
        store: &Sessions,
    ) -> Result<Option<(QuestRecord, Vec<String>)>, OpError> {
        let Some(record) = self.quest_record(store) else {
            return Ok(None);
        };
        let users = workspace_users(store, &record.id)?;
        let reasons = protection_unless_shared(cx, &record, &users, &self.sessions)?;
        Ok((!reasons.is_empty()).then_some((record, reasons)))
    }

    /// The quest's record, once it has one.
    fn quest_record(&self, store: &Sessions) -> Option<QuestRecord> {
        store.read_quest(&self.quest_id?).ok().flatten()
    }

    /// Removes the quest's record, with `lock`, and the workspace it created unless a session
    /// works in it; the lock when it stays, as a worktree that came to hold work keeps it.
    async fn remove_record(&self, cx: &Context, lock: QuestLock) -> Option<QuestLock> {
        let store = Sessions::open(cx.dirs()).ok()?;
        let record = self.quest_record(&store)?;
        match workspace::remove(cx, &store, lock, &record, Force::No).await {
            Ok(QuestRemoved::Protected { lock, .. }) => Some(lock),
            // What stays is for the next prune.
            Ok(QuestRemoved::Removed { .. }) | Err(_) => None,
        }
    }
}
