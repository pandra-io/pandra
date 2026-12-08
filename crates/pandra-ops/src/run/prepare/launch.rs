//! Launching a session's harness: its home brought to what the adapter generates, the process
//! started on pipes, on the terminal, or attached, and a driven harness waited for until it is
//! ready as the run asked.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pandra_backend::{
    BackendError, FileLocations, HarnessProcess, Nested, ProcessSpec, RunAgent, StopSignal,
    TerminalSession, apply_json_keys, launch, process_spec,
};
use pandra_fs::{EnvVars, FsError, error_chain};
use pandra_guest::boot::{GUEST_CODEX_SOCKET, GUEST_PANDRA_BIN};
use pandra_harness::managed::Platform;
use pandra_harness::{
    Adapter, Codec, ConversationStart, CredentialMethod, HarnessReport, HomeEntry, HomeUpdate,
    Launch, LaunchDescription, LaunchError, LaunchInput, LaunchPlace, LinkTarget, McpLaunchServer,
    Relay, SignIn, SkillDirs, StdioMode,
};
use pandra_package::Escaped;
use pandra_protocol::{AddedSource, ErrorCode, Event, InteractionMode, Phase, RunId, SessionId};
use pandra_state::{Environments, HomeItem, LaunchRecord, NativeConversation, launch_dir};
use serde_json::Value;

use super::{
    PreparedRun, driver_limits, failure_steps, feature_names, harness_error, launch_failed,
    read_host_files, setup,
};
use crate::error::require_utf8;
use crate::policy::POLICY_QUEUE;
use crate::run::Run;
use crate::run::answer;
use crate::run::attach::{Attached, AttachedEnd};
use crate::run::driver::server_dir;
use crate::run::driver::{
    Controller, check_ready, decide_servers, effort_warning, refuse_listed_command,
};
use crate::run::effort_query;
use crate::run::env::{self, RunEnv};
use crate::run::hooks::run_hooks;
use crate::run::installation;
use crate::run::mcp;
use crate::run::mode;
use crate::run::plan::{PlannedHarness, RunPlan};
use crate::run::report::mark_active;
use crate::run::restored_cost::restored_cost;
use crate::run::roots;
use crate::run::secrets::LaunchAdditions;
use crate::run::vm::env::guest_base;
use crate::run::vm::start::{VmRun, boot, guest_client_spec, guest_spec, share_paths};
use crate::{Context, OpError};

/// Starts the harness of the owned `session` from `prepared`, for the conversation
/// `conversation`, and waits until it reports that it is ready as the run asked.
///
/// The home's lock is taken and held until the run ends, and the home is brought to what the
/// adapter generates. The transcript the harness will write is recorded as the session's
/// conversation before the harness starts, so a run that dies mid-turn leaves the evidence that
/// the session can be resumed. The harness gets the run's environment with the adapter's
/// variables, and the run record names its process once it started.
///
/// # Errors
///
/// `session_busy` when another run holds the home, `not_supported_yet` when the adapter cannot
/// launch the conversation as asked, `launch_failed` when the harness cannot be started or does
/// not get ready in time, `harness_not_logged_in`, `effort_unavailable`, and
/// `permission_mode_unavailable` when it is not ready as the run asked, `session_unavailable`
/// when the harness no longer has the conversation to resume, the failures of a harness that
/// ends or breaks its protocol before it is ready, `interrupted` when the run is stopping, and
/// `io_error` for the home and the records. A harness that started is stopped before the error
/// returns.
///
/// # Panics
///
/// When the run does not own `session`.
pub(crate) async fn start_harness(
    cx: &Context,
    run: &mut Run,
    session: &SessionId,
    prepared: &PreparedRun<'_>,
    conversation: ConversationStart,
    configured: Vec<(OsString, OsString)>,
    additions: (Vec<McpLaunchServer>, LaunchAdditions),
) -> Result<Controller, OpError> {
    let plan = prepared.plan;
    let home = Environments::open(cx.dirs())?.home_dir(run.session(session).home_id());
    let launched = Box::pin(launch_session(
        cx,
        run,
        session,
        prepared,
        (conversation.clone(), None),
        configured,
        additions,
    ))
    .await?;
    let Started::Driven {
        process,
        codec,
        sign_in,
    } = launched
    else {
        unreachable!("a run Pandra drives launches its harness on pipes");
    };
    let (mut controller, report) = Controller::open(cx, run, process, codec, driver_limits(cx))
        .await
        .map_err(|error| harness_error(error, plan, &conversation, sign_in))?;
    controller.set_sign_in(sign_in);
    if plan.backend.vm().is_some_and(|vm| vm.login.is_some()) {
        controller.keep_login();
    }
    let named = (plan.harness.adapter, home.as_path());
    if let Err(error) = record_named_conversation(cx, run, session, &mut controller, named) {
        let _ = controller.close(cx).await;
        return Err(error);
    }
    let ready = (&report, home.as_path());
    let mut controller = ready_for_prompt(cx, controller, ready, plan, &conversation).await?;
    // A VM with a network takes policy calls from here; the run's task answers them.
    if run.vm().is_some_and(|vm| vm.network().is_some()) {
        let (handler, calls) = tokio::sync::mpsc::channel(POLICY_QUEUE);
        run.control().set_policy_handler(handler);
        controller.set_policy(calls);
    }
    Ok(controller)
}

/// A harness that started: one Pandra drives over pipes with its codec, or one on the terminal.
pub(crate) enum Started {
    /// On pipes.
    Driven {
        /// The process.
        process: HarnessProcess,
        /// The codec for its protocol.
        codec: Box<dyn Codec>,
        /// How a person signs in, when this launch needs another way than the adapter's.
        sign_in: Option<SignIn>,
    },
    /// On the terminal.
    Terminal(TerminalSession),
    /// A client on the terminal attached to a server on pipes.
    Attached(Box<Attached>),
}

impl Started {
    /// Waits for the harness's exit, or for the end of an attached launch's server while its
    /// client runs.
    pub(crate) async fn wait(&mut self) -> Result<AttachedEnd, BackendError> {
        match self {
            Started::Driven { process, .. } => process.wait().await.map(AttachedEnd::Client),
            Started::Terminal(session) => session.wait().await.map(AttachedEnd::Client),
            Started::Attached(attached) => attached.wait().await,
        }
    }

    /// Sends `signal` to the harness, the client of an attached launch.
    pub(crate) fn forward(&mut self, signal: StopSignal) {
        match self {
            Started::Driven { process, .. } => process.signal(signal),
            Started::Terminal(session) => session.forward(signal),
            Started::Attached(attached) => attached.forward(signal),
        }
    }
}

/// What a run's harness is told about its run, copied out of the run, which the launch borrows
/// again to take the home and record the conversation.
struct RunFacts {
    run: RunId,
    parent_run: Option<RunId>,
    identity: String,
    digest: String,
    /// The guild profile the run's label records.
    guild_profile: Option<String>,
}

impl RunFacts {
    /// The facts of `run` and its owned `session`.
    fn of(run: &Run, session: &SessionId) -> Self {
        let agent = &run.session(session).agent;
        Self {
            run: *run.id(),
            parent_run: run.record().ancestry.parent_run,
            identity: agent.identity.to_string(),
            digest: agent.package_digest.to_string(),
            guild_profile: run
                .record()
                .guild
                .as_ref()
                .and_then(|label| label.guild.profile.as_ref())
                .map(ToString::to_string),
        }
    }

    /// What the launch's child environment is built from: these facts, the plan's removals and
    /// configuration file, and `keep`, the names the plan's harness keeps under removed prefixes.
    fn run_env<'a>(
        &'a self,
        cx: &'a Context,
        plan: &'a RunPlan,
        keep: &'a [&'a str],
        configured: Vec<(OsString, OsString)>,
    ) -> RunEnv<'a> {
        let agent = RunAgent {
            identity: &self.identity,
            digest: &self.digest,
        };
        env::run_env(
            plan.harness.adapter,
            keep,
            &plan.env_remove,
            configured,
            Nested {
                parent_run: self.parent_run.as_ref(),
                agent: Some(agent),
                harness: Some(plan.harness.adapter.kind()),
                guild_profile: self.guild_profile.as_deref(),
                ..env::nested(cx, &self.run, plan.config_file.as_deref())
            },
        )
    }
}

/// Prepares the home of the owned `session` and starts its harness for `conversation`, with
/// `prompt` as the first prompt of a harness that takes it at launch, as [`start_harness`] says,
/// without waiting for anything: on pipes, on the terminal, or as a client on the terminal
/// attached to its server, as the adapter's launch says. The run record names the process once it
/// started, the client of an attached launch.
///
/// # Errors
///
/// As for [`start_harness`], up to the start of the process.
///
/// # Panics
///
/// When the run does not own `session`.
#[expect(
    clippy::too_many_lines,
    reason = "the launch's steps in order, a VM's arm as calls"
)]
pub(crate) async fn launch_session(
    cx: &Context,
    run: &mut Run,
    session: &SessionId,
    prepared: &PreparedRun<'_>,
    (conversation, prompt): (ConversationStart, Option<&str>),
    configured: Vec<(OsString, OsString)>,
    (mut mcp, mut additions): (Vec<McpLaunchServer>, LaunchAdditions),
) -> Result<Started, OpError> {
    let plan = prepared.plan;
    let harness = &plan.harness;
    let adapter = harness.adapter;
    // A VM run starts the harness's Linux build, which is named with its platform as its
    // download is, so it does not read as the host's harness.
    let platform = plan
        .backend
        .vm()
        .and_then(|_| Platform::LINUX_ARM64.name())
        .map_or_else(String::new, |platform| format!(" ({platform})"));
    cx.emit(Event::Progress {
        phase: Phase::Starting,
        subject: Some(format!(
            "{} {}{platform}",
            adapter.kind().as_str(),
            harness.version
        )),
    });
    // A VM run's harness runs in the guest, from the parts its start readied, and never on the
    // host: an entry point that readied none fails.
    let vm = match (plan.backend.vm(), prepared.vm.as_ref()) {
        (Some(vm), Some(ready)) => Some((vm, ready)),
        (Some(_), None) => {
            return Err(OpError::new(
                ErrorCode::VmStartFailed,
                "the VM did not start: its parts were not readied",
            ));
        }
        (None, _) => None,
    };
    let environments = Environments::open(cx.dirs())?;
    let locations = file_locations(cx, run, session, prepared, &environments);
    let answer = answer::answer_server(plan, run.id(), &locations)?;
    if let Some(answer) = &answer {
        mcp.push(answer.server.clone());
        additions.files.push(answer.file.clone());
    }
    let host_files = read_host_files(&adapter.host_files(cx.env_vars(), cx.dirs().home()))?;
    let facts = RunFacts::of(run, session);
    let keep = env::kept(adapter, &plan.settings.env_sources);
    let mut run_env = facts.run_env(cx, plan, &keep, configured);
    let guest = vm.map(|_| in_guest(cx, run, session, plan, &mut run_env));
    let inherited = guest.as_ref().unwrap_or(cx.env_vars());
    // The adapter adds none of the passthrough variables, so the run's environment without the
    // adapter's variables, with the run's own additions, tells which the harness will have.
    let passthrough = mcp::passthrough_names(
        &env::child_env_of(inherited, &run_env, Vec::new()),
        &additions,
    );
    let instructions = plan.instructions();
    let instructions_text = instructions.and_then(|mode| {
        plan.added
            .instructions(plan.agent.package(), mode)
            .map(|instructions| instructions.text)
    });
    let harness_settings: BTreeMap<String, Value> = plan
        .settings
        .harness_settings
        .iter()
        .map(|(key, value)| (key.clone(), value.value.clone()))
        .collect();
    let home_skills = plan.added.skill_sources.value.contains(&AddedSource::Home);
    // The harness finds the home's skills itself when the run gets them.
    let home = (!home_skills).then(|| cx.dirs().home());
    let shares = vm.map(|vm| share_paths(&locations, vm));
    let (project_roots, foreign_skills) = roots::of_launch(
        cx.env_vars(),
        adapter,
        &locations.workspace,
        home,
        shares.as_deref(),
    )?;
    let restored_cost = restored_cost(cx, adapter, (&conversation, plan.interaction), &locations);
    let place = if vm.is_some() {
        LaunchPlace::Guest
    } else {
        LaunchPlace::Host
    };
    let query_env = env::child_env_of(cx.env_vars(), &run_env, Vec::new());
    let effort_levels = Box::pin(effort_query::levels(cx, prepared, &locations, query_env)).await;
    let host_parts = additions.vm.take();
    let home = launch_home(&locations.home, place)?;
    let launched = adapter
        .launch(&LaunchInput {
            conversation: conversation.clone(),
            interaction: plan.interaction,
            permission: plan.permission,
            instructions,
            model: plan.model.as_deref(),
            effort: plan.effort,
            provider: plan.provider.as_deref(),
            output_schema: plan
                .output_schema
                .as_ref()
                .map(|planned| &planned.schema.value),
            harness_args: &plan.harness_args,
            env: inherited,
            host_files: &host_files,
            credential: credential_method(plan),
            features: &feature_names(&plan.settings),
            mcp: &mcp,
            answer_server: answer.as_ref().map(|answer| &answer.name),
            mcp_passthrough: &passthrough,
            mcp_wait: mcp::mcp_wait(&plan.mcp.servers),
            project_roots: &project_roots,
            foreign_skills: &foreign_skills,
            home_skills,
            preloaded_skills: plan.added.preloads.text.is_some(),
            skill_dirs: &SkillDirs::new(roots::skill_dirs(
                adapter,
                home_skills.then(|| cx.dirs().home()),
                |reference| locations.place(reference).ok(),
            )),
            readable_dirs: &roots::readable_dirs(adapter, |reference| {
                locations.place(reference).ok()
            }),
            prompt,
            restored_cost,
            place,
            guest_login: additions.guest_login,
            hooks: run_hooks(plan.agent.package(), &plan.settings),
            home: Some(&home),
            workspace: &plan.added.workspace,
            cwd: Some(&locations.workspace),
            instructions_text: instructions_text.as_deref(),
            harness_settings: &harness_settings,
            effort_levels: effort_levels.as_ref(),
        })
        .map_err(|error| launch_refused(&error))?;
    let (mut launched, codec, stdio, attached) = match launched {
        Launch::Driven { description, codec } => (description, Some(codec), StdioMode::Pipes, None),
        Launch::Terminal {
            description,
            effort,
        } => {
            if let Some(warning) = effort.as_ref().and_then(effort_warning) {
                cx.emit(Event::Warning(warning));
            }
            (description, None, StdioMode::Terminal, None)
        }
        Launch::Attached {
            server,
            relay,
            client,
            setup,
        } => (server, None, StdioMode::Pipes, Some((relay, client, setup))),
    };
    let updates = &launched.home_updates;
    let login_home = std::mem::take(&mut additions.home);
    sync_home(
        &environments,
        run,
        session,
        (prepared, updates, login_home),
        (&locations, cx.current_dir()),
    )?;
    mode::refuse_widening_home(adapter, plan.permission, &locations.home)?;
    if answer.is_some() {
        answer::remove_answer_files(cx.dirs().data_dir(), &locations.home)?;
    }
    // Only a harness Pandra drives is asked about its servers through the folders.
    if let (Some(dir), Some(_)) = (adapter.server_status_dir(), &codec) {
        server_dir::set_aside(cx.dirs().data_dir(), &locations.home, dir)?;
    }
    record_conversation(cx, run, session, adapter, &conversation, &locations)?;
    complete_description(
        &mut launched,
        (adapter, place),
        &run_env.configured,
        additions,
        harness,
    );
    let env = env::child_env_of(
        inherited,
        &run_env,
        locations
            .resolve_env(&launched)
            .map_err(|error| launch_failed(&error))?,
    );
    // The run chose the credential the harness gets, so the harness does not ask about it.
    if let Some(HomeUpdate::JsonKeys { path, keys }) =
        adapter.credential_approval(plan.interaction, &env)
    {
        apply_json_keys(&locations.home, &path, &keys).map_err(|error| launch_failed(&error))?;
    }
    // A setup starts as the server does, from the same description and environment.
    let attached = match attached {
        Some((relay, client, Some(codec))) => {
            let setup = process_spec(&harness.path, &launched, &locations, env.clone(), stdio)
                .map_err(|error| launch_failed(&error))?;
            Some((relay, client, Some((setup, codec))))
        }
        Some((relay, client, None)) => Some((relay, client, None)),
        None => None,
    };
    let spec = process_spec(&harness.path, &launched, &locations, env, stdio)
        .map_err(|error| launch_failed(&error))?;
    match (attached, vm) {
        (None, Some((vm, ready))) => {
            let host = host_parts.ok_or_else(network_unprepared)?;
            let booted = boot(cx, run, session, (vm, ready, host), &locations).await;
            let vm = interrupted_boot(cx, plan.interaction, booted)?;
            let ssh = guest_spec(&vm, run, spec, 0)?;
            take_terminal(cx, plan.interaction)?;
            start_process(run, &ssh, codec, launched.sign_in).await
        }
        (None, None) => {
            take_terminal(cx, plan.interaction)?;
            start_process(run, &spec, codec, launched.sign_in).await
        }
        (Some(pair), vm) => {
            let vm = match vm {
                Some((vm, ready)) => {
                    let host = host_parts.ok_or_else(network_unprepared)?;
                    let booted = boot(cx, run, session, (vm, ready, host), &locations).await;
                    Some(interrupted_boot(cx, plan.interaction, booted)?)
                }
                None => None,
            };
            let attached = (pair, vm.as_deref());
            start_attached(
                (cx, plan),
                run,
                spec,
                attached,
                locations,
                (&run_env, inherited),
            )
            .await
        }
    }
}

/// The VM `booted` gave, or for a TUI run cancelled meanwhile the interruption, also when the
/// boot failed, so that a Ctrl-C during a boot that then times out reports what the user did.
fn interrupted_boot<T>(
    cx: &Context,
    interaction: InteractionMode,
    booted: Result<T, OpError>,
) -> Result<T, OpError> {
    if interaction == InteractionMode::Tui && cx.cancel().is_cancelled() {
        return Err(interrupted());
    }
    booted
}

/// The error of a TUI run cancelled before its harness started.
fn interrupted() -> OpError {
    OpError::new(
        ErrorCode::Interrupted,
        "interrupted before the harness started",
    )
}

/// Tells a TUI run's output that its harness takes the terminal now, unless the run was
/// cancelled while it prepared or its VM booted, so that a stopped run never opens the harness.
fn take_terminal(cx: &Context, interaction: InteractionMode) -> Result<(), OpError> {
    if interaction != InteractionMode::Tui {
        return Ok(());
    }
    if cx.cancel().is_cancelled() {
        return Err(interrupted());
    }
    cx.emit(Event::HarnessTakesTerminal);
    Ok(())
}

/// The error of a VM launch whose secrets did not prepare the VM's network.
fn network_unprepared() -> OpError {
    OpError::new(
        ErrorCode::VmStartFailed,
        "the VM did not start: its network was not prepared",
    )
}

/// The environment a guest's harness inherits in place of the host's (the image's, the guest
/// user's, and what the specification lets through), with `run_env` changed for the guest: no
/// host variables for nested invocations, the guest's Pandra, no configuration file, and the
/// variables of `--env` after the configured ones.
///
/// # Panics
///
/// When the run does not own `session`.
fn in_guest(
    cx: &Context,
    run: &Run,
    session: &SessionId,
    plan: &RunPlan,
    run_env: &mut RunEnv<'_>,
) -> EnvVars {
    if let Some(vm) = plan.backend.vm() {
        let flags = vm.env.0.iter();
        run_env
            .configured
            .extend(flags.map(|(name, value)| (OsString::from(name), value.clone())));
    }
    run_env.host = &[];
    run_env.nested.pandra_bin = Path::new(GUEST_PANDRA_BIN);
    run_env.nested.config_file = None;
    run_env.nested.no_config = false;
    let image_env = run
        .session(session)
        .vm
        .as_ref()
        .map_or(&[][..], |vm| vm.image_env.as_slice());
    let harness_dir = plan.harness.path.parent().unwrap_or(Path::new("/"));
    guest_base(image_env, cx.env_vars(), harness_dir, plan.interaction)
}

/// The session's home `home` as the harness names it where it runs: on the host with its links
/// resolved, as Codex resolves its home before it names a hook's file, and in a guest as given,
/// since the guest mounts the home at that path, through no link.
///
/// # Errors
///
/// `io_error` when the directory of the homes, which `Environments::open` made, cannot be
/// resolved.
fn launch_home(home: &Path, place: LaunchPlace) -> Result<PathBuf, OpError> {
    let (LaunchPlace::Host, Some(homes), Some(name)) = (place, home.parent(), home.file_name())
    else {
        return Ok(home.to_owned());
    };
    // The home itself does not exist before its first sync, while the directory of the homes does.
    let resolved = std::fs::canonicalize(homes).map_err(|error| {
        OpError::new(
            ErrorCode::IoError,
            format!("{}: cannot be resolved: {error}", Escaped(homes.display())),
        )
    })?;
    Ok(resolved.join(name))
}

/// Where the launch of `session` from `prepared` places the files it names by role.
///
/// # Panics
///
/// When the run does not own `session`.
fn file_locations(
    cx: &Context,
    run: &Run,
    session: &SessionId,
    prepared: &PreparedRun<'_>,
    environments: &Environments,
) -> FileLocations {
    // Placed arguments name the Pandra that runs where the harness does.
    let pandra_bin = if prepared.plan.backend.vm().is_some() {
        PathBuf::from(GUEST_PANDRA_BIN)
    } else {
        cx.pandra_bin().to_owned()
    };
    FileLocations {
        generation: Some(prepared.assets.generation.dir.clone()),
        home: environments.home_dir(run.session(session).home_id()),
        workspace: PathBuf::from(&run.session(session).workspace.path),
        pandra_bin,
        run: launch_dir(cx.dirs().data_dir(), run.id()),
        socket: None,
    }
}

/// Starts the attached launch of the server `server` and the client of `client`, relaying
/// through `relay`, with the socket beside the owner's control socket, and records it. The client
/// makes no model request, so it gets the environment `inherited` and the run's environment of
/// `run_env` without the configured variables or the run's additions, its own variables, and the
/// build's. In the run's `vm`, both run in the guest: the server with the hook forward, and the
/// client connected to the guest's end of a forward to the socket. A launch with a `setup` runs
/// it first, where the server runs, and the server then starts on the files the setup wrote. A
/// TUI run hands the terminal over once the setup ended and both commands are written, just
/// before they start.
async fn start_attached(
    (cx, plan): (&Context, &RunPlan),
    run: &mut Run,
    server: ProcessSpec,
    ((relay, mut client, setup), vm): (AttachedParts, Option<&VmRun>),
    mut locations: FileLocations,
    (run_env, inherited): (&RunEnv<'_>, &EnvVars),
) -> Result<Started, OpError> {
    let harness = &plan.harness;
    let control = run
        .record()
        .socket
        .as_deref()
        .expect("a run names its owner's control socket");
    // Its path fits a socket's, so the same path with another extension does too.
    let socket = Path::new(control).with_extension(ATTACHED_EXTENSION);
    locations.socket = Some(match vm {
        Some(vm) => vm.channel().guest_path(GUEST_CODEX_SOCKET),
        None => socket.clone(),
    });
    client.extend(Vec::new(), installation::launch_env(harness));
    let variables = locations
        .resolve_env(&client)
        .map_err(|error| launch_failed(&error))?;
    let run_env = RunEnv {
        configured: Vec::new(),
        ..*run_env
    };
    let env = env::child_env_of(inherited, &run_env, variables);
    let client = process_spec(&harness.path, &client, &locations, env, StdioMode::Terminal)
        .map_err(|error| launch_failed(&error))?;
    let (mut server, client) = match vm {
        Some(vm) => (
            guest_spec(vm, run, server, 0)?,
            guest_client_spec(vm, client, &socket)?,
        ),
        None => (server, client),
    };
    if let Some((setup, codec)) = setup {
        setup::run_setup(cx, run, (setup, vm), codec, plan).await?;
        server.mark_written();
    }
    take_terminal(cx, plan.interaction)?;
    let stop = run.control().stop_token().clone();
    let attached = Attached::start(&server, &client, &socket, relay, stop)
        .map_err(|error| launch_failed(&error))?;
    record_started(run, Started::Attached(Box::new(attached))).await
}

/// What an attached launch adds to its server: the relay, the client's description, and the
/// setup's spec and codec, when it has one.
type AttachedParts = (
    Box<dyn Relay>,
    LaunchDescription,
    Option<(ProcessSpec, Box<dyn Codec>)>,
);

/// The extension of an attached launch's socket, which replaces the control socket's `.sock`.
const ATTACHED_EXTENSION: &str = "tui";

/// Starts the process of `spec`, on pipes with `codec` or on the terminal without one, and records
/// it in the run's record.
pub(crate) async fn start_process(
    run: &mut Run,
    spec: &ProcessSpec,
    codec: Option<Box<dyn Codec>>,
    sign_in: Option<SignIn>,
) -> Result<Started, OpError> {
    let started = match codec {
        Some(codec) => Started::Driven {
            process: launch(spec).map_err(|error| launch_failed(&error))?,
            codec,
            sign_in,
        },
        None => {
            Started::Terminal(TerminalSession::start(spec).map_err(|error| launch_failed(&error))?)
        }
    };
    record_started(run, started).await
}

/// Records the process of `started` in the run's record, the client of an attached launch, and
/// stops what started when the record cannot be written.
async fn record_started(run: &mut Run, started: Started) -> Result<Started, OpError> {
    let (pid, started_at) = match &started {
        Started::Driven { process, .. } => (process.pid(), process.started_at()),
        Started::Terminal(session) => (session.pid(), session.started_at()),
        Started::Attached(attached) => (attached.pid(), attached.started_at()),
    };
    if let Err(error) = run.record_launch(LaunchRecord {
        pid,
        started_at: started_at.to_owned(),
    }) {
        // Dropping a driven process closes its input, and a harness waiting for its prompt ends
        // on that; one on the terminal has no input to close and would hold the terminal on, so
        // it is killed, and waited for so that the terminal's modes come back.
        match started {
            Started::Terminal(mut session) => {
                session.forward(StopSignal::Kill);
                let _ = session.wait().await;
            }
            Started::Attached(attached) => attached.abort().await,
            Started::Driven { .. } => {}
        }
        return Err(error);
    }
    Ok(started)
}

/// Records the conversation the harness named as the session's, so that a resume finds it: a
/// harness that chooses its own ID, such as one that starts a thread, names it only here. A
/// conversation the record already has keeps the file it has when the harness names none; another
/// gets the file the adapter places in `home` for its ID, if any. The caller stops the harness
/// when the record cannot be written.
fn record_named_conversation(
    cx: &Context,
    run: &mut Run,
    session: &SessionId,
    controller: &mut Controller,
    (adapter, home): (&dyn Adapter, &Path),
) -> Result<(), OpError> {
    let Some((id, path)) = controller.take_conversation() else {
        return Ok(());
    };
    mark_active(cx, run, session)?;
    let known = run.session(session).conversation.as_ref();
    if known.is_some_and(|known| known.id == id && (path.is_none() || known.path == path)) {
        return Ok(());
    }
    let path = match path {
        Some(path) => Some(path),
        None => adapter
            .named_conversation_file(&id)
            .map(|file| require_utf8(&home.join(file.path)).map(str::to_owned))
            .transpose()?,
    };
    run.update_session(cx, session, |record| {
        record.conversation = Some(NativeConversation { id, path });
    })
}

/// The method of the target's credential, which the adapter sees instead of its value.
fn credential_method(plan: &RunPlan) -> Option<&'static CredentialMethod> {
    let credential = plan.settings.credential.as_ref()?;
    crate::run::credential::method_of(plan.harness.adapter, &credential.variable)
}

/// Completes the adapter's description with the run's own files and variables.
fn complete_description(
    launched: &mut LaunchDescription,
    (adapter, place): (&dyn Adapter, LaunchPlace),
    configured: &[(OsString, OsString)],
    additions: LaunchAdditions,
    harness: &PlannedHarness,
) {
    // Variables imported from the host settings are there only to reuse the login, so one the
    // configuration sets is the configuration's; the adapter's own variables stay, and in a
    // guest the settings it sets there.
    let reserved = adapter.env_reserved();
    let guest = match place {
        LaunchPlace::Guest => adapter.guest_env(),
        LaunchPlace::Host => &[],
    };
    launched.env.retain(|(name, _)| {
        reserved.iter().chain(guest).any(|own| name == own)
            || !configured.iter().any(|(set, _)| set == name)
    });
    launched.extend(additions.files, additions.env);
    // The credential last, under the variable the launch reads it by, so that it replaces
    // whatever the adapter or the snapshot set there.
    if let Some((variable, text)) = additions.credential {
        let variable = launched.credential_variable.unwrap_or(variable);
        launched.extend(Vec::new(), vec![(variable.into(), text)]);
    }
    // The build's own variables, such as the musl build's, after the adapter's.
    launched.extend(Vec::new(), installation::launch_env(harness));
}

/// Writes the session's home: the adapter's entries, the launch's links, and the run's own files
/// `added`, such as a guest login's, in one sync that places them without following anything
/// planted in the home, then the keys the launch sets in the harness's own JSON files. A relative
/// link to a host file is taken from `current_dir`, the directory Pandra started in.
fn sync_home(
    environments: &Environments,
    run: &mut Run,
    session: &SessionId,
    (prepared, updates, added): (&PreparedRun<'_>, &[HomeUpdate], Vec<HomeItem>),
    (locations, current_dir): (&FileLocations, &Path),
) -> Result<(), OpError> {
    let mut items = home_items(&prepared.assets.home, locations)?;
    items.extend(home_updates(updates, locations, current_dir)?);
    items.extend(added);
    let home = *run.session(session).home_id();
    let home_lock = run.take_home_lock(session)?;
    environments.sync_home(home_lock, &home, &prepared.assets.generation, &items)?;
    for update in updates {
        if let HomeUpdate::JsonKeys { path, keys } = update {
            apply_json_keys(&locations.home, path, keys).map_err(|error| launch_failed(&error))?;
        }
    }
    Ok(())
}

/// Records the transcript the harness will write as the session's conversation, when the adapter
/// knows where it goes.
fn record_conversation(
    cx: &Context,
    run: &mut Run,
    session: &SessionId,
    adapter: &dyn Adapter,
    conversation: &ConversationStart,
    locations: &FileLocations,
) -> Result<(), OpError> {
    let native = native_id(conversation);
    if let Some(file) = adapter.conversation_file(&native) {
        let path = locations
            .place(&file)
            .map_err(|error| launch_failed(&error))?;
        let conversation = NativeConversation {
            id: native,
            path: Some(require_utf8(&path)?.to_owned()),
        };
        if run.session(session).conversation.as_ref() != Some(&conversation) {
            run.update_session(cx, session, |record| {
                record.conversation = Some(conversation);
            })?;
        }
    }
    Ok(())
}

/// Checks a harness that reported it is ready against what the run asked for, then waits for its
/// MCP servers, in the session's `home` for a harness that reports none: warns about each one
/// that is not required and did not connect, and fails when a required one did not. A harness
/// that fails a check is stopped, without the prompt.
async fn ready_for_prompt(
    cx: &Context,
    mut controller: Controller,
    (report, home): (&HarnessReport, &Path),
    plan: &RunPlan,
    conversation: &ConversationStart,
) -> Result<Controller, OpError> {
    let own_sign_in = controller.sign_in();
    let checked = check_ready(report, &failure_steps(plan, own_sign_in)).and_then(|warnings| {
        refuse_listed_command(
            &report.commands,
            plan.harness.adapter.literal_prompts(),
            &plan.prompt,
        )?;
        Ok(warnings)
    });
    match checked {
        Ok(warnings) => {
            for warning in warnings {
                cx.emit(Event::Warning(warning));
            }
        }
        Err(error) => {
            // The harness has no prompt yet, so it is only stopped; the readiness error is the
            // one to report however that goes.
            let _ = controller.close(cx).await;
            return Err(error);
        }
    }
    let expected = &plan.mcp.servers;
    let statuses = match plan.harness.adapter.server_status_dir() {
        Some(dir) if !expected.is_empty() => {
            let dirs = (cx.dirs().data_dir(), home.join(dir));
            (controller.listed_servers(cx, (dirs.0, &dirs.1), expected)).await
        }
        _ => controller.servers(cx, expected).await,
    }
    .map_err(|error| harness_error(error, plan, conversation, own_sign_in))?;
    let verdict = decide_servers(
        &plan.mcp.servers,
        &statuses,
        &plan.mcp.agent,
        plan.harness.adapter,
    );
    for warning in verdict.warnings {
        cx.emit(Event::Warning(warning));
    }
    if let Some(error) = verdict.failure {
        // As for a readiness error: the prompt was not handed over.
        let _ = controller.close(cx).await;
        return Err(error);
    }
    Ok(controller)
}

/// The harness's ID of the conversation a launch starts or continues. A new conversation gets
/// the session's ID in UUID form, which an adapter that names the conversation itself passes, as
/// Claude Code's does with `--session-id`.
fn native_id(conversation: &ConversationStart) -> String {
    match conversation {
        ConversationStart::New { session } => session.as_uuid(),
        ConversationStart::Resume { native, .. } => native.clone(),
    }
}

/// A launch's links as items of the home, with every target placed. A link to a host file whose
/// path is relative, such as one under a relative `CODEX_HOME`, points under `current_dir`, where
/// the user's own harness started there finds it. The missing directories of a link to a host
/// file are created with mode 0700, so the harness can write a file that does not exist yet, such
/// as a first login, through the link. The keys it sets in the harness's own files are no items:
/// the harness owns those files, so a later sync never removes them.
fn home_updates(
    updates: &[HomeUpdate],
    locations: &FileLocations,
    current_dir: &Path,
) -> Result<Vec<HomeItem>, OpError> {
    updates
        .iter()
        .filter_map(|update| match update {
            HomeUpdate::Link { path, target } => Some((path, target)),
            HomeUpdate::JsonKeys { .. } => None,
        })
        .map(|(path, target)| {
            let target = match target {
                LinkTarget::Host(path) => {
                    let path = current_dir.join(path);
                    if let Some(dir) = path.parent() {
                        pandra_fs::create_private_dirs(dir).map_err(|source| {
                            OpError::from(FsError::Io {
                                operation: "create the directory",
                                path: dir.to_owned(),
                                source,
                            })
                        })?;
                    }
                    path
                }
                LinkTarget::Role(role) => locations
                    .place(role)
                    .map_err(|error| launch_failed(&error))?,
            };
            Ok(HomeItem::Link {
                path: path.clone(),
                target,
            })
        })
        .collect()
}

/// The adapter's home entries with every link target placed.
fn home_items(entries: &[HomeEntry], locations: &FileLocations) -> Result<Vec<HomeItem>, OpError> {
    entries
        .iter()
        .map(|entry| {
            Ok(match entry {
                HomeEntry::File {
                    path,
                    contents,
                    mode,
                } => HomeItem::File {
                    path: path.clone(),
                    contents: contents.clone(),
                    mode: *mode,
                },
                HomeEntry::Link { path, target } => HomeItem::Link {
                    path: path.clone(),
                    target: locations
                        .place(target)
                        .map_err(|error| launch_failed(&error))?,
                },
            })
        })
        .collect()
}

/// The error for a launch the adapter refused.
fn launch_refused(error: &LaunchError) -> OpError {
    let code = match error {
        LaunchError::Unsupported { .. } => ErrorCode::NotSupportedYet,
        LaunchError::SkillsArgumentTooLong => ErrorCode::WorkspaceSkillsTooMany,
        LaunchError::InvalidConversation { .. } => ErrorCode::SessionUnavailable,
    };
    OpError::new(code, error_chain(error))
}
