//! TUI runs: every conversation the harness reports becomes or activates a session, a turn in a
//! conversation another process holds or Pandra never recorded is blocked, `--rm` removes what the
//! run created, and the sessions of one run share the launch session's harness home and workspace,
//! which stay until the last of them is removed.
//!
//! The fake harness plays a TUI that waits for a signal, on the test's own standard streams; a
//! scripted hook client reports switches and asks for turns through the run's control socket, as
//! `pandra __tui-hook` does, then stops the run.

use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::common::runs::request;
use crate::common::{Recorder, link_license_files, warnings_before_session};
use pandra_ops::session::{
    RemoveSessionsRequest, ResumePrompt, ResumeRequest, SessionChoice, resume_in, session_rm,
};
use pandra_ops::testing::{ContextBuilder, begin_root};
use pandra_ops::{
    Context, ContextOptions, ControlClient, ControlError, Force, InitRequest, NewSession,
    OperationLimits, PlannedWorkspace, PromptChoice, RemoveOnExit, Run, RunOutcome, RunOwner,
    RunRequest, SessionPackage, TuiOutcome, WorkspaceChoice, allocate_session_id, init, run_in,
    run_tui_in,
};
use pandra_protocol::{
    ErrorCode, ErrorObject, Event, InteractionMode, IssueCode, RunId, SessionId, TuiSource, TuiTurn,
};
use pandra_state::{LockAttempt, NativeConversation, RunRecord, SessionRecord, Sessions, home_dir};
use pandra_test_support::{
    GitFixture, HarnessFixture, Invocation, Scenario, Step, TempDir, hermetic_env, link_git,
    workspace_bin,
};

mod added;
mod agy_effort;
mod codex;
// The Console key is read from a file on Linux only.
#[cfg(target_os = "linux")]
mod session_login;
mod sessions;
mod shared_home;
mod skills;
mod turns;
mod workspace;

/// The project `reviewer` made by `pandra init` and committed in a repository, as the current
/// directory of runs with the fake harness on `PATH`.
struct Fixture {
    temp: TempDir,
    harness: HarnessFixture,
    cx: Context,
    events: Arc<Recorder>,
    owner: RunOwner,
}

impl Fixture {
    async fn new() -> Self {
        Self::with(&Scenario::answer("done")).await
    }

    /// A fixture whose fake harness plays `scenario`.
    async fn with(scenario: &Scenario) -> Self {
        Self::with_program("claude", scenario).await
    }

    /// A fixture whose fake harness, on `PATH` as `program`, plays `scenario`.
    async fn with_program(program: &str, scenario: &Scenario) -> Self {
        Self::with_limits(program, scenario, OperationLimits::default()).await
    }

    /// [`Self::with_program`], with the bounds `limits` in place of the specified ones.
    async fn with_limits(program: &str, scenario: &Scenario, limits: OperationLimits) -> Self {
        let options = ContextOptions {
            limits,
            ..ContextOptions::default()
        };
        Self::with_options(program, scenario, options).await
    }

    /// [`Self::with_program`], with `options` in place of the default ones.
    async fn with_options(program: &str, scenario: &Scenario, options: ContextOptions) -> Self {
        let temp = TempDir::new();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).expect("create the harness directory");
        let harness = HarnessFixture::install_as(&bin, program, scenario);
        let repo = GitFixture::init(&temp.path().join("reviewer"));
        // The fake harness and the host's `git` only: the host's directories may hold real
        // harnesses.
        link_git(&bin);
        let events = Arc::new(Recorder::default());
        let cx = ContextBuilder::new(repo.path())
            .vars(hermetic_env(temp.path()))
            .var("PATH", bin)
            .var("GIT_CONFIG_NOSYSTEM", "1")
            .pandra_bin(workspace_bin("pandra"))
            .options(options)
            .build()
            .expect("HOME is set")
            .with_events(Arc::<Recorder>::clone(&events));
        init(&cx, InitRequest::default()).await.expect("init");
        repo.commit_all("the agent");
        let owner = RunOwner::start_in(&cx, temp.path()).expect("start owning runs");
        Self {
            temp,
            harness,
            cx,
            events,
            owner,
        }
    }

    /// A finished headless run of the project in a worktree, whose session can be resumed.
    async fn worktree_session(&self) -> SessionId {
        self.session_in(WorkspaceChoice::Worktree).await
    }

    /// A finished headless run of the project in `workspace`, whose session can be resumed.
    async fn session_in(&self, workspace: WorkspaceChoice) -> SessionId {
        let request = RunRequest {
            workspace,
            ..request()
        };
        let outcome: RunOutcome = run_in(&self.cx, request, self.temp.path()).await;
        assert_eq!(outcome.exit_code(), 0, "{:?}", self.events);
        outcome.result.session_id.expect("a session was created")
    }

    /// A TUI run that took the idle session `id`, as a TUI resume does.
    fn take(&self, id: &SessionId) -> Run {
        let mut run = begin_root(&self.cx, &self.owner, InteractionMode::Tui, None).expect("begin");
        let LockAttempt::Acquired(lock) = self.sessions().try_lock_session(id).expect("tried")
        else {
            panic!("session {id} is free");
        };
        run.activate_session(&self.cx, id, lock).expect("activated");
        run
    }

    /// Creates, in `run`, a session that shares the home and workspace of `shared`, with a
    /// conversation to resume.
    async fn create_sharing(&self, run: &mut Run, shared: &SessionId) -> SessionId {
        let agent = run.session(shared).agent.clone();
        let new = NewSession {
            id: allocate_session_id().expect("an ID"),
            name: None,
            agent,
            target: None,
            harness: run.session(shared).harness,
            workspace: PlannedWorkspace::Generated,
            package: SessionPackage::Stored,
            lineage: None,
            instructions_mode: None,
            added_instructions: Vec::new(),
            environment: None,
            shares_with: Some(*shared),
            preload: None,
            vm: None,
        };
        let id = run.create_session(&self.cx, new).await.expect("created");
        run.update_session(&self.cx, &id, |record| {
            record.conversation = Some(NativeConversation {
                id: id.as_uuid(),
                path: None,
            });
            record.resumable = true;
        })
        .expect("a conversation");
        id
    }

    /// The session of the last run's result.
    fn launch(&self) -> SessionId {
        self.events
            .0
            .lock()
            .expect("not poisoned")
            .iter()
            .rev()
            .find_map(|event| match event {
                Event::Result(result) => result.session_id,
                _ => None,
            })
            .expect("a result names the launch session")
    }

    async fn resume(&self, id: &SessionId) -> RunOutcome {
        self.events.0.lock().expect("not poisoned").clear();
        let request = ResumeRequest {
            session: SessionChoice::Named(id.to_string()),
            prompt: ResumePrompt::Text("Go on.".to_owned()),
            output_schema: None,
            interaction: InteractionMode::Headless,
            options: pandra_ops::RunOptions::default(),
        };
        resume_in(&self.cx, request, self.temp.path()).await
    }

    async fn rm(&self, id: &SessionId) {
        let request = RemoveSessionsRequest {
            sessions: vec![id.to_string()],
            force: Force::No,
        };
        let removed = session_rm(&self.cx, request).await.expect("removed");
        assert_eq!(removed.removed.len(), 1, "{removed:?}");
    }

    fn sessions(&self) -> Sessions {
        Sessions::open(self.cx.dirs()).expect("open the sessions")
    }

    fn record(&self, id: &SessionId) -> SessionRecord {
        self.sessions()
            .read(id)
            .expect("a readable record")
            .expect("a record")
    }

    fn run_record(&self, id: &RunId) -> RunRecord {
        self.sessions()
            .read_run(id)
            .expect("a readable run record")
            .expect("a run record")
    }

    fn home(&self, id: &SessionId) -> PathBuf {
        home_dir(self.cx.dirs().data_dir(), id)
    }

    /// The message of the busy error the last operation failed with.
    fn busy(&self, outcome: &RunOutcome) -> String {
        assert_ne!(outcome.exit_code(), 0, "{:?}", outcome.result);
        let error = self.error();
        assert_eq!(error.code, ErrorCode::SessionBusy, "{error:?}");
        error.message
    }

    /// The first error an operation reported.
    fn error(&self) -> ErrorObject {
        self.events
            .0
            .lock()
            .expect("not poisoned")
            .iter()
            .find_map(|event| match event {
                Event::Error(error) => Some(error.clone()),
                _ => None,
            })
            .expect("an error event")
    }
}

/// A TUI the user talks in: it leaves the transcript of the conversation it was started on, so
/// the session stays to resume, and waits for the signal that stops it.
pub(crate) fn tui_scenario() -> Scenario {
    Scenario {
        version: "2.1.285 (Claude Code)".to_owned(),
        steps: vec![Step::WaitSignal],
    }
    .with_transcript()
}

/// A TUI run of the project in a generated workspace, with `prompt`.
pub(crate) fn tui_request(prompt: PromptChoice, remove: RemoveOnExit) -> RunRequest {
    RunRequest {
        prompt,
        remove,
        interaction: InteractionMode::Tui,
        ..request()
    }
}

/// The hooks of a running TUI, as `pandra __tui-hook` reaches its run.
pub(crate) struct Hooks {
    pub(crate) client: ControlClient,
    pub(crate) run: RunId,
    /// The harness's start.
    pub(crate) harness: Invocation,
}

impl Hooks {
    /// Waits for the harness the TUI run started after `started` earlier TUI harnesses, and
    /// connects to its run's socket as the hooks do. On Codex it also waits for the TUI attached
    /// to that harness, its app server, one per run: a stop signals the TUI, which starts after the
    /// server, and the fake harness records its start only once it catches the signal.
    async fn connect(f: &Fixture, started: usize) -> Self {
        Self::connect_on(&f.harness, started).await
    }

    /// [`Self::connect`] to the TUI run of the fake harness `fake`, such as the guest's.
    pub(crate) async fn connect_on(fake: &HarnessFixture, started: usize) -> Self {
        let harness = nth_start(fake, started, |invocation| {
            invocation.env.contains_key("PANDRA_TUI_SOCKET")
        })
        .await;
        if harness.argv.iter().any(|arg| arg == "app-server") {
            nth_start(fake, started, |invocation| {
                invocation.argv.iter().any(|arg| arg == "--remote")
            })
            .await;
        }
        let socket = harness.env.get("PANDRA_TUI_SOCKET").expect("the socket");
        let run = harness.env.get("PANDRA_RUN_ID").expect("the run");
        let client = ControlClient::connect(Path::new(socket))
            .await
            .expect("connect");
        Self {
            client,
            run: run.parse().expect("a run ID"),
            harness,
        }
    }

    pub(crate) async fn start(
        &mut self,
        native: &str,
        source: TuiSource,
        transcript: Option<&str>,
    ) -> Result<SessionId, ControlError> {
        self.client
            .tui_session_start(&self.run, native, source, transcript)
            .await
    }

    /// Reports `native` as [`start`](Self::start) does, after writing its transcript in the run's
    /// harness home, as a harness that saved the conversation leaves it: its session stays to
    /// resume once the run ends.
    async fn start_saved(
        &mut self,
        f: &Fixture,
        native: &str,
        source: TuiSource,
    ) -> Result<SessionId, ControlError> {
        let status = self.client.status(&self.run).await.expect("status");
        let active = status.active_session.expect("an active session");
        let transcript = f
            .home(f.record(&active).home_id())
            .join(format!("{native}.jsonl"));
        fs::write(&transcript, "{}\n").expect("a transcript in the home");
        self.start(native, source, transcript.to_str()).await
    }

    pub(crate) async fn turn(&mut self, native: &str) -> TuiTurn {
        self.client
            .tui_turn_check(&self.run, native)
            .await
            .expect("answered")
    }

    pub(crate) async fn stop(mut self) {
        self.client.stop(&self.run).await.expect("stopped");
    }
}

/// Waits for the start of the harness after `earlier` others that `matches` too.
pub(crate) async fn nth_start(
    harness: &HarnessFixture,
    earlier: usize,
    matches: impl Fn(&Invocation) -> bool,
) -> Invocation {
    let deadline = Instant::now() + LIMIT;
    loop {
        let found = harness
            .invocations()
            .into_iter()
            .filter(|invocation| matches(invocation))
            .nth(earlier);
        if let Some(found) = found {
            return found;
        }
        assert!(Instant::now() < deadline, "the harness starts in time");
        tokio::time::sleep(POLL).await;
    }
}

/// The longest a test waits for the harness to start; it only bounds a failing test.
const LIMIT: Duration = Duration::from_secs(10);

/// How often a test looks again for the harness.
const POLL: Duration = Duration::from_millis(10);

/// Runs `tui` while `script` drives it, and returns what both returned. The script stops the run.
pub(crate) async fn drive<T>(
    tui: Pin<Box<impl Future<Output = TuiOutcome>>>,
    script: impl Future<Output = T>,
) -> (TuiOutcome, T) {
    tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(tui, script) })
        .await
        .expect("the TUI run ends in time")
}

/// A harness that exits at once, without a conversation.
fn exits_at_once() -> Scenario {
    Scenario {
        version: "2.1.285 (Claude Code)".to_owned(),
        steps: vec![Step::Exit(0)],
    }
}

/// The output learns that the harness takes the terminal once, after the `starting` phase.
#[tokio::test]
async fn the_harness_takes_the_terminal_after_the_starting_phase() {
    let f = Fixture::with(&exits_at_once()).await;

    let outcome = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    )
    .await;

    assert_eq!(outcome.exit_code, 0, "{:?}", f.events.events());
    let events = f.events.events();
    let starting = events.iter().position(|event| {
        matches!(
            event,
            Event::Progress {
                phase: pandra_protocol::Phase::Starting,
                ..
            }
        )
    });
    let taken: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| matches!(event, Event::HarnessTakesTerminal))
        .map(|(at, _)| at)
        .collect();
    assert!(
        starting.is_some_and(|starting| taken.len() == 1 && taken[0] > starting),
        "{events:?}"
    );
}

/// The warnings the build of the project gave are reported, each of them, before a TUI run's
/// session.
#[tokio::test]
async fn a_build_warning_is_reported_before_the_session() {
    let f = Fixture::with(&exits_at_once()).await;
    link_license_files(&f.temp.path().join("reviewer"), f.temp.path());

    let outcome = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    )
    .await;

    assert_eq!(outcome.exit_code, 0, "{:?}", f.events.events());
    assert_eq!(
        warnings_before_session(&f.events.events()),
        [
            (
                IssueCode::LicenseFileSkipped,
                "left out the license file LICENSE".to_owned()
            ),
            (
                IssueCode::LicenseFileSkipped,
                "left out the license file NOTICE".to_owned()
            ),
        ]
    );
}

/// Records events as [`Recorder`] does, and cancels the run at its `starting` phase, as Ctrl-C
/// does while a VM boots.
#[derive(Debug)]
pub(crate) struct CancelAtStarting {
    pub(crate) cancel: pandra_fs::CancelToken,
    pub(crate) events: Recorder,
}

impl pandra_ops::EventSink for CancelAtStarting {
    fn emit(&self, event: Event) {
        if let Event::Progress {
            phase: pandra_protocol::Phase::Starting,
            ..
        } = &event
        {
            self.cancel.cancel();
        }
        self.events.emit(event);
    }
}

/// A run interrupted after its `starting` phase began but before its harness starts, such as by
/// Ctrl-C while its VM boots, never opens the harness on the terminal.
#[tokio::test]
async fn an_interrupted_run_opens_no_harness() {
    let f = Fixture::with(&exits_at_once()).await;
    let sink = Arc::new(CancelAtStarting {
        cancel: f.cx.cancel().clone(),
        events: Recorder::default(),
    });
    let cx =
        f.cx.clone()
            .with_events(Arc::<CancelAtStarting>::clone(&sink));

    let outcome = run_tui_in(
        &cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    )
    .await;

    let events = sink.events.events();
    let error = events.iter().find_map(|event| match event {
        Event::Error(error) => Some(error.code),
        _ => None,
    });
    assert_eq!(
        (outcome.exit_code, error),
        (130, Some(ErrorCode::Interrupted)),
        "{events:?}"
    );
    let started = f
        .harness
        .invocations()
        .into_iter()
        .filter(|invocation| !invocation.argv.iter().any(|arg| arg == "--version"))
        .count();
    assert_eq!(started, 0, "no harness started");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::HarnessTakesTerminal)),
        "{events:?}"
    );
}

/// A TUI run gives the harness a bundled server whose arguments name the server's directory in
/// the run's generation.
#[tokio::test]
async fn a_tui_run_gives_a_bundled_server_its_directory() {
    let f = Fixture::with(&exits_at_once().recording_file("--mcp-config", "mcp.json")).await;
    let project = f.temp.path().join("reviewer");
    let table = crate::common::bundle::notes(&project, "binary");
    let definition = project.join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("read pandra.toml");
    fs::write(&definition, format!("{text}{table}")).expect("write pandra.toml");

    let outcome = run_tui_in(
        &f.cx,
        tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep),
        f.temp.path(),
    )
    .await;

    assert_eq!(outcome.exit_code, 0, "{:?}", f.events.events());
    let recorded: serde_json::Value = serde_json::from_slice(
        &fs::read(f.temp.path().join("bin/mcp.json")).expect("the recorded mcp.json"),
    )
    .expect("JSON");
    let server = &recorded["mcpServers"]["notes"];
    let root = server["args"][1]
        .as_str()
        .expect("the directory")
        .to_owned();
    let environments = f.cx.dirs().data_dir().join("environments");
    assert!(
        Path::new(&root).starts_with(&environments) && root.ends_with("/mcp/notes"),
        "{server}"
    );
    assert_eq!(server["command"], format!("{root}/bin/notes"));
}
