//! Conversations: the sessions of an ACP endpoint, each a run whose harness takes the client's
//! prompts one turn at a time until the conversation is closed.
//!
//! The endpoint resolves its package once, when it starts ([`resolve_endpoint`]). Everything
//! else a run checks depends on the configuration, which every [`Conversation::start`] reads
//! again: a new session is checked as a run of the package in the client's directory, and a
//! resumed one as a resume of the session in its own workspace. A conversation then owns its run
//! and the session until [`Conversation::close`] ends the harness and leaves the session as a
//! run does when it ends. Nothing here knows the protocol the endpoint speaks.

use std::path::{Path, PathBuf};

use pandra_fs::CancelToken;
use pandra_harness::{ConversationStart as NativeStart, SubmissionId};
use pandra_package::Untrusted;
use pandra_protocol::{
    ErrorCode, Event, HarnessKind, Identity, InteractionMode, Outcome, SessionId, SessionState,
    Timestamp, Usage,
};
use pandra_proxy::RunningProxy;
use pandra_state::{SOCKET_FALLBACK_ROOT, SessionLock, SessionRecord};

use super::Repeated;
use super::approval::settle_approval;
use super::driver::{Controller, DriveError, Requests, refuse_listed_command};
use super::mcp::ClientServer;
use super::opening::{
    open_new_session, recorded_conversation, take_idle, take_session, warn_built,
};
use super::plan::{PreflightMode, RunPlan};
use super::preflight::{Install, load_agent, preflight, preflight_resume, resolved_identity};
use super::prepare::{PreparedRun, harness_error, prepare_assets, start_harness};
use super::refuse_backend;
use super::report::{
    Report, add_usage, end_run, exit_code_of, remove_without_conversation, without_runs,
};
use super::sandbox::refuse_unwritable;
use super::secrets::{BoundServers, LaunchSecrets, prepare_secrets};
use super::vm::acp::{ask_client, client_servers};
use super::vm::lifecycle::ready_vm;
use super::vm::start::stop_vm;
use super::{
    PlannedWorkspace, PromptChoice, RemoveOnExit, ResumePrompt, ResumeRequest, Run, RunOwner,
    RunRequest, WorkspaceChoice, allocate_run_id, allocate_session_id,
};
use crate::approval::{
    approval_issue, approval_remediation, configured_backend, configured_policy,
};
use crate::config::load::load_lenient;
use crate::config::nested::invocation;
use crate::error::require_utf8;
use crate::problems::Problems;
use crate::session::{SessionChoice, list_sessions, select_session, stop_leftover_harness};
use crate::{Context, LockfileMode, OpError, resolve_agent};

/// What an ACP endpoint is started with: the agent it serves and the run options every
/// session it opens uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointRequest {
    /// The agent reference as written on the command line.
    pub reference: String,
    /// The target new sessions run with (`--target`).
    pub target: Option<String>,
    /// The harness new sessions run on (`--harness`).
    pub harness: Option<HarnessKind>,
    /// The model provider of new sessions (`--provider`).
    pub provider: Option<String>,
    /// Whether building a project may change `pandra.lock`.
    pub lockfile: LockfileMode,

    /// The invocation settings shared by new runs and resumes.
    pub options: super::RunOptions,
}

/// The agent an endpoint serves, resolved when it started, with the options of its sessions.
#[derive(Debug)]
pub struct Endpoint {
    request: EndpointRequest,
    /// The reference that runs the package resolved at the start.
    reference: String,
    /// The agent's configuration identity, which its sessions record.
    identity: Identity,
    /// Where a control socket goes when its path under the data directory is too long.
    fallback_root: PathBuf,
}

/// Resolves the agent `request` names for an endpoint, before it serves: builds a local project,
/// reads a stored package, or fetches a remote one, and settles its approval, which only the
/// context's `--yes` gives.
///
/// # Errors
///
/// The errors of resolving, building, and fetching the package, and `preflight_failed` when it
/// is not approved.
pub async fn resolve_endpoint(cx: &Context, request: EndpointRequest) -> Result<Endpoint, OpError> {
    resolve_endpoint_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// Resolves the agent as [`resolve_endpoint`] does, with the control sockets of its sessions
/// falling back to a directory under `fallback_root`, as [`RunOwner::start_in`] puts it for
/// tests.
///
/// # Errors
///
/// As [`resolve_endpoint`].
pub async fn resolve_endpoint_in(
    cx: &Context,
    request: EndpointRequest,
    fallback_root: &Path,
) -> Result<Endpoint, OpError> {
    // Before resolving, which can fetch into the store or build, and so write the data directory.
    refuse_unwritable(cx)?;
    let config = load_lenient(cx)?;
    // Before the package is fetched, built, or approved, which `--yes` would record for sessions
    // that cannot start: the flag's backend before the reference is resolved, then the
    // configuration's. An ACP client takes no command line, so no step runs it on the host.
    let refuse = |identity: Option<&str>| {
        refuse_backend(
            cx,
            (config.configuration(), identity),
            &request.options,
            &Untrusted(&request.reference).to_string(),
            || None,
        )
    };
    refuse(None)?;
    let resolved = resolve_agent(cx, &request.reference).await?;
    if request.options.backend.is_none()
        && let Some(identity) = resolved_identity(cx, &resolved)?
    {
        refuse(Some(&identity.to_string()))?;
    }
    // A session of `guild run --acp` runs the guild's pin and installs nothing.
    let install = if request.options.guild.is_none() {
        Install::Yes
    } else {
        Install::No
    };
    let agent = Box::pin(load_agent(
        cx,
        request.lockfile,
        resolved,
        &request.reference,
        PreflightMode::Run,
        install,
        &mut cx.read_budget(),
    ))
    .await?;
    let written = &request.reference;
    let identity = agent.config_identity().to_string();
    let backend = configured_backend(cx, &identity, request.options.backend);
    let policy = configured_policy(cx, &identity);
    let (blocker, _, _) = Box::pin(settle_approval(
        cx,
        &agent,
        None,
        (written, backend, policy),
        PreflightMode::Run,
    ))
    .await?;
    let reference = agent.pinned_reference(written);
    if let Some(blocker) = blocker {
        let mut problems = Problems::default();
        problems.add(
            approval_issue(&agent.name(written), &reference, &blocker),
            approval_remediation(&reference, invocation(cx), blocker.scope),
        );
        // An ACP client takes no command line from the user, so the steps are the approval's
        // only, not a `pandra run` that serves the agent.
        return Err(problems.into_error(&Untrusted(written).to_string(), Vec::new()));
    }
    let identity = agent.config_identity().clone();
    Ok(Endpoint {
        request,
        reference,
        identity,
        fallback_root: fallback_root.to_owned(),
    })
}

/// How a conversation starts.
#[derive(Debug)]
pub struct ConversationStart {
    /// Which session it holds.
    pub session: OpenSession,
    /// Who answers the harness's requests during its turns.
    pub requests: Requests,
    /// The client's MCP servers, added to the session's for the run.
    pub servers: Vec<ClientServer>,
}

/// The session a conversation holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenSession {
    /// A new session working in this directory, as an external workspace.
    New {
        /// The directory, absolute.
        workspace: PathBuf,
    },
    /// The idle session with this ID, in the workspace it recorded.
    Resume(SessionId),
}

/// A session's harness, held for the prompts of one client.
#[derive(Debug)]
pub struct Conversation {
    session: SessionId,
    plan: RunPlan,
    run: Run,
    owner: RunOwner,
    controller: Controller,
    /// Lives as long as the harness.
    _proxy: Option<RunningProxy>,
    /// The harness's conversation, which errors name.
    native: NativeStart,
    report: Report,
    /// How many turns ended, whose usage the report adds up.
    turns: u32,
    /// Where the endpoint's run owners put their control sockets, which a removal checks.
    fallback_root: PathBuf,
}

/// One session of the agent an endpoint serves, as `session/list` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationSummary {
    /// The session's ID.
    pub id: SessionId,
    /// Its name, when it has one.
    pub name: Option<String>,
    /// The directory it works in.
    pub workspace: String,
    /// Its last activity.
    pub updated_at: Timestamp,
}

impl Conversation {
    /// Starts a conversation as `start` says: checks everything as a run (or a resume) does,
    /// with the configuration read again, creates (or takes) the session, and launches its
    /// harness in the ACP mode, up to a harness that is ready with its MCP servers.
    ///
    /// # Errors
    ///
    /// `preflight_failed` with every problem found, `session_not_found`, `session_busy`, and
    /// `session_unavailable` for a session that cannot be resumed, and the errors of the
    /// harness's start, such as `mcp_server_failed` for a required server that did not connect.
    /// A failure after the run began finishes it, so its records say how it ended.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime, which the run's control socket needs.
    pub async fn start(
        cx: &Context,
        endpoint: &Endpoint,
        start: ConversationStart,
    ) -> Result<Conversation, OpError> {
        // Boxed here once, since the plan and the run it holds across awaits make it large.
        Box::pin(Self::open(cx, endpoint, start)).await
    }

    /// [`Conversation::start`]'s work.
    async fn open(
        cx: &Context,
        endpoint: &Endpoint,
        start: ConversationStart,
    ) -> Result<Conversation, OpError> {
        // Selecting, locking, and building write the data directory.
        refuse_unwritable(cx)?;
        let run_id = allocate_run_id()?;
        let (plan, resumed) = match &start.session {
            OpenSession::New { workspace } => {
                let session = allocate_session_id()?;
                let request = endpoint.run_request(workspace);
                let plan = Box::pin(preflight(cx, &request, &run_id, &session)).await;
                (without_rerun(cx, plan)?, None)
            }
            OpenSession::Resume(id) => {
                let selected =
                    select_session(cx, &SessionChoice::Named(id.to_string()), Repeated::NONE)?;
                // An endpoint serves one agent, as `session/list` shows: another agent's session
                // is not one of its own, and its options and `--yes` are not for that package.
                if selected.agent.identity != endpoint.identity {
                    return Err(OpError::new(
                        ErrorCode::SessionNotFound,
                        format!("no session {id} of the agent this endpoint serves"),
                    ));
                }
                let (lock, record) = take_idle(cx, &selected)?;
                let request = endpoint.resume_request(id);
                let plan = Box::pin(preflight_resume(cx, request, &record, &run_id)).await;
                (without_rerun(cx, plan)?, Some((record, lock)))
            }
        };
        warn_built(cx, &plan);
        // Before anything is prepared or begun, so a secret that cannot be read, a credential
        // with nowhere to go, or a server that cannot reach the harness, leaves nothing behind.
        let run_secrets = prepare_secrets(cx, &plan).await?;
        let mut prepared = prepare_assets(cx, &plan)?;
        // Boxed, as the opening below: it would grow every caller's future.
        Box::pin(ready_vm(cx, &mut prepared)).await?;
        let workspace = match (&resumed, &plan.workspace) {
            (Some((record, _)), _) => record.workspace.path.clone(),
            (None, PlannedWorkspace::External(path)) => require_utf8(path)?.to_owned(),
            (None, _) => unreachable!("a new conversation works in the client's directory"),
        };
        // A VM's launch gets none of the client's servers, so nothing of them is recorded.
        let (servers, left_out) = client_servers(&plan, start.servers);
        let launch = run_secrets.bind(cx, &prepared, &workspace, servers)?;
        for warning in launch.warnings().iter().chain(&left_out) {
            cx.emit(Event::Warning(warning.clone()));
        }
        let recorded = launch.recorded().to_vec();
        let owner = RunOwner::start_in(cx, &endpoint.fallback_root)?;
        let mut run = Run::begin(
            cx,
            &owner,
            run_id,
            InteractionMode::Acp,
            plan.ancestry,
            plan.nested,
            endpoint.request.options.guild.clone(),
        )?;
        let mut report = Report::new();
        let opened = match run.set_runtime_mcp_servers(recorded) {
            Err(error) => Err(error),
            Ok(()) => match resumed {
                None => Box::pin(open_new(cx, &mut run, &prepared, launch, &mut report)).await,
                Some((record, lock)) => {
                    let opening =
                        open_resumed(cx, &mut run, &prepared, launch, record, lock, &mut report);
                    Box::pin(opening).await
                }
            },
        };
        drop(prepared);
        match opened {
            Ok((mut controller, proxy, native)) => {
                ask_client(&run, &start.requests);
                controller.set_requests(start.requests);
                let session = report
                    .session
                    .expect("an open conversation holds its session");
                Ok(Conversation {
                    session,
                    plan,
                    run,
                    owner,
                    controller,
                    _proxy: proxy,
                    native,
                    report,
                    turns: 0,
                    fallback_root: endpoint.fallback_root.clone(),
                })
            }
            Err(error) => {
                let abandoning = abandon(cx, (run, owner), report, &error, &endpoint.fallback_root);
                Box::pin(abandoning).await;
                Err(error)
            }
        }
    }

    /// The session's ID.
    pub fn session_id(&self) -> &SessionId {
        &self.session
    }

    /// Hands `text` to the harness as the next prompt and drives its turn to the end. A
    /// cancelled `turn_cancel` interrupts the turn; one that ends in time is `Ok`, and the
    /// harness stays for the next prompt.
    ///
    /// # Errors
    ///
    /// `prompt_is_command` when the harness would read `text` as one of its commands (the
    /// prompt was not sent), the failure of a turn the harness did not complete, and the
    /// failures that stop the harness, after which [`is_open`](Self::is_open) is false.
    ///
    /// # Panics
    ///
    /// When the conversation is no longer open.
    pub async fn prompt(
        &mut self,
        cx: &Context,
        text: &str,
        turn_cancel: &CancelToken,
    ) -> Result<(), OpError> {
        refuse_listed_command(
            self.controller.commands(),
            self.plan.harness.adapter.literal_prompts(),
            text,
        )?;
        let submission = SubmissionId::from_random_bytes(pandra_fs::random_bytes()?);
        let submitted = self
            .controller
            .submit(
                cx,
                &mut self.run,
                &self.session,
                submission,
                text,
                turn_cancel,
            )
            .await;
        let sign_in = self.controller.sign_in();
        let failure = match submitted {
            Ok(turn) => {
                self.count(turn.usage);
                if turn.outcome == Outcome::Completed || turn_cancel.is_cancelled() {
                    return Ok(());
                }
                DriveError::failed_turn(turn, None)
            }
            Err(failure) => {
                if let Some(turn) = failure.turn() {
                    self.count(turn.usage);
                }
                if let Some(end) = failure.end() {
                    self.report.harness_exit = Some(exit_code_of(&end.exit));
                }
                failure
            }
        };
        let error = without_runs(
            cx,
            harness_error(failure, &self.plan, &self.native, sign_in),
        );
        // The client learns why the keeper of the host's login stopped the turn.
        let error = self.report.in_place_of_stop(error);
        // A turn the client cancelled is no failure of the run.
        if !turn_cancel.is_cancelled() {
            self.report.fail(error.clone());
        }
        Err(error)
    }

    /// Adds a turn's usage to the run's.
    fn count(&mut self, usage: Usage) {
        self.report.usage = if self.turns == 0 {
            usage
        } else {
            add_usage(self.report.usage, usage)
        };
        self.turns += 1;
    }

    /// The run's stop token, cancelled once the run is asked to stop (a forced `pandra session
    /// remove`, or the process's interrupt); a turn already watches it, so an idle conversation's
    /// holder closes it then.
    pub fn stop_token(&self) -> CancelToken {
        self.run.control().stop_token().clone()
    }

    /// Answers the policy calls of a VM with a network while no turn runs, and never resolves;
    /// dropping it loses no call.
    pub async fn serve_policy(&mut self, cx: &Context) {
        self.controller.serve_policy(cx, &mut self.run).await;
    }

    /// Whether the harness still runs, so the conversation takes prompts; false once a failure
    /// stopped it.
    pub fn is_open(&self) -> bool {
        !self.controller.is_stopped()
    }

    /// Ends the conversation: closes the harness's input, waits a bounded time for it to exit,
    /// and stops it otherwise, then finishes the run, which leaves the session `idle` when it
    /// can be resumed and releases it.
    ///
    /// # Errors
    ///
    /// `io_error` when the harness cannot be waited for or a record cannot be written; every
    /// step is still done.
    pub async fn close(self, cx: &Context) -> Result<(), OpError> {
        // Boxed here once, as `start` is, since the plan and the run it holds across awaits make
        // it large.
        Box::pin(self.finish(cx)).await
    }

    /// [`Conversation::close`]'s work.
    async fn finish(self, cx: &Context) -> Result<(), OpError> {
        let Conversation {
            plan,
            mut run,
            owner,
            controller,
            mut report,
            _proxy: proxy,
            native,
            fallback_root,
            ..
        } = self;
        let sign_in = controller.sign_in();
        let mut failure = None;
        // Boxed: the driver's close would make every caller's future large.
        match Box::pin(controller.close(cx)).await {
            Ok(end) => report.harness_exit = Some(exit_code_of(&end.exit)),
            Err(lost) => {
                failure = Some(without_runs(
                    cx,
                    harness_error(lost, &plan, &native, sign_in),
                ));
            }
        }
        // After the harness is reaped.
        drop(proxy);
        stop_vm(cx, &mut run).await;
        // The keeper of the host's login stopped the run between prompts: that is how it ended.
        if failure.is_none() {
            failure = report.take_login_error();
        }
        if let Some(error) = &failure {
            report.fail(error.clone());
        }
        let run_id = *run.id();
        let created = run.record().sessions_created.clone();
        end_run(cx, run, owner, &run_id, &mut report)?;
        // A client that closed a new session before its first prompt left nothing to resume.
        remove_without_conversation(cx, &created, &fallback_root, &mut report).await;
        failure.map_or(Ok(()), Err)
    }
}

impl Endpoint {
    /// A run of the endpoint's package in `workspace`, with the endpoint's options and no
    /// prompt, which the client sends.
    fn run_request(&self, workspace: &Path) -> RunRequest {
        let options = &self.request;
        RunRequest {
            reference: self.reference.clone(),
            prompt: PromptChoice::Text(String::new()),
            prompt_append: Vec::new(),
            workspace: WorkspaceChoice::Directory(workspace.to_owned()),
            name: None,
            remove: RemoveOnExit::Keep,
            target: options.target.clone(),
            harness: options.harness,
            provider: options.provider.clone(),
            output_schema: None,
            lockfile: options.lockfile,
            interaction: InteractionMode::Acp,
            options: options.options.clone(),
        }
    }

    /// A resume of the session `id` with the endpoint's options; a resumed session keeps its
    /// own target and harness.
    fn resume_request(&self, id: &SessionId) -> ResumeRequest {
        let options = &self.request;
        ResumeRequest {
            session: SessionChoice::Named(id.to_string()),
            prompt: ResumePrompt::Text(String::new()),
            output_schema: None,
            interaction: InteractionMode::Acp,
            options: options.options.clone(),
        }
    }
}

/// The sessions of the agent `endpoint` serves, newest first: every session created from the
/// same agent source, whatever package digest it ran, in `cwd` only when given (compared as its
/// canonical path).
///
/// # Errors
///
/// The errors of reading the session records.
pub fn list_conversations(
    cx: &Context,
    endpoint: &Endpoint,
    cwd: Option<&Path>,
) -> Result<Vec<ConversationSummary>, OpError> {
    // A directory that cannot be resolved holds no session.
    let cwd = match cwd.map(std::fs::canonicalize) {
        None => None,
        Some(Ok(path)) => Some(path),
        Some(Err(_)) => return Ok(Vec::new()),
    };
    Ok(list_sessions(cx)?
        .sessions
        .into_iter()
        .filter(|record| record.agent.identity == endpoint.identity)
        // Only what `session/resume` opens: an idle session with a conversation.
        .filter(|record| record.state == SessionState::Idle && record.conversation.is_some())
        .filter(|record| {
            cwd.as_deref()
                .is_none_or(|cwd| Path::new(&record.workspace.path) == cwd)
        })
        .map(|record| ConversationSummary {
            id: record.id,
            name: record.name.as_ref().map(ToString::to_string),
            workspace: record.workspace.path,
            updated_at: record.updated_at,
        })
        .collect())
}

/// Finishes the run of a conversation whose start failed with `error`: its session, when the
/// harness lost its conversation, no longer pretends to go on; its VM stops before the run ends,
/// so the disk's lock is released only once the VM stopped; and a session it created without a
/// conversation is removed.
async fn abandon(
    cx: &Context,
    (mut run, owner): (Run, RunOwner),
    mut report: Report,
    error: &OpError,
    fallback_root: &Path,
) {
    let lost = error.code() == ErrorCode::SessionUnavailable;
    if lost && let Some(session) = report.session {
        let _ = run.update_session(cx, &session, |record| record.resumable = false);
    }
    report.fail(error.clone());
    stop_vm(cx, &mut run).await;
    let run_id = *run.id();
    let created = run.record().sessions_created.clone();
    // The run's own failure is the one to report; a record that cannot be written here is the
    // same failure seen again.
    let _ = end_run(cx, run, owner, &run_id, &mut report);
    remove_without_conversation(cx, &created, fallback_root, &mut report).await;
}

/// Creates the new session of `prepared` in `run`, reports it, and launches its harness.
async fn open_new(
    cx: &Context,
    run: &mut Run,
    prepared: &PreparedRun<'_>,
    launch: BoundServers,
    report: &mut Report,
) -> Result<(Controller, Option<RunningProxy>, NativeStart), OpError> {
    let session = open_new_session(cx, run, prepared, report)
        .await?
        .session_id;
    prepared.record(run, None)?;
    run.make_workspace(cx, &session)?;
    let native = NativeStart::New { session };
    let (controller, proxy) =
        launch_harness(cx, run, (&session, prepared, &native), launch, report).await?;
    Ok((controller, proxy, native))
}

/// Takes the session of `record` with its `lock`, reports it, and launches its harness on the
/// conversation it recorded.
async fn open_resumed(
    cx: &Context,
    run: &mut Run,
    prepared: &PreparedRun<'_>,
    launch: BoundServers,
    record: SessionRecord,
    lock: SessionLock,
    report: &mut Report,
) -> Result<(Controller, Option<RunningProxy>, NativeStart), OpError> {
    let session = record.id;
    let native = recorded_conversation(cx, &record)?;
    take_session(cx, run, &record, lock, prepared, report)?;
    stop_leftover_harness(cx, &record).await?;
    run.set_environment(cx, &session, &prepared.environment())?;
    prepared.record(run, Some(&record))?;
    let native = NativeStart::Resume { session, native };
    let (controller, proxy) =
        launch_harness(cx, run, (&session, prepared, &native), launch, report).await?;
    Ok((controller, proxy, native))
}

/// Starts the proxy of `launch` and the harness of `session` from `prepared` on `native`, up to a
/// harness ready for its first prompt; the proxy lives as long as the returned handle, which the
/// conversation keeps until it ends.
async fn launch_harness(
    cx: &Context,
    run: &mut Run,
    (session, prepared, native): (&SessionId, &PreparedRun<'_>, &NativeStart),
    launch: BoundServers,
    report: &mut Report,
) -> Result<(Controller, Option<RunningProxy>), OpError> {
    let LaunchSecrets {
        configured,
        additions,
        proxy,
        held,
    } = launch
        .start(cx, prepared.plan, run.session(session))
        .await?;
    // The run's end lists what the network refused on every path once the launch began.
    report.hold_launch(held, run.control().stop_token());
    let controller = start_harness(
        cx,
        run,
        session,
        prepared,
        native.clone(),
        configured,
        additions,
    )
    .await?;
    Ok((controller, proxy))
}

/// A preflight's failure without the step that runs the command again, which an ACP client
/// does by sending its request again.
fn without_rerun(cx: &Context, plan: Result<RunPlan, OpError>) -> Result<RunPlan, OpError> {
    plan.map_err(|error| without_runs(cx, error))
}
