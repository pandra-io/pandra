//! The steps a run takes the same way whether it is headless, a resume, the TUI, or an ACP
//! conversation: the build's warnings and the session it takes or creates. The start of the run
//! once everything is checked is shared by all but the ACP conversation, which begins its run
//! itself because it binds the client's servers partway through. Each entry point calls them in
//! its own order, between the checks and the cleanup that are its own.

use std::path::Path;

use pandra_protocol::{Event, InteractionMode, RunGuildLabel, RunId, SessionStarted};
use pandra_state::{SessionLock, SessionRecord, Sessions};

use super::plan::RunPlan;
use super::preflight::Agent;
use super::prepare::{PreparedRun, prepare_assets};
use super::report::{Report, session_event, session_started};
use super::vm::disk::create_vm_session;
use super::vm::lifecycle::{announce_vm, ready_vm};
use super::{Run, RunOwner, read_idle};
use crate::session::{check_home_free, lock_for_resume, no_conversation};
use crate::{Context, OpError};

/// Reports the warnings the build of a project's agent gave, which only a built agent has.
pub(super) fn warn_built(cx: &Context, plan: &RunPlan) {
    if let Agent::Built(built, _) = &plan.agent {
        for warning in &built.warnings {
            cx.emit(Event::Warning(warning.clone()));
        }
    }
}

/// Prepares the assets of `plan` and readies its VM, then starts the run's owner and begins the run
/// `run_id` as `interaction`, labeled `guild`; the owner's control socket falls back to a
/// directory under `fallback_root`. Nothing is recorded until the assets are ready.
pub(super) async fn begin_run<'a>(
    cx: &Context,
    plan: &'a RunPlan,
    run_id: RunId,
    interaction: InteractionMode,
    guild: Option<RunGuildLabel>,
    fallback_root: &Path,
) -> Result<(PreparedRun<'a>, RunOwner, Run), OpError> {
    let mut prepared = prepare_assets(cx, plan)?;
    ready_vm(cx, &mut prepared).await?;
    let owner = RunOwner::start_in(cx, fallback_root)?;
    let run = Run::begin(
        cx,
        &owner,
        run_id,
        interaction,
        plan.ancestry,
        plan.nested,
        guild,
    )?;
    Ok((prepared, owner, run))
}

/// Takes the lock of the session `selected` names for a resume, and returns it with the record
/// read under it, refused unless the session is idle and no other run uses its home or VM disk.
pub(super) fn take_idle(
    cx: &Context,
    selected: &SessionRecord,
) -> Result<(SessionLock, SessionRecord), OpError> {
    let lock = lock_for_resume(cx, selected)?;
    // Only the record read under the lock says what the session is now.
    let record = read_idle(cx, &Sessions::open(cx.dirs())?, &lock)?;
    // A home, or a VM disk, another run uses is refused before anything is begun.
    check_home_free(cx, &record)?;
    Ok((lock, record))
}

/// The harness's ID of the conversation the session of `record` recorded, which a resume
/// continues.
pub(super) fn recorded_conversation(
    cx: &Context,
    record: &SessionRecord,
) -> Result<String, OpError> {
    record
        .conversation
        .as_ref()
        .map(|conversation| conversation.id.clone())
        .ok_or_else(|| no_conversation(cx, record))
}

/// Creates the new session of `prepared` in `run`, gives it to `report`, and reports it, then
/// its VM. Returns its `session` event.
pub(super) async fn open_new_session(
    cx: &Context,
    run: &mut Run,
    prepared: &PreparedRun<'_>,
    report: &mut Report,
) -> Result<SessionStarted, OpError> {
    let session = create_vm_session(cx, run, prepared).await?;
    report.session = Some(session);
    let started = session_started(run.session(&session), prepared.plan, run.id());
    cx.emit(session_event(prepared, started.clone()));
    announce_vm(cx, run, &session, prepared)?;
    Ok(started)
}

/// Takes the session of `record` into `run` with its `lock`, gives it to `report`, and reports
/// it, then its VM. Returns its `session` event.
pub(super) fn take_session(
    cx: &Context,
    run: &mut Run,
    record: &SessionRecord,
    lock: SessionLock,
    prepared: &PreparedRun<'_>,
    report: &mut Report,
) -> Result<SessionStarted, OpError> {
    let session = record.id;
    run.activate_session(cx, &session, lock)?;
    report.session = Some(session);
    let started = session_started(record, prepared.plan, run.id());
    cx.emit(session_event(prepared, started.clone()));
    announce_vm(cx, run, &session, prepared)?;
    Ok(started)
}
