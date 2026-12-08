//! The TUI run: the harness's own interface on the terminal, with every conversation the user starts
//! or switches to in it kept a Pandra session.
//!
//! The run checks and prepares as a headless run does, takes its launch session (a new one, or the
//! one it resumes), and starts the harness on the terminal with the control socket and the run in
//! its environment. While the harness runs, the hooks Pandra gave it report each conversation's
//! start and ask before each turn; the run task answers them one at a time and is the only writer
//! of the run. A new conversation becomes a session that shares the launch session's home and
//! workspace, a switch back activates the session it was, and a turn in a conversation another
//! process owns, or one Pandra never recorded, is blocked before the model sees it. A stop, from the
//! control socket or a signal, is forwarded to the harness as SIGTERM. The run ends when the
//! harness exits, whose status is the command's. A harness whose interface attaches to a server of
//! its own runs the server on pipes beside it (`attach`): a server that ends first stops the
//! interface and fails the run.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use pandra_backend::{ExitInfo, StopSignal};
use pandra_fs::{Opened, open_regular_below};
use pandra_harness::{ConversationStart, LaunchArg};
use pandra_package::{ShownCommand, Untrusted};
use pandra_protocol::{
    ControlErrorCode, ControlFailure, ControlResponse, ErrorCode, Event, InstructionsMode,
    InteractionMode, Outcome, RecordedInstructions, RefusedDestination, RunId, SessionId,
    SessionState, TuiSource, TuiTurn,
};
use pandra_state::{
    EnvironmentRef, Environments, Lineage, LineageKind, LockAttempt, NativeConversation, Resource,
    SOCKET_FALLBACK_ROOT, SessionRecord, SessionVm, Sessions, is_file_in,
};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::attach::AttachedEnd;
use super::control::TUI_SOCKET_VAR;
use super::control::tui::{TuiCall, TuiRequest};
use super::driver::{DriverLimits, next_policy};
use super::opening::{
    begin_run, open_new_session, recorded_conversation, take_idle, take_session, warn_built,
};
use super::plan::RunPlan;
use super::preflight::{preflight, preflight_resume};
use super::prepare::{PreparedRun, Started, failure_steps, launch_session};
use super::report::{
    Report, end_run, exit_code_of, mark_active, notice, remove, remove_without_conversation,
};
use super::sandbox::refuse_unwritable;
use super::secrets::{LaunchSecrets, RunSecrets, prepare_secrets};
use super::vm::hooks::hook_socket;
use super::vm::start::{guest_loss, stop_vm};
use super::{
    NewPreload, NewSession, PlannedWorkspace, RemoveOnExit, ResumeRequest, Run, RunOwner,
    RunRequest, SessionPackage, allocate_run_id, allocate_session_id,
};
use super::{PreflightMode, Repeated};
use crate::policy::{POLICY_QUEUE, PolicyCall, answer_policy_call};
use crate::remedy::pandra_command;
use crate::run::vm::network::refuse_conflicting_publish;
use crate::session::{select_session, session_selector, stop_leftover_harness};
use crate::{Context, EventSink, OpError};

/// How many hook requests wait for the run task at once; more wait for their turn to be sent.
const PENDING_CALLS: usize = 16;

/// The exit code of an interface the user closed with Ctrl-C, 128 plus the number of `SIGINT`:
/// Codex has exited with it, and Claude Code dies of `SIGINT`, which the record writes the same.
const CTRL_C_EXIT: i32 = 130;

/// The longest native conversation ID the run records, in bytes; the harnesses' are UUIDs or
/// session file stems.
const MAX_NATIVE_ID_BYTES: usize = 256;

/// The exit code of a TUI command that failed before its harness exited on its own.
const EXIT_FAILURE: u8 = 1;

/// The most sessions one TUI run in a VM holds: its launch session and those its conversations
/// created or took. Each keeps its lock open, and macOS gives a process 256 descriptors by
/// default, which the run's sockets, pipes, and files share. A host run has no such bound.
const MAX_TUI_SESSIONS: usize = 64;

/// How a TUI command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiOutcome {
    /// The command's exit code: the harness's own, 128 plus the signal that ended it, or the
    /// exit code of Pandra's error.
    pub exit_code: u8,
    /// The generated workspace the agent left files in, for the `Workspace:` field; `None` when
    /// it is empty, when the agent worked in a directory of the user's, and when it was removed
    /// with its sessions, by `--rm` or because they never had a conversation.
    pub workspace_notice: Option<PathBuf>,
    /// How to resume the session the interface last worked in, when it can be: the lines that
    /// follow the workspace's, so they are the last on the screen.
    pub resume: Option<Vec<String>>,
    /// The destinations a VM run's network refused, as [`RunOutcome::refused`](crate::RunOutcome)
    /// has them; empty for a host run.
    pub refused: Vec<RefusedDestination>,
    /// How many more destinations the run refused than `refused` lists.
    pub refused_beyond_limit: u64,
    /// Whether the run's session was removed at its end, so no command names it.
    pub session_removed: bool,
}

/// Runs the agent of `request`, whose interaction is the TUI, on the terminal, as the module says.
pub async fn run_tui(cx: &Context, request: RunRequest) -> TuiOutcome {
    run_tui_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// Runs the TUI as [`run_tui`] does, with the control socket's fallback directory under
/// `fallback_root`, so that tests never write outside their own directories.
pub async fn run_tui_in(cx: &Context, request: RunRequest, fallback_root: &Path) -> TuiOutcome {
    let mut report = Report::new();
    let planned = async {
        refuse_unwritable(cx)?;
        let run_id = allocate_run_id()?;
        let session = allocate_session_id()?;
        let plan = Box::pin(preflight(cx, &request, &run_id, &session)).await?;
        Ok::<_, OpError>((run_id, plan))
    }
    .await;
    let mut last = None;
    match planned {
        Ok((run_id, plan)) => {
            match Box::pin(execute_run(
                cx,
                &request,
                run_id,
                &plan,
                fallback_root,
                &mut report,
            ))
            .await
            {
                Ok(session) => last = session,
                Err(error) => report.fail(error),
            }
        }
        Err(error) => report.fail(error),
    }
    conclude(cx, report, last)
}

/// Resumes the session of `request`, whose interaction is the TUI, on the terminal, as the module
/// says; the prompt is sent only when the request gives one.
pub async fn resume_tui(cx: &Context, request: ResumeRequest) -> TuiOutcome {
    Box::pin(resume_tui_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT))).await
}

/// Resumes in the TUI as [`resume_tui`] does, with the control socket's fallback directory under
/// `fallback_root`.
pub async fn resume_tui_in(
    cx: &Context,
    request: ResumeRequest,
    fallback_root: &Path,
) -> TuiOutcome {
    let mut report = Report::new();
    let resumed = match refuse_unwritable(cx) {
        // Boxed: a resume's plan makes its future large.
        Ok(()) => Box::pin(execute_resume(cx, request, fallback_root, &mut report)).await,
        Err(error) => Err(error),
    };
    let last = resumed.unwrap_or_else(|error| {
        report.fail(error);
        None
    });
    conclude(cx, report, last)
}

/// Reports how the run ended, and returns the command's exit code, the workspace to name, and how
/// to resume `last`, the session the interface last worked in, when it can be: the harness's own
/// resume commands, printed just before, reach neither the session's home nor its runtime.
fn conclude(cx: &Context, report: Report, last: Option<SessionId>) -> TuiOutcome {
    let exit_code = u8::try_from(report.exit_code(InteractionMode::Tui)).unwrap_or(EXIT_FAILURE);
    let concluded = report.conclude(cx);
    let resume = last.and_then(|id| resumable(cx, &id)).map(|record| {
        let command = pandra_command(cx, ["resume", &session_selector(&record), "--tui"]);
        vec![
            "To resume this session:".to_owned(),
            format!("  {}", ShownCommand(command.render())),
        ]
    });
    TuiOutcome {
        exit_code,
        workspace_notice: concluded.workspace_notice,
        resume,
        refused: concluded.refused,
        refused_beyond_limit: concluded.result.refused_beyond_limit,
        session_removed: concluded.session_removed,
    }
}

/// The record of `id` when the session is still there and idle, so `resume` can take it.
fn resumable(cx: &Context, id: &SessionId) -> Option<SessionRecord> {
    let record = Sessions::open(cx.dirs()).ok()?.read(id).ok()??;
    (record.state == SessionState::Idle).then_some(record)
}

/// Creates the launch session of a new TUI run and runs its harness, then removes the sessions it
/// created with `--rm`. Returns the session the interface last worked in.
async fn execute_run(
    cx: &Context,
    request: &RunRequest,
    run_id: RunId,
    plan: &RunPlan,
    fallback_root: &Path,
    report: &mut Report,
) -> Result<Option<SessionId>, OpError> {
    warn_built(cx, plan);
    // Before anything is prepared or begun, so a secret that cannot be read, or a credential
    // with nowhere to go, leaves nothing behind.
    let run_secrets = prepare_secrets(cx, plan).await?;
    let (prepared, owner, mut run) = begin_run(
        cx,
        plan,
        run_id,
        InteractionMode::Tui,
        request.options.guild.clone(),
        fallback_root,
    )
    .await?;
    let started = async {
        let session = open_new_session(cx, &mut run, &prepared, report)
            .await?
            .session_id;
        prepared.record(&mut run, None)?;
        run.make_workspace(cx, &session)?;
        let conversation = ConversationStart::New { session };
        drive(
            cx,
            &owner,
            &mut run,
            &prepared,
            conversation,
            run_secrets,
            report,
        )
        .await
    }
    .await;
    if let Err(error) = started {
        report.fail(error);
    }
    // Before the run ends, so the disk's lock is released only once the VM stopped.
    stop_vm(cx, &mut run).await;
    // Before `--rm` removes the session's home.
    warn_session_login(cx, plan, &run, report.session);
    let last = last_session(&run, report);
    let created = run.record().sessions_created.clone();
    let workspace = end_run(cx, run, owner, &run_id, report)?;
    if request.remove == RemoveOnExit::Remove {
        // The sessions share the launch session's workspace, so any of them that has to stay
        // keeps it, and the run names it.
        for session in &created {
            remove(cx, session, workspace.as_ref(), fallback_root, report).await;
        }
    } else {
        remove_without_conversation(cx, &created, fallback_root, report).await;
        // A workspace removed with its sessions has no notice, since it is gone.
        report.workspace_notice = workspace.as_ref().and_then(notice);
    }
    Ok(last)
}

/// Takes the session the request names and runs its harness on the conversation it recorded.
/// Returns the session the interface last worked in.
async fn execute_resume(
    cx: &Context,
    request: ResumeRequest,
    fallback_root: &Path,
    report: &mut Report,
) -> Result<Option<SessionId>, OpError> {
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
    let (lock, record) = take_idle(cx, &selected)?;
    let native = recorded_conversation(cx, &record)?;
    // Taken before the preflight consumes the request.
    let guild = request.options.guild.clone();
    let plan = preflight_resume(cx, request, &record, &run_id).await?;
    // Before anything is prepared or begun, so a secret that cannot be read, or a credential
    // with nowhere to go, leaves the session as it was.
    let run_secrets = prepare_secrets(cx, &plan).await?;
    let (prepared, owner, mut run) = begin_run(
        cx,
        &plan,
        run_id,
        InteractionMode::Tui,
        guild,
        fallback_root,
    )
    .await?;
    let session = record.id;
    let resumed = async {
        take_session(cx, &mut run, &record, lock, &prepared, report)?;
        stop_leftover_harness(cx, &record).await?;
        run.set_environment(cx, &session, &prepared.environment())?;
        prepared.record(&mut run, Some(&record))?;
        let conversation = ConversationStart::Resume { session, native };
        drive(
            cx,
            &owner,
            &mut run,
            &prepared,
            conversation,
            run_secrets,
            report,
        )
        .await
    }
    .await;
    if let Err(error) = resumed {
        report.fail(error);
    }
    stop_vm(cx, &mut run).await;
    warn_session_login(cx, &plan, &run, report.session);
    let last = last_session(&run, report);
    // The sessions `/new` and the like created; the resumed one is never removed.
    let created = run.record().sessions_created.clone();
    let workspace = end_run(cx, run, owner, &run_id, report)?;
    remove_without_conversation(cx, &created, fallback_root, report).await;
    report.workspace_notice = workspace.as_ref().and_then(notice);
    Ok(last)
}

/// Warns when the home of `session`, the run's launch session, holds a sign-in the user's own
/// files do not; a home that cannot be found gives no warning.
fn warn_session_login(cx: &Context, plan: &RunPlan, run: &Run, session: Option<SessionId>) {
    let Some(session) = session else {
        return;
    };
    let Ok(environments) = Environments::open(cx.dirs()) else {
        return;
    };
    let home = environments.home_dir(run.session(&session).home_id());
    super::session_login::warn(cx, plan, &home);
}

/// The session the interface last worked in, once the harness ran.
fn last_session(run: &Run, report: &Report) -> Option<SessionId> {
    report.harness_exit.and(run.record().active_session)
}

/// Starts the harness of the run's launch session on the terminal for `conversation` and answers
/// its hooks, and the policy calls of a VM with a network, until it exits. The hooks of a harness
/// in a VM reach the run through the hook socket of `owner`, which lives until the harness ended.
async fn drive(
    cx: &Context,
    owner: &RunOwner,
    run: &mut Run,
    prepared: &PreparedRun<'_>,
    conversation: ConversationStart,
    run_secrets: RunSecrets,
    report: &mut Report,
) -> Result<(), OpError> {
    let plan = prepared.plan;
    let (launch, native) = match &conversation {
        ConversationStart::New { session } => (*session, None),
        ConversationStart::Resume { session, native } => (*session, Some(native.clone())),
    };
    // What the proxy and the hooks' calls report while the harness has the terminal waits until
    // it exits, so nothing is drawn over the harness's screen.
    let held = Arc::new(HeldEvents::default());
    let quiet = cx.clone().with_events(Arc::<HeldEvents>::clone(&held));
    let LaunchSecrets {
        configured,
        additions: (servers, mut additions),
        proxy,
        held: vm_held,
    } = run_secrets
        .launch(&quiet, prepared, run.session(&launch))
        .await?;
    report.hold_launch(vm_held, run.control().stop_token());
    let (handler, calls) = mpsc::channel(PENDING_CALLS);
    run.control().set_tui_handler(handler);
    // The hooks name the run by `PANDRA_RUN_ID`, which every harness gets. In a VM, the launch
    // names the guest's end of the forward to the hook socket instead of the control socket.
    let _hooks = if plan.backend.vm().is_some() {
        Some(hook_socket(owner, run.id())?)
    } else {
        let socket = run.record().socket.clone().unwrap_or_default();
        additions
            .env
            .push((TUI_SOCKET_VAR.into(), LaunchArg::Text(socket.into())));
        None
    };
    let prompt = (!plan.prompt.is_empty()).then_some(plan.prompt.as_str());
    // A stop during the preparation, by a signal or through the socket, ends the run here,
    // before the harness takes the terminal.
    // The stop token is a child of the context's, so it sees both.
    run.control().stop_token().check()?;
    let started = launch_session(
        cx,
        run,
        &launch,
        prepared,
        (conversation, prompt),
        configured,
        (servers, additions),
    )
    .await?;
    let mut harness = started;
    // A VM with a network takes policy calls from here; the run's task answers them.
    let policy = run.vm().is_some_and(|vm| vm.network().is_some()).then(|| {
        let (handler, calls) = mpsc::channel(POLICY_QUEUE);
        run.control().set_policy_handler(handler);
        calls
    });
    let mut switches = Switches::new(prepared, run.session(&launch), native);
    let exit = serve(&quiet, run, &mut harness, (calls, policy), &mut switches).await;
    let finished = match harness {
        // A server that cannot be waited for, such as one whose guest was lost, leaves the client
        // running: it is killed and waited for, so the terminal's modes come back.
        Started::Attached(attached) if exit.is_err() => {
            attached.abort().await;
            Ok(())
        }
        Started::Attached(attached) => attached.finish().await,
        Started::Driven { .. } | Started::Terminal(_) => Ok(()),
    };
    drop(proxy);
    held.release(cx);
    let exit = exit?;
    if let Err(failure) = finished {
        // A server in a VM that ended because the guest was lost fails the run, as a headless
        // run's harness does.
        if let (Some(vm), Some(end)) = (run.vm(), failure.end())
            && let Some(loss) = guest_loss(vm, Ok(&end.exit)).await
        {
            return Err(loss.into_op_error());
        }
        // The record keeps the server's exit code, as a headless run's keeps the harness's.
        report.harness_exit = failure.end().map(|end| exit_code_of(&end.exit));
        return Err(failure.into_op_error(&failure_steps(plan, None)));
    }
    let stopped = exit.signalled_by_pandra || run.control().stop_token().is_cancelled();
    if stopped && let Some(expired) = report.take_login_error() {
        return Err(expired);
    }
    report.harness_exit = Some(exit_code_of(&exit));
    // With no turn to report, how the harness ended is the outcome: an interface that cannot
    // start, such as one without a terminal, exits non-zero, while one the user closes with
    // Ctrl-C ends with `CTRL_C_EXIT`.
    // A stop of the run counts even when the harness died of the same signal first, as its
    // process group gets the terminal's SIGHUP.
    report.outcome = Some(if stopped {
        Outcome::Interrupted
    } else if matches!(report.harness_exit, Some(0 | CTRL_C_EXIT)) {
        Outcome::Completed
    } else {
        Outcome::Failed
    });
    Ok(())
}

/// Answers the hooks' calls and the policy calls until the harness exits, forwarding a stop of
/// the run to it as SIGTERM, then SIGKILL when it has not exited within the grace; an attached
/// launch's server that ends first stops the client the same way, since the client would only
/// try to reconnect. A harness in a VM whose end shows the guest was lost fails the run, as in a
/// headless run.
async fn serve(
    cx: &Context,
    run: &mut Run,
    harness: &mut Started,
    (mut calls, mut policy): (mpsc::Receiver<TuiCall>, Option<mpsc::Receiver<PolicyCall>>),
    switches: &mut Switches,
) -> Result<ExitInfo, OpError> {
    let stop = run.control().stop_token().clone();
    // When SIGKILL follows the SIGTERM a stop sends, and whether it was sent.
    let mut kill_at: Option<Instant> = None;
    let mut killed = false;
    loop {
        tokio::select! {
            end = harness.wait() => {
                let lost = match (run.vm(), &end) {
                    (Some(vm), Ok(AttachedEnd::Client(exit))) => guest_loss(vm, Ok(exit)).await,
                    (Some(vm), Err(error)) => guest_loss(vm, Err(error)).await,
                    _ => None,
                };
                if let Some(loss) = lost {
                    return Err(loss.into_op_error());
                }
                let end = end.map_err(|error| {
                    OpError::new(ErrorCode::IoError, format!("cannot wait for the harness: {error}"))
                })?;
                match end {
                    AttachedEnd::Client(exit) => return Ok(exit),
                    AttachedEnd::Server if kill_at.is_none() => {
                        harness.forward(StopSignal::Term);
                        kill_at = Some(Instant::now() + DriverLimits::PRODUCTION.term_grace);
                    }
                    AttachedEnd::Server => {}
                }
            }
            () = stop.cancelled(), if kill_at.is_none() => {
                harness.forward(StopSignal::Term);
                kill_at = Some(Instant::now() + DriverLimits::PRODUCTION.term_grace);
            }
            () = sleep_until(kill_at), if kill_at.is_some() && !killed => {
                harness.forward(StopSignal::Kill);
                killed = true;
            }
            call = next_policy(policy.as_mut()), if policy.is_some() => match call {
                Some(call) => answer_policy_call(cx, run, call),
                None => policy = None,
            },
            Some(call) = calls.recv() => {
                // A turn check whose hook gave up waiting blocked its turn already, and is not
                // acted on after the fact. A start report is: the conversation exists anyway.
                if call.answer.is_closed() && matches!(call.request, TuiRequest::TurnCheck { .. }) {
                    continue;
                }
                let answer = if stop.is_cancelled() {
                    Err(failure("the run is stopping"))
                } else {
                    switches.answer(cx, run, call.request).await
                };
                // A hook that gave up waiting has nobody to answer.
                let _ = call.answer.send(answer);
            }
        }
    }
}

/// The events of a run while its harness has the terminal, kept until it exits.
#[derive(Debug, Default)]
struct HeldEvents(Mutex<Vec<Event>>);

impl HeldEvents {
    /// Emits the kept events through `cx`, in order.
    fn release(&self, cx: &Context) {
        let events = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        for event in events {
            cx.emit(event);
        }
    }
}

impl EventSink for HeldEvents {
    fn emit(&self, event: Event) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event);
    }
}

/// Waits until `deadline`; never, without one.
async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// A failed answer to a hook, with `message`, which the hook shows.
fn failure(message: &str) -> ControlFailure {
    ControlFailure {
        code: ControlErrorCode::InvalidRequest,
        message: message.to_owned(),
        server_range: None,
        client_range: None,
        error: None,
    }
}

/// What the run knows of the conversations of its TUI: the native IDs of the sessions it holds,
/// and the launch session whose home and workspace every new one shares.
struct Switches {
    /// The launch session.
    launch: SessionId,
    /// The agent environment the sessions launch from.
    environment: EnvironmentRef,
    /// The added instructions this launch passes, which a new conversation records.
    instructions: Vec<RecordedInstructions>,
    /// Whether the harness keeps a conversation's first instructions when it is resumed, so that
    /// a fork records its parent's.
    keeps_instructions: bool,
    /// The preload text this launch passes, which every new conversation keeps.
    preload: Option<NewPreload>,
    /// The native conversation of each session the run holds, once it is known.
    bound: Vec<(String, SessionId)>,
    /// The session the TUI works in now.
    active: SessionId,
    /// The launch session's disk, which every new session shares; `Some` exactly for a VM run,
    /// whose sessions are bounded by [`MAX_TUI_SESSIONS`].
    vm: Option<SessionVm>,
}

impl Switches {
    /// The conversations of a run whose launch session is `launch`, whose native conversation is
    /// `native` when the run resumes it, the one the launch recorded when the adapter names it at
    /// launch, as Claude Code's `--session-id` does, and unknown until the harness reports it
    /// otherwise.
    fn new(prepared: &PreparedRun<'_>, launch: &SessionRecord, native: Option<String>) -> Self {
        let recorded = launch
            .conversation
            .as_ref()
            .map(|conversation| conversation.id.clone());
        Self {
            launch: launch.id,
            environment: prepared.environment(),
            instructions: prepared.plan.added.recorded_instructions(),
            keeps_instructions: prepared.plan.harness.adapter.resume_keeps_instructions(
                launch.instructions_mode.unwrap_or(InstructionsMode::Append),
            ),
            preload: prepared.plan.added.preloads.kept(),
            bound: native
                .or(recorded)
                .into_iter()
                .map(|native| (native, launch.id))
                .collect(),
            active: launch.id,
            vm: launch.vm.clone(),
        }
    }

    /// Refuses a conversation the run does not hold yet once a run in a VM holds
    /// [`MAX_TUI_SESSIONS`] sessions; a host run takes every one.
    fn room(&self, run: &Run) -> Result<(), String> {
        if self.vm.is_some() && run.held_sessions() >= MAX_TUI_SESSIONS {
            return Err(format!(
                "this run holds {MAX_TUI_SESSIONS} sessions, the most one TUI run in a VM holds; start another run to work in this conversation"
            ));
        }
        Ok(())
    }

    /// The session of the run whose conversation is `native`.
    fn held(&self, native: &str) -> Option<SessionId> {
        self.bound
            .iter()
            .find(|(bound, _)| bound == native)
            .map(|(_, session)| *session)
    }

    /// Answers a hook's call as the run's bookkeeping says.
    async fn answer(
        &mut self,
        cx: &Context,
        run: &mut Run,
        request: TuiRequest,
    ) -> Result<ControlResponse, ControlFailure> {
        match request {
            TuiRequest::SessionStart {
                native_id,
                source,
                transcript_path,
            } => {
                check_native(&native_id)?;
                let session = self
                    .started(cx, run, &native_id, source, transcript_path.as_deref())
                    .await?;
                Ok(ControlResponse::TuiSessionStarted {
                    session_id: session,
                })
            }
            TuiRequest::TurnCheck { native_id } => {
                check_native(&native_id)?;
                Ok(ControlResponse::TuiTurn(self.turn(cx, run, &native_id)))
            }
        }
    }

    /// Records that the harness started or switched to `native`, as `source` says, and returns
    /// its session.
    async fn started(
        &mut self,
        cx: &Context,
        run: &mut Run,
        native: &str,
        source: TuiSource,
        transcript: Option<&str>,
    ) -> Result<SessionId, ControlFailure> {
        if let Some(session) = self.held(native) {
            // A repeated report, or a switch back to a session the run holds.
            self.activate(cx, run, session)?;
            return Ok(session);
        }
        let unbound_launch = !self
            .bound
            .iter()
            .any(|(_, session)| *session == self.launch);
        match source {
            // A reported start of a conversation a session of the home already has is a switch
            // to that session, whatever the harness calls it, so its owner is checked, also
            // before the launch has a conversation.
            _ if self.home_session(cx, run, native).is_some() => self
                .reserve(cx, run, native)
                .map_err(|reason| failure(&reason)),
            TuiSource::Startup if unbound_launch => {
                self.bind(cx, run, self.launch, native, transcript)?;
                Ok(self.launch)
            }
            // A startup with another conversation is a new one, as Codex reports `/new`.
            TuiSource::Startup | TuiSource::New | TuiSource::Clear => {
                self.room(run).map_err(|reason| failure(&reason))?;
                self.create(cx, run, native, transcript, LineageKind::Successor)
                    .await
            }
            TuiSource::Fork => {
                self.room(run).map_err(|reason| failure(&reason))?;
                self.create(cx, run, native, transcript, LineageKind::Fork)
                    .await
            }
            TuiSource::Resume => self
                .reserve(cx, run, native)
                .map_err(|reason| failure(&reason)),
        }
    }

    /// Whether a turn of `native` may reach the model: one of a session the run holds may; one of
    /// a session of the run's home that is free is reserved first; anything else is blocked.
    fn turn(&mut self, cx: &Context, run: &mut Run, native: &str) -> TuiTurn {
        if let Some(session) = self.held(native) {
            // A turn is the surest sign of the conversation the TUI works in, even when its
            // switch was not reported. A turn the run cannot record as that session's is not let
            // through: nested runs it starts would name the wrong parent session.
            return match self.activate(cx, run, session) {
                Ok(()) => TuiTurn::Allowed,
                Err(failure) => TuiTurn::Blocked {
                    reason: failure.message,
                },
            };
        }
        match self.reserve(cx, run, native) {
            Ok(_) => TuiTurn::Allowed,
            Err(reason) => TuiTurn::Blocked { reason },
        }
    }

    /// The session of the run's home whose conversation is `native`, with the store it is in.
    fn home_session(&self, cx: &Context, run: &Run, native: &str) -> Option<(Sessions, SessionId)> {
        let sessions = Sessions::open(cx.dirs()).ok()?;
        let launch = run.session(&self.launch);
        let home = *launch.home_id();
        let id = sessions
            .sharing(launch, Resource::Home)
            .ok()?
            .into_iter()
            // `sharing` matches the short ID; the home is named by the full one.
            .find(|record| {
                *record.home_id() == home
                    && record
                        .conversation
                        .as_ref()
                        .is_some_and(|conversation| conversation.id == native)
            })?
            .id;
        Some((sessions, id))
    }

    /// Takes the session of the run's home whose conversation is `native`, when no process holds
    /// it, and makes it the active one; else why the conversation cannot be used.
    fn reserve(&mut self, cx: &Context, run: &mut Run, native: &str) -> Result<SessionId, String> {
        self.room(run)?;
        let not_pandra = || Err("this conversation is not a Pandra session".to_owned());
        let Some((sessions, id)) = self.home_session(cx, run, native) else {
            return not_pandra();
        };
        let busy = || {
            Err(format!(
                "session {id} is in use by another Pandra process; `pandra ps` shows it"
            ))
        };
        let lock = match sessions.try_lock_session(&id) {
            Ok(LockAttempt::Acquired(lock)) => lock,
            Ok(LockAttempt::Busy) => return busy(),
            Ok(LockAttempt::Gone) | Err(_) => return not_pandra(),
        };
        if let Err(error) = run.activate_session(cx, &id, lock) {
            return Err(format!(
                "session {id} cannot be used: {}",
                Untrusted(error.message())
            ));
        }
        self.bound.push((native.to_owned(), id));
        self.active = id;
        Ok(id)
    }

    /// Makes the session the run holds, whose conversation the harness confirmed, the active one,
    /// unless it is already, and marks it `active` when it was still `creating`.
    fn activate(
        &mut self,
        cx: &Context,
        run: &mut Run,
        session: SessionId,
    ) -> Result<(), ControlFailure> {
        mark_active(cx, run, &session).map_err(|error| failure(error.message()))?;
        if self.active != session {
            run.set_active(&session)
                .map_err(|error| failure(error.message()))?;
            self.active = session;
        }
        Ok(())
    }

    /// Records `native` as the conversation of the held `session` and makes it the active one.
    fn bind(
        &mut self,
        cx: &Context,
        run: &mut Run,
        session: SessionId,
        native: &str,
        transcript: Option<&str>,
    ) -> Result<(), ControlFailure> {
        let path = conversation_path(cx, run, session, native, transcript);
        let written = run.update_session(cx, &session, |record| {
            record.conversation = Some(NativeConversation {
                id: native.to_owned(),
                path,
            });
        });
        // A flush that fails after the write leaves the conversation recorded: bound, so that a
        // later turn in it is this run's and not a session another run holds.
        let recorded = run
            .session(&session)
            .conversation
            .as_ref()
            .is_some_and(|conversation| conversation.id == native);
        if recorded {
            self.bound.push((native.to_owned(), session));
        }
        written.map_err(|error| failure(error.message()))?;
        self.activate(cx, run, session)
    }

    /// Creates the session of the new conversation `native`, related to the active one by `kind`,
    /// in the launch session's home and workspace.
    async fn create(
        &mut self,
        cx: &Context,
        run: &mut Run,
        native: &str,
        transcript: Option<&str>,
        kind: LineageKind,
    ) -> Result<SessionId, ControlFailure> {
        let launch = run.session(&self.launch);
        // A forked conversation carries its parent's instructions on a harness that keeps them.
        let added_instructions = if kind == LineageKind::Fork && self.keeps_instructions {
            run.session(&self.active).added_instructions.clone()
        } else {
            self.instructions.clone()
        };
        let new = NewSession {
            id: allocate_session_id().map_err(|error| failure(error.message()))?,
            name: None,
            agent: launch.agent.clone(),
            target: launch.target.clone(),
            harness: launch.harness,
            workspace: PlannedWorkspace::Generated,
            package: SessionPackage::Stored,
            lineage: Some(Lineage {
                kind,
                session: self.active,
            }),
            instructions_mode: launch.instructions_mode,
            added_instructions,
            environment: Some(self.environment.clone()),
            shares_with: Some(self.launch),
            preload: self.preload.clone(),
            vm: self.vm.clone(),
        };
        let session = run
            .create_session(cx, new)
            .await
            .map_err(|error| failure(error.message()))?;
        // Taking it made it the active session.
        self.active = session;
        self.bind(cx, run, session, native, transcript)?;
        Ok(session)
    }
}

/// Refuses a native ID that is empty, longer than [`MAX_NATIVE_ID_BYTES`], holds a control
/// character, whitespace, or a path separator, or starts with `-` or `.`: it is recorded, shown,
/// and given back to the harness to resume, which may read a path or an option where an ID was
/// meant. The harnesses' IDs are UUIDs or session file stems.
fn check_native(native: &str) -> Result<(), ControlFailure> {
    if native.is_empty()
        || native.len() > MAX_NATIVE_ID_BYTES
        || native.starts_with(['-', '.'])
        || native.contains(|c: char| c.is_control() || c.is_whitespace() || c == '/' || c == '\\')
    {
        return Err(failure("the conversation ID is not one a harness gives"));
    }
    Ok(())
}

/// Where the session's harness keeps the conversation `native`: where the adapter says, or the
/// transcript the hook reported when it is a regular file inside the session's home, reached
/// without a link in a VM; `None` otherwise.
fn conversation_path(
    cx: &Context,
    run: &Run,
    session: SessionId,
    native: &str,
    transcript: Option<&str>,
) -> Option<String> {
    let record = run.session(&session);
    let home = Environments::open(cx.dirs())
        .ok()?
        .home_dir(record.home_id());
    let adapter = crate::harness::adapter_for(record.harness)?;
    // The file the adapter names comes first: a hook may report another file of the same
    // conversation, such as `agy`'s compact transcript beside the full one its records read.
    let named = adapter
        .conversation_file(native)
        .or_else(|| adapter.named_conversation_file(native));
    let path = if let Some(file) = named {
        home.join(file.path)
    } else {
        let reported = Path::new(transcript?);
        // In a VM the hook is the guest's: its path is looked up below the home without following
        // a link, so it makes the host look at nothing outside the home. A host harness's path
        // may pass a link inside the home.
        let inside = if run.vm().is_some() {
            matches!(open_regular_below(&home, reported), Ok(Opened::File(_)))
        } else {
            is_file_in(reported, &home)
        };
        if !inside {
            return None;
        }
        reported.to_path_buf()
    };
    path.to_str().map(str::to_owned)
}
