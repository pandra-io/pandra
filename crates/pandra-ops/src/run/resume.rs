//! The resume: one more prompt to an idle session's harness, in the conversation it left.
//!
//! The session is selected and its lock taken first, so that a session another process uses is
//! never resumed and never traded for another one; then everything is checked as for a run, with
//! the session's own package and workspace, and the options of this invocation only. The run
//! takes the session, launches the harness on the conversation the session recorded, hands it the
//! prompt, and ends as a run does. A harness that no longer has the conversation leaves the
//! session `unavailable`, so that nothing pretends it continued.

use std::path::Path;

use pandra_harness::ConversationStart;
use pandra_protocol::{ErrorCode, InteractionMode, SessionId};
use pandra_state::{SOCKET_FALLBACK_ROOT, SessionLock, SessionRecord};

use super::detach::hand_over;
use super::headless::{RunOutcome, conclude_for_parent};
use super::kept::keeping_events;
use super::link::{ParentLink, reserve_place};
use super::opening::{begin_run, recorded_conversation, take_idle, take_session};
use super::preflight::preflight_resume;
use super::prepare::PreparedRun;
use super::report::{Report, converse, end_run, mark_resumable, notice};
use super::sandbox::refuse_unwritable;
use super::secrets::{RunSecrets, prepare_secrets};
use super::vm::start::stop_vm;
use super::{OutputSchemaSource, PromptChoice, Run, allocate_run_id};
use super::{PreflightMode, Repeated};
use crate::run::vm::network::refuse_conflicting_publish;
use crate::session::{SessionChoice, select_session, stop_leftover_harness};
use crate::{Context, OpError};

/// The explicit prompt required to continue a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumePrompt {
    /// The text supplied with `--prompt`.
    Text(String),
    /// Standard input bytes, checked for size and UTF-8 during preflight.
    Stdin(Vec<u8>),
}

impl From<ResumePrompt> for PromptChoice {
    fn from(prompt: ResumePrompt) -> Self {
        match prompt {
            ResumePrompt::Text(text) => Self::Text(text),
            ResumePrompt::Stdin(bytes) => Self::Stdin(bytes),
        }
    }
}

/// What `resume` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeRequest {
    /// Which session to continue.
    pub session: SessionChoice,
    /// Where the prompt comes from; one is required.
    pub prompt: ResumePrompt,
    /// The JSON Schema the final answer must match: a file (`--output-schema`), or a quest
    /// step's schema.
    pub output_schema: Option<OutputSchemaSource>,
    /// How the run talks to the harness.
    pub interaction: InteractionMode,

    /// The invocation settings shared by new runs and resumes.
    pub options: super::RunOptions,
}

/// Resumes the session `request` names with one prompt.
///
/// Every failure, even one before anything starts, is reported as an `error` event, and the
/// `result` event always comes last; so nothing is returned but the outcome, as for a run.
pub async fn resume(cx: &Context, request: ResumeRequest) -> RunOutcome {
    resume_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// Resumes the session as [`resume`] does, with the run owner's control socket falling back to a
/// directory under `fallback_root`, as [`RunOwner::start_in`](super::RunOwner::start_in) puts
/// it for tests.
pub async fn resume_in(cx: &Context, request: ResumeRequest, fallback_root: &Path) -> RunOutcome {
    let mut report = Report::new();
    let mut selected_session = None;
    let mut link = None;
    if let Err(error) = Box::pin(execute(
        cx,
        request,
        fallback_root,
        &mut report,
        (&mut selected_session, &mut link),
    ))
    .await
    {
        report.fail(error);
    }
    // Reporting a selected session does not mean the run activated it.
    report.session = report.session.or(selected_session);
    conclude_for_parent(cx, report, link).await
}

/// The whole resume: the session and its lock, the checks, the assets, the run, the harness, and
/// the run's end. Failures once the run began are in `report`, since the run still finishes.
async fn execute(
    cx: &Context,
    request: ResumeRequest,
    fallback_root: &Path,
    report: &mut Report,
    (selected_session, link): (&mut Option<SessionId>, &mut Option<ParentLink>),
) -> Result<(), OpError> {
    // Selecting and locking the session write the data directory, which a sandbox can keep the
    // run from writing.
    refuse_unwritable(cx)?;
    // The arguments alone decide this refusal, before the session is selected or locked.
    refuse_conflicting_publish(&request.options.vm.publish)?;
    let run_id = allocate_run_id()?;
    let selected = select_session(
        cx,
        &request.session,
        Repeated {
            mode: PreflightMode::Run,
            permission: request.options.permission,
        },
    )?;
    *selected_session = Some(selected.id);
    let (lock, record) = take_idle(cx, &selected)?;
    let native = recorded_conversation(cx, &record)?;
    // Taken before the preflight consumes the request.
    let guild = request.options.guild.clone();
    let plan = preflight_resume(cx, request, &record, &run_id).await?;
    // Before anything is prepared or begun, so a parent run that refuses the child leaves the
    // session as it was.
    *link = reserve_place(cx, plan.ancestry.parent_run, &run_id, fallback_root).await?;
    // Before anything is prepared or begun, so a secret that cannot be read, or a credential
    // with nowhere to go, leaves the session as it was.
    let run_secrets = prepare_secrets(cx, &plan).await;
    // A parent run that ended while the secrets were read has interrupted the child, whatever
    // the reading gave.
    cx.cancel().check()?;
    let run_secrets = run_secrets?;
    let (prepared, owner, mut run) = begin_run(
        cx,
        &plan,
        run_id,
        InteractionMode::Headless,
        guild,
        fallback_root,
    )
    .await?;
    let conversation = ConversationStart::Resume {
        session: record.id,
        native,
    };
    let continued = with_session(
        cx,
        &mut run,
        &record,
        lock,
        (prepared, run_secrets, link.as_ref()),
        conversation,
        report,
    )
    .await;
    let lost = matches!(&continued, Err(error) if error.code() == ErrorCode::SessionUnavailable);
    if let Err(error) = continued {
        report.fail(error);
    }
    // Only a session the run took can be settled; a failure before that left it as it was.
    if report.session.is_some() {
        // A harness that no longer has the conversation leaves nothing to resume, whatever
        // transcript the record names, so the session ends `unavailable`.
        let settled = if lost {
            run.update_session(cx, &record.id, |record| record.resumable = false)
        } else {
            mark_resumable(cx, &mut run, &record.id)
        };
        if let Err(error) = settled {
            report.fail(error);
        }
    }
    stop_vm(cx, &mut run).await;
    let workspace = end_run(cx, run, owner, &run_id, report)?;
    report.workspace_notice = workspace.as_ref().and_then(notice);
    Ok(())
}

/// Takes the session of `record` with its `lock`, reports it, records what the run launches from,
/// and runs its harness on `conversation`.
async fn with_session(
    cx: &Context,
    run: &mut Run,
    record: &SessionRecord,
    lock: SessionLock,
    (prepared, run_secrets, link): (PreparedRun<'_>, RunSecrets, Option<&ParentLink>),
    conversation: ConversationStart,
    report: &mut Report,
) -> Result<(), OpError> {
    let session = record.id;
    let started = take_session(cx, run, record, lock, &prepared, report)?;
    let cx = &keeping_events(cx, report);
    // Before the hand-over, while Pandra still shares its command's process group, which a
    // rewritten record must not have it stop.
    stop_leftover_harness(cx, record).await?;
    if let Some(link) = link {
        link.bind(&session, record.name.as_ref()).await?;
    }
    hand_over(cx, &started, run.id())?;
    run.set_environment(cx, &session, &prepared.environment())?;
    prepared.record(run, Some(record))?;
    // Boxed: the harness's conversation would otherwise grow every run's future.
    Box::pin(converse(
        cx,
        run,
        &session,
        &prepared,
        conversation,
        run_secrets,
        report,
    ))
    .await
}
