//! What a run or a resume reports when it ends, and the steps they share once a run owns a
//! session: the conversation with the harness, the session's
//! state at the end, the run's end, and `--rm`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_backend::{ExitInfo, ExitStatus};
use pandra_fs::{CancelToken, remove_tree};
use pandra_harness::{ConversationStart, SubmissionId, TurnEnd};
use pandra_package::Untrusted;
use pandra_protocol::{
    ErrorCode, Event, FinalAnswer, InteractionMode, Issue, IssueCode, Outcome, Phase, RunId,
    RunResult, RunSkills, SessionId, SessionStarted, SessionState, Usage,
};
use pandra_state::{
    SessionRecord, Sessions, WorkspaceKind, WorkspaceRecord, has_content, launch_dir,
};
use serde_json::json;

use super::answer;
use super::background::{stopped_answer, wait_for_background};
use super::children::{ChildEnding, cut_text};
use super::driver::{Denials, DriveError};
use super::headless::RunOutcome;
use super::kept::{KeptEvents, keep_events};
use super::plan::RunPlan;
use super::prepare::{PreparedRun, harness_error, start_harness};
use super::secrets::{HeldLaunch, LaunchSecrets, RunSecrets};
use super::skill_report;
use super::vm::egress::RunEgress;
use super::vm::login::LoginKeeper;
use super::{Run, RunEnd, RunOwner};
use crate::remedy::pandra_words;
use crate::session::{RemoveRefusal, remove_session_in};
use crate::{Context, Force, OpError};

/// The `session` event of the session `record` that `plan` runs, emitted by the run `run`.
pub(super) fn session_started(
    record: &SessionRecord,
    plan: &RunPlan,
    run: &RunId,
) -> SessionStarted {
    SessionStarted {
        network: plan.backend.vm().map(|vm| vm.network.session_network()),
        session_id: record.id,
        run_id: Some(*run),
        name: record.name.clone(),
        agent: record.agent.identity.to_string(),
        package_digest: record.agent.package_digest,
        harness: record.harness,
        workspace: record.workspace.path.clone(),
        backend: record.backend(),
    }
}

/// The `session` event of `started`, a session of `prepared`, which names the agent by its
/// package's name, as the run's progress lines do.
pub(super) fn session_event(prepared: &PreparedRun<'_>, started: SessionStarted) -> Event {
    Event::Session {
        started,
        package_name: prepared.plan.agent.package().manifest().name.to_string(),
    }
}

/// The exit code of a run that completed.
const EXIT_SUCCESS: u8 = 0;

/// What a shell adds to a signal's number for the exit code of a process the signal killed.
const SIGNAL_EXIT_BASE: i32 = 128;

/// What a run used before the harness reports anything: nothing is known.
const UNKNOWN_USAGE: Usage = Usage {
    input_tokens: None,
    output_tokens: None,
    cached_input_tokens: None,
    cost_usd: None,
};

/// What a run reports when it ends, gathered as it goes.
#[derive(Debug)]
pub(super) struct Report {
    pub(super) session: Option<SessionId>,
    /// Fixed once the harness's part is over; failures after it keep it.
    pub(super) outcome: Option<Outcome>,
    /// The harness's exit code, when it was seen to exit.
    pub(super) harness_exit: Option<i32>,
    pub(super) usage: Usage,
    pub(super) warnings: Vec<Issue>,
    /// The first failure; it decides the exit code.
    pub(super) error: Option<OpError>,
    pub(super) workspace_notice: Option<PathBuf>,
    /// The final answer, once the harness gave one that passed.
    pub(super) answer: Option<FinalAnswer>,
    /// The warnings and answers of a headless run since its `session` event, which its end keeps.
    pub(super) kept: Option<Arc<KeptEvents>>,
    /// The skills of the conversation active at the run's end, once the run computed them; boxed,
    /// since every run's future holds a report.
    pub(super) skills: Option<Box<RunSkills>>,
    /// A VM run's egress once its launch's secrets are set up, whose refusals the end reports.
    pub(super) egress: Option<Arc<RunEgress>>,
    /// A VM run's keeper of the host's login, whose expiry stops the run with its own error.
    keeper: Option<LoginKeeper>,
    /// Whether the run's end removed the session `session` names, which the commands that allow
    /// a refusal name, so none of them can work.
    pub(super) session_removed: bool,
    /// Whether the wait's limit stopped the harness's background work.
    pub(super) work_stopped: bool,
}

impl Report {
    pub(super) fn new() -> Self {
        Self {
            session: None,
            outcome: None,
            harness_exit: None,
            usage: UNKNOWN_USAGE,
            warnings: Vec::new(),
            error: None,
            workspace_notice: None,
            answer: None,
            kept: None,
            skills: None,
            egress: None,
            keeper: None,
            session_removed: false,
            work_stopped: false,
        }
    }

    /// Records `error`, unless an earlier failure is recorded; a run that the keeper of its host
    /// login stopped records the keeper's error in place of the stop.
    pub(super) fn fail(&mut self, error: OpError) {
        let error = self.in_place_of_stop(error);
        self.error.get_or_insert(error);
    }

    /// The keeper's `vm_login_expired` in place of `error` when `error` is the interruption the
    /// keeper's stop of the run caused; `error` otherwise.
    pub(super) fn in_place_of_stop(&self, error: OpError) -> OpError {
        if error.code() != ErrorCode::Interrupted {
            return error;
        }
        self.take_login_error().unwrap_or(error)
    }

    /// The `vm_login_expired` error of the keeper of the host's login, when its expiry stopped
    /// the run: a TUI run's stop ends its harness without an error of its own to replace.
    pub(super) fn take_login_error(&self) -> Option<OpError> {
        self.keeper.as_ref().and_then(LoginKeeper::take_error)
    }

    /// Holds what a VM run's launch set up until the run's end: its egress, whose refusals the
    /// end lists on every path once the launch began, and its keeper, whose expiry stops the run
    /// through `stop`.
    pub(super) fn hold_launch(&mut self, held: HeldLaunch, stop: &CancelToken) {
        if let Some(keeper) = &held.keeper {
            keeper.watch(stop.clone());
        }
        self.egress = held.egress;
        self.keeper = held.keeper;
    }

    /// Fixes the outcome from the failures so far: a record that cannot be written after the
    /// harness ended fails the run's exit code but not the outcome the harness gave.
    fn settle(&mut self) -> Outcome {
        *self
            .outcome
            .get_or_insert_with(|| outcome_of(self.error.as_ref()))
    }

    /// The run's exit code: Pandra's own when it failed, else the harness's for a TUI run, whose
    /// command exits as the harness did, else 0.
    pub(super) fn exit_code(&self, interaction: InteractionMode) -> i32 {
        let own = self.error.as_ref().map_or(EXIT_SUCCESS, OpError::exit_code);
        match (interaction, self.harness_exit) {
            (InteractionMode::Tui, Some(harness)) if own == EXIT_SUCCESS => harness,
            _ => i32::from(own),
        }
    }

    /// The events that end the run: the warnings, the error, and the result.
    pub(super) fn closing_events(&self, cx: &Context) -> Vec<Event> {
        let (mut events, result) = self.closing(cx);
        events.push(Event::Result(result));
        events
    }

    /// The warnings and the error that end the run, and its result.
    fn closing(&self, cx: &Context) -> (Vec<Event>, RunResult) {
        let error = self.error.clone().map(|error| {
            if cx.session_steps() {
                error
            } else {
                without_runs(cx, error)
            }
        });
        let events = self
            .warnings
            .iter()
            .cloned()
            .map(Event::Warning)
            .chain(error.map(|error| Event::Error(error.to_error_object())))
            .collect();
        let result = RunResult {
            session_id: self.session,
            outcome: self
                .outcome
                .unwrap_or_else(|| outcome_of(self.error.as_ref())),
            exit_code: self.exit_code(InteractionMode::Headless),
            usage: self.usage,
            skills: self.skills.as_deref().cloned(),
            refused_beyond_limit: self
                .egress
                .as_ref()
                .map_or(0, |egress| egress.refused_beyond_limit()),
        };
        (events, result)
    }

    /// How the run ended, as its parent run is told when it is a detached child: the outcome and
    /// exit code of its result, and the start of its answer, as `session wait` prints it, or of
    /// its error's message when it failed without one.
    pub(super) fn ending_for_parent(&self, cx: &Context) -> ChildEnding {
        let (_, result) = self.closing(cx);
        // The answer the run kept, as `session wait` prints it, even when the run failed after it.
        let answer = self.answer.as_ref().and_then(|answer| {
            answer
                .text
                .clone()
                .or_else(|| answer.data.as_ref().map(ToString::to_string))
        });
        let text = answer.or_else(|| {
            self.error
                .as_ref()
                .filter(|_| result.outcome == Outcome::Failed)
                .map(|error| error.to_error_object().message)
        });
        let (text, text_bytes) = text.as_deref().map(cut_text).unzip();
        ChildEnding {
            outcome: result.outcome,
            exit_code: Some(result.exit_code),
            text,
            text_bytes: text_bytes.unwrap_or_default(),
        }
    }

    /// Emits the warnings, the error, and the result, and returns the outcome.
    pub(super) fn conclude(self, cx: &Context) -> RunOutcome {
        let (events, result) = self.closing(cx);
        for event in events {
            cx.emit(event);
        }
        cx.emit(Event::Result(result.clone()));
        RunOutcome {
            result,
            refused: self.egress.as_ref().map_or_else(Vec::new, |egress| {
                let mut refused = egress.refused_destinations();
                if self.session_removed {
                    for destination in &mut refused {
                        destination.allow_command = None;
                    }
                }
                refused
            }),
            session_removed: self.session_removed,
            workspace_notice: self.workspace_notice,
            // A failure after the harness answered leaves no answer: the run did not complete.
            answer: self.answer.filter(|_| self.error.is_none()),
        }
    }
}

/// The outcome of a run that failed with `error`, or completed without one.
fn outcome_of(error: Option<&OpError>) -> Outcome {
    match error {
        None => Outcome::Completed,
        Some(error) if error.code() == ErrorCode::Interrupted => Outcome::Interrupted,
        Some(_) => Outcome::Failed,
    }
}

/// Launches the harness of `session` for `conversation`, hands it the plan's prompt, and ends
/// it, keeping in `report` what the harness did. With an output schema, the answer is validated
/// before it is reported: an answer that does not match fails the run, whose outcome is
/// `failed` although the harness completed its turn.
pub(super) async fn converse(
    cx: &Context,
    run: &mut Run,
    session: &SessionId,
    prepared: &PreparedRun<'_>,
    conversation: ConversationStart,
    secrets: RunSecrets,
    report: &mut Report,
) -> Result<(), OpError> {
    let plan = prepared.plan;
    let submission = SubmissionId::from_random_bytes(pandra_fs::random_bytes()?);
    // Lives until the harness is reaped or stopped on an error; dropping it stops the proxy.
    let LaunchSecrets {
        configured,
        additions,
        proxy: _proxy,
        held,
    } = secrets.launch(cx, prepared, run.session(session)).await?;
    report.hold_launch(held, run.control().stop_token());
    let mut controller = start_harness(
        cx,
        run,
        session,
        prepared,
        conversation.clone(),
        configured,
        additions,
    )
    .await?;
    cx.emit(Event::Progress {
        phase: Phase::Running,
        subject: Some(plan.agent.package().manifest().name.to_string()),
    });
    // Messages sent while the run prepared wait in the inbox until the prompt is written; the
    // calls left in it when the turns end are dropped with it, before the harness is closed.
    if let Some(inbox) = run.take_inbox() {
        controller.set_inbox(inbox, plan.harness.adapter.literal_prompts());
    }
    answer::check_answers(cx, &mut controller, plan, run, session)?;
    let mut submitted = controller
        .submit(
            cx,
            run,
            session,
            submission,
            &plan.prompt,
            &CancelToken::new(),
        )
        .await;
    let sign_in = controller.sign_in();
    // Every turn of the prompt and its messages counts, also those that ended before a failure
    // without a turn of its own.
    if let Some(usage) = submitted
        .as_ref()
        .map_or_else(DriveError::turn, Some)
        .map(|turn| turn.usage)
        .or_else(|| controller.ended_usage())
    {
        report.usage = usage;
    }
    // Only a completed turn waits for the harness's background work; the run then ends with the
    // last turn.
    submitted = match submitted {
        Ok(turn) if turn.outcome == Outcome::Completed => {
            let schema = plan.output_schema.as_ref();
            let waited =
                wait_for_background(cx, &mut controller, run, session, schema, turn, report).await;
            answer::remind(cx, &mut controller, plan, (run, session), waited, report).await
        }
        other => other,
    };
    controller.settle_unread();
    // Nothing is denied during the close, which only drains the harness's output.
    let denied =
        (controller.denials().count() > 0).then(|| permission_denied(controller.denials()));
    let unread = controller.unread();
    // Under an output schema, the answer is the latest any turn gave that the schema accepts.
    if let Ok(turn) = &mut submitted
        && turn.outcome == Outcome::Completed
        && let Some(accepted) = controller.accepted()
    {
        turn.structured = Some(accepted.clone());
    }
    let turn = match &submitted {
        Ok(turn) => Some(turn),
        Err(error) => error.turn(),
    };
    let completed = turn.is_some_and(|turn| turn.outcome == Outcome::Completed);
    let turn_outcome = turn.map(|turn| turn.outcome);
    // The answer goes out now, before the harness is closed: the close may take its whole
    // grace, and an interrupt during it must find the answer already given. The text of a turn
    // that did not complete is never an answer.
    if let Some(turn) = turn.filter(|_| completed) {
        match final_answer(plan, turn) {
            Ok(answer) => {
                report.answer = Some(answer.clone());
                cx.emit(Event::Answer(answer));
            }
            Err(mismatch) => report.fail(stopped_answer(cx, report, mismatch)),
        }
    }
    let closed = controller.close(cx).await;
    let (end, failure) = match (submitted, closed) {
        (Ok(_), Ok(end)) if completed => (Some(end), None),
        (Ok(turn), Ok(end)) => (
            Some(end.clone()),
            Some(DriveError::failed_turn(turn, Some(end))),
        ),
        (Ok(_), Err(error)) | (Err(error), _) => (error.end().cloned(), Some(error)),
    };
    report.harness_exit = end.map(|end| exit_code_of(&end.exit));
    report.warnings.extend(denied);
    report
        .warnings
        .extend(unread_warning(unread, failure.as_ref(), turn_outcome));
    match failure {
        None => Ok(()),
        Some(failure) => Err(harness_error(failure, plan, &conversation, sign_in)),
    }
}

/// The final answer of the completed `turn`: its text and structured answer, or with an output
/// schema the structured answer the schema validated.
///
/// # Errors
///
/// `output_schema_mismatch` when the answer does not match the plan's output schema.
pub(super) fn final_answer(plan: &RunPlan, turn: &TurnEnd) -> Result<FinalAnswer, OpError> {
    match &plan.output_schema {
        None => Ok(FinalAnswer {
            text: turn.answer.clone(),
            data: turn.structured.clone(),
        }),
        Some(planned) => planned
            .validator
            .check(turn.structured.as_ref(), turn.answer.as_deref())
            .map(|data| FinalAnswer {
                text: None,
                data: Some(data),
            }),
    }
}

/// The warning that `unread` messages the harness took were not read, as the run ended with
/// `failure` or its last turn's `outcome`.
fn unread_warning(
    unread: usize,
    failure: Option<&DriveError>,
    outcome: Option<Outcome>,
) -> Option<Issue> {
    if unread == 0 {
        return None;
    }
    let ended = match (failure, outcome) {
        (_, Some(outcome)) => outcome,
        (Some(failure), None) if failure.is_interrupted() => Outcome::Interrupted,
        _ => Outcome::Failed,
    };
    Some(messages_not_read(unread, ended))
}

/// The exit code a run record keeps for a harness that ended as `exit`: its own, or 128 plus the
/// signal that killed it, as a shell reports it.
pub(super) fn exit_code_of(exit: &ExitInfo) -> i32 {
    match exit.status {
        ExitStatus::Code(code) => code,
        ExitStatus::Signal(signal) => SIGNAL_EXIT_BASE.saturating_add(signal),
    }
}

/// The warning that the harness's permission system refused the tool calls `denials` counts,
/// which nobody can approve in a headless run.
fn permission_denied(denials: &Denials) -> Issue {
    // Each tool once, in the order first denied; the details keep every call kept.
    let mut tools: Vec<String> = Vec::new();
    for tool in denials.kept() {
        let tool = Untrusted(tool).to_string();
        if !tools.contains(&tool) {
            tools.push(tool);
        }
    }
    let count = denials.count();
    let calls = if count == 1 { "call" } else { "calls" };
    Issue {
        code: IssueCode::PermissionDenied,
        message: format!(
            "the harness's permission checks refused {count} tool {calls} that nobody can approve in a headless run: {}",
            tools.join(", ")
        ),
        details: Some(json!({ "tools": denials.kept() })),
    }
}

/// The warning that `count` messages the harness took were not read, because its last turn ended
/// as `ended` first or the harness left them queued.
fn messages_not_read(count: usize, ended: Outcome) -> Issue {
    Issue {
        code: IssueCode::MessagesNotRead,
        message: if ended == Outcome::Completed {
            format!(
                "{count} message(s) the harness took were not read: the harness left them queued when the turn ended; resume the session with them"
            )
        } else {
            format!(
                "{count} message(s) the harness took were not read, because the turn ended as {}; resume the session with them",
                ended.as_str()
            )
        },
        details: Some(json!({ "count": count })),
    }
}

/// Marks `session` as `active` once its harness named the conversation: a session stays
/// `creating` only until then.
pub(super) fn mark_active(cx: &Context, run: &mut Run, session: &SessionId) -> Result<(), OpError> {
    if run.session(session).state == SessionState::Creating {
        run.update_session(cx, session, |record| record.state = SessionState::Active)?;
    }
    Ok(())
}

/// Records `session` as resumable when the transcript recorded as its conversation exists, as a
/// harness stopped mid-turn leaves it without reporting that it stored the conversation.
pub(super) fn mark_resumable(
    cx: &Context,
    run: &mut Run,
    session: &SessionId,
) -> Result<(), OpError> {
    let record = run.session(session);
    let transcript = record
        .conversation
        .as_ref()
        .and_then(|conversation| conversation.path.as_deref())
        .is_some_and(|path| fs::symlink_metadata(path).is_ok_and(|found| found.is_file()));
    if transcript && !record.resumable {
        run.update_session(cx, session, |record| record.resumable = true)?;
    }
    Ok(())
}

/// Ends `run`, which `owner` started as the run `run_id`, with what `report` gathered: the
/// outcome is settled, every session the run took is marked resumable when its transcript is
/// there, the run's records are finished, and the launch's private files removed. Returns the
/// workspace of the launch session, for `--rm` and the notice.
///
/// # Errors
///
/// The record that could not be written when the run ended; every other step was still done.
pub(super) fn end_run(
    cx: &Context,
    mut run: Run,
    owner: RunOwner,
    run_id: &RunId,
    report: &mut Report,
) -> Result<Option<WorkspaceRecord>, OpError> {
    let outcome = report.settle();
    // Every session the run took, such as those a TUI's conversation switches created, and the
    // launch session even when the run's record could not name it.
    let mut taken = run.record().sessions_activated.clone();
    taken.extend(report.session.filter(|launch| !taken.contains(launch)));
    for session in &taken {
        if let Err(error) = mark_resumable(cx, &mut run, session) {
            report.fail(error);
        }
    }
    // A session in a quest's workspace has no notice of its own: the quest gives one.
    let workspace = report
        .session
        .map(|session| run.session(&session))
        .filter(|record| record.workspace_quest.is_none())
        .map(|record| record.workspace.clone());
    let (skills, session_skills) = skill_report::end_skills(cx, &run, report.session);
    report.skills = skills.map(Box::new);
    keep_events(cx, run_id, report);
    let exit_code = report.exit_code(run.record().interaction);
    let finished = run.finish(
        cx,
        RunEnd {
            outcome,
            exit_code: Some(exit_code),
            usage: report.usage,
            skills: session_skills,
        },
    );
    // Its files were for the harness's start. Best effort: it is private to the user, and a
    // leftover in tmp/ belongs to nothing.
    let _ = remove_tree(&launch_dir(cx.dirs().data_dir(), run_id));
    drop(owner);
    finished?;
    Ok(workspace)
}

/// Removes `session` once the run released it, as `--rm` asks; a session that has to stay is a
/// warning.
pub(super) async fn remove(
    cx: &Context,
    session: &SessionId,
    workspace: Option<&WorkspaceRecord>,
    fallback_root: &Path,
    report: &mut Report,
) {
    match remove_or_keep(cx, session, fallback_root).await {
        Ok((warnings, kept)) => {
            report.warnings.extend(warnings);
            if report.session == Some(*session) {
                report.session_removed = kept.is_none();
            }
            if let Some(kept) = kept {
                report.warnings.push(kept);
                // The session stays with its work, so the user is told where it is.
                report.workspace_notice = workspace.and_then(notice);
            }
        }
        Err(error) => report.fail(error),
    }
}

/// Removes each of `created`, the sessions an invocation created, that has no conversation to
/// resume once its run ended, as `--rm` would remove it: nothing could ever continue it.
pub(super) async fn remove_without_conversation(
    cx: &Context,
    created: &[SessionId],
    fallback_root: &Path,
    report: &mut Report,
) {
    for session in created {
        if !without_conversation(cx, session) {
            continue;
        }
        // The user asked for no removal, so a session that has to stay, as one whose worktree
        // may hold work, stays `unavailable` without a warning.
        match remove_or_keep(cx, session, fallback_root).await {
            Ok((warnings, kept)) => {
                report.warnings.extend(warnings);
                // Another session of a TUI run goes without taking the commands that name the
                // run's own.
                if report.session == Some(*session) {
                    report.session_removed = kept.is_none();
                }
            }
            Err(error) => report.fail(error),
        }
    }
}

/// Whether the released `session` has no conversation to resume, so it reads `unavailable`; a
/// record that cannot be read keeps the session.
fn without_conversation(cx: &Context, session: &SessionId) -> bool {
    Sessions::open(cx.dirs())
        .ok()
        .and_then(|sessions| sessions.read(session).ok().flatten())
        .is_some_and(|record| record.state == SessionState::Unavailable)
}

/// Removes `session` once its run released it, as [`remove`] does: the warnings of the removal,
/// with a kept session's among them.
///
/// # Errors
///
/// The removal's error when it failed part way.
pub(crate) async fn remove_released(
    cx: &Context,
    session: &SessionId,
    fallback_root: &Path,
) -> Result<Vec<Issue>, OpError> {
    let (mut warnings, kept) = remove_or_keep(cx, session, fallback_root).await?;
    warnings.extend(kept);
    Ok(warnings)
}

/// The warnings of removing `session`, and the warning of a session that has to stay.
async fn remove_or_keep(
    cx: &Context,
    session: &SessionId,
    fallback_root: &Path,
) -> Result<(Vec<Issue>, Option<Issue>), OpError> {
    let kept = |code, why: String| Issue {
        code,
        message: format!("session {session} was kept: {why}"),
        details: Some(json!({ "session_id": session })),
    };
    let warning = match remove_session_in(cx, session, Force::No, fallback_root).await {
        Ok(removed) => return Ok((removed.warnings, None)),
        Err(RemoveRefusal::Protected { reasons }) => {
            kept(IssueCode::WorkspaceProtected, reasons.join("; "))
        }
        Err(RemoveRefusal::Busy { .. }) => kept(
            IssueCode::SessionBusy,
            format!("another process holds it; `pandra session remove {session}` removes it later"),
        ),
        Err(RemoveRefusal::NotFound) => return Ok((Vec::new(), None)),
        Err(RemoveRefusal::Failed(error) | RemoveRefusal::Unreadable(error)) => return Err(error),
    };
    Ok((Vec::new(), Some(warning)))
}

/// The generated workspace of a session, a worktree included, when the agent left something in
/// it.
pub(crate) fn notice(workspace: &WorkspaceRecord) -> Option<PathBuf> {
    let path = PathBuf::from(&workspace.path);
    let generated = matches!(
        workspace.kind,
        WorkspaceKind::Generated | WorkspaceKind::Worktree(_)
    );
    // Only a line on the terminal depends on it, so a workspace that cannot be read has none.
    (generated && has_content(&path).unwrap_or(false)).then_some(path)
}

/// `error` without the steps that run `pandra run`, `pandra resume`, or `pandra guild run`, which
/// an ACP client and a quest's run take no command line for.
pub(crate) fn without_runs(cx: &Context, error: OpError) -> OpError {
    let pandra = pandra_words(cx);
    error.retain_remediation(|step| {
        // A step may set variables first, as `env NAME=VALUE pandra run ...`.
        let args = match step.command.args() {
            [env, rest @ ..] if env == "env" => {
                let at = rest.iter().position(|word| !word.contains('='));
                &rest[at.unwrap_or(rest.len())..]
            }
            args => args,
        };
        let rest = args.strip_prefix(pandra.as_slice()).unwrap_or_default();
        let command: Vec<&str> = rest.iter().take(2).map(String::as_str).collect();
        !matches!(command[..], ["run" | "resume", ..] | ["guild", "run"])
    })
}

/// The usage of two turns together; a figure either turn did not report is unknown.
pub(crate) fn add_usage(total: Usage, turn: Usage) -> Usage {
    let add = |a: Option<u64>, b: Option<u64>| a.zip(b).map(|(a, b)| a.saturating_add(b));
    Usage {
        input_tokens: add(total.input_tokens, turn.input_tokens),
        output_tokens: add(total.output_tokens, turn.output_tokens),
        cached_input_tokens: add(total.cached_input_tokens, turn.cached_input_tokens),
        cost_usd: total.cost_usd.zip(turn.cost_usd).map(|(a, b)| a + b),
    }
}

#[cfg(test)]
mod tests;
