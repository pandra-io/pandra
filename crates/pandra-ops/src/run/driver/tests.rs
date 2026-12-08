mod background;
mod children;
mod lifecycle;
mod messages;
mod relay;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pandra_backend::{FileLocations, ProcessSpec, launch, process_spec};
use pandra_fs::{Dirs, EnvVars};
use pandra_harness::{Adapter, FileRole, LaunchArg, LaunchDescription, StdioMode};
use pandra_harness_claude::{ClaudeCode, ClaudeCodec, CodecConfig};
use pandra_protocol::{
    ConversationUpdate, HarnessKind, Identity, InteractionMode, Outcome, RunId, SessionId,
};
use pandra_state::{AgentRef, NestedLimits, RunAncestry, SessionRecord, Sessions, Store};
use pandra_test_support::{
    HarnessFixture, INITIALIZED_ACK, PROMPT_ACK, Scenario, Step, TempDir, hermetic_env,
    workspace_bin,
};
use serde_json::{Value, json};

use super::requests::{RELAY_QUEUE, RelayedRequest};
use super::*;
use crate::events::EventSink;
use crate::run::RemoveOnExit;
use crate::run::Run;
use crate::run::login_steps::LoginSteps;
use crate::run::mcp::PlannedServer;
use crate::run::message::MessageWaits;
use crate::run::plan::PinnedCommand;
use crate::run::plan::{PinnedOptions, PinnedPrompt, PreflightMode, pinned_command};
use crate::run::{
    NewSession, PlannedWorkspace, RunOwner, SessionPackage, allocate_run_id, allocate_session_id,
};
use crate::testing::ContextBuilder;
use crate::{Context, Remediation};
use crate::{ContextOptions, InitRequest, LockfileMode, build_project, init};
use pandra_backend::{ExitInfo, ExitStatus};
use pandra_fs::CancelToken;
use pandra_harness::{
    Codec, HarnessReport, HarnessRequest, LiteralPrompts, McpServerStatus, McpStatus,
    RequestAnswer, SubmissionId, TurnEnd,
};
use pandra_protocol::{CommandLine, ErrorCode, Event, Origin, PermissionMode};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// The conversation ID the fake harness is started with, which it reports back.
const CONVERSATION: &str = "6f1c2a8e-0d4b-4c1e-9a7f-3b2d1e0c9f8a";

/// A wait a row needs, short so that the tests stay fast.
const SHORT: Duration = Duration::from_millis(200);

/// A wait a row must skip: longer than [`LIMIT`], so taking it fails the row.
const LONG: Duration = Duration::from_secs(60);

/// The longest a test waits for anything it expects; it only bounds a failing test.
const LIMIT: Duration = Duration::from_secs(10);

/// How often a test looks again for a file or a lock.
const POLL: Duration = Duration::from_millis(5);

/// How long the control socket waits for a message in these tests: longer than any row takes
/// unless the row is about the wait.
const WAITS: MessageWaits = MessageWaits {
    send: LIMIT,
    answer: LIMIT,
};

/// The file the fake harness creates once it has read the interrupt request.
const INTERRUPT_ACK: &str = "interrupt.ack";

/// Keeps every event.
#[derive(Debug, Default)]
struct Recorded(Mutex<Vec<Event>>);

impl EventSink for Recorded {
    fn emit(&self, event: Event) {
        self.0.lock().expect("not poisoned").push(event);
    }
}

/// Limits whose every wait is one a row must skip.
fn limits() -> DriverLimits {
    DriverLimits {
        ready: LONG,
        interrupt_grace: LONG,
        term_grace: LONG,
        close_grace: LONG,
        ..DriverLimits::PRODUCTION
    }
}

/// What a fixture's run starts with, beside its harness's scenario.
struct Start {
    options: ContextOptions,
    /// How long the control socket waits for a message.
    waits: MessageWaits,
    /// The run's parent run, which makes it a child run.
    parent_run: Option<RunId>,
}

impl Default for Start {
    fn default() -> Self {
        Self {
            options: ContextOptions::default(),
            waits: WAITS,
            parent_run: None,
        }
    }
}

/// A run with one session in a home of its own, whose harness is the fake one installed in
/// `<root>/bin`.
struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    cx: Context,
    events: Arc<Recorded>,
    cancel: CancelToken,
    hard: CancelToken,
    owner: RunOwner,
    run: Run,
    session: SessionId,
    workspace: PathBuf,
}

impl Fixture {
    /// A fixture in a new directory whose harness plays `scenario`.
    async fn new(scenario: &Scenario) -> (Fixture, HarnessFixture) {
        Self::start(scenario, Start::default()).await
    }

    /// Begins a run in a new directory that creates a session, as the headless run does, with
    /// `start` and the harness playing `scenario`.
    async fn start(scenario: &Scenario, start: Start) -> (Fixture, HarnessFixture) {
        let temp = TempDir::new();
        let root = temp.path().to_path_buf();
        let harness = install(&root, scenario);
        let session = allocate_session_id().expect("an ID");
        let Start {
            options,
            waits,
            parent_run,
        } = start;
        let project = root.join("reviewer");
        fs::create_dir_all(&project).expect("create the project directory");
        let events = Arc::new(Recorded::default());
        let cancel = CancelToken::new();
        let hard = CancelToken::new();
        let cx = ContextBuilder::new(&project)
            .vars(hermetic_env(&root))
            .pandra_bin(workspace_bin("pandra"))
            .options(options)
            .build()
            .expect("HOME is set")
            .with_events(Arc::<Recorded>::clone(&events))
            .with_cancel(cancel.clone())
            .with_hard_cancel(hard.clone());
        init(&cx, InitRequest::default()).await.expect("init");
        let owner = RunOwner::start_with(&cx, &root, waits).expect("start owning runs");
        let id = allocate_run_id().expect("a run ID");
        let ancestry = match parent_run {
            None => RunAncestry::root(id),
            Some(parent) => RunAncestry {
                parent_run: Some(parent),
                parent_session: None,
                root_run: parent,
                depth: 1,
            },
        };
        let mut run = Run::begin(
            &cx,
            &owner,
            id,
            InteractionMode::Headless,
            ancestry,
            NestedLimits::default(),
            None,
        )
        .expect("begin");
        let built = build_project(&cx, &project, LockfileMode::Frozen)
            .await
            .expect("build");
        let staged = Store::open(cx.dirs())
            .expect("open the store")
            .stage(&built.package)
            .expect("stage");
        let new = NewSession {
            id: session,
            name: None,
            agent: AgentRef {
                identity: Identity::LocalPath(project.to_str().expect("UTF-8").to_owned()),
                package_digest: *staged.digest(),
                approval: pandra_state::PackageApproval::default(),
            },
            target: None,
            harness: HarnessKind::ClaudeCode,
            instructions_mode: None,
            added_instructions: Vec::new(),
            workspace: PlannedWorkspace::Generated,
            package: SessionPackage::Publish(staged),
            lineage: None,
            environment: None,
            shares_with: None,
            preload: None,
            vm: None,
        };
        run.create_session(&cx, new).await.expect("created");
        let workspace = run.make_workspace(&cx, &session).expect("workspace made");
        let fixture = Fixture {
            _temp: temp,
            root: root.clone(),
            cx,
            events,
            cancel,
            hard,
            owner,
            run,
            session,
            workspace,
        };
        (fixture, harness)
    }

    /// The fake harness with Claude Code's arguments for a new conversation in auto mode.
    fn spec(&self) -> ProcessSpec {
        self.spec_with(&[
            "-p",
            "--session-id",
            CONVERSATION,
            "--permission-mode",
            "auto",
        ])
    }

    /// The fake harness with the arguments `args`.
    fn spec_with(&self, args: &[&str]) -> ProcessSpec {
        self.spec_with_env(args, &[])
    }

    /// A spec as [`spec_with`](Self::spec_with) makes it, whose harness runs with `env`.
    fn spec_with_env(&self, args: &[&str], env: &[(&str, &str)]) -> ProcessSpec {
        let description = LaunchDescription {
            args: args
                .iter()
                .map(|arg| LaunchArg::Text((*arg).into()))
                .collect(),
            env: Vec::new(),
            files: Vec::new(),
            cwd: FileRole::Workspace,
            home_updates: Vec::new(),
            sign_in: None,
            credential_variable: None,
        };
        let locations = FileLocations {
            generation: None,
            home: self.root.join("harness-home"),
            workspace: self.workspace.clone(),
            pandra_bin: workspace_bin("pandra"),
            run: self.root.join("launch"),
            socket: None,
        };
        process_spec(
            &harness_dir(&self.root).join("claude"),
            &description,
            &locations,
            env.iter()
                .map(|(name, value)| ((*name).into(), (*value).into()))
                .collect(),
            StdioMode::Pipes,
        )
        .expect("a process spec")
    }

    /// Launches the fake harness and waits for its readiness report.
    async fn open(
        &mut self,
        limits: DriverLimits,
    ) -> Result<(Controller, HarnessReport), DriveError> {
        let process = launch(&self.spec()).expect("launched");
        Controller::open(&self.cx, &self.run, process, codec(), limits).await
    }

    /// A controller of a harness that is ready as the run asked.
    async fn ready(&mut self, limits: DriverLimits) -> Controller {
        let (controller, report) = bounded(self.open(limits)).await.expect("ready");
        check_ready(&report, &steps(&pinned(), &login_steps())).expect("ready as asked");
        controller
    }

    async fn submit(&mut self, controller: &mut Controller) -> Result<TurnEnd, DriveError> {
        self.submit_with(controller, &CancelToken::new()).await
    }

    /// Submits a prompt whose turn `turn_cancel` cancels.
    async fn submit_with(
        &mut self,
        controller: &mut Controller,
        turn_cancel: &CancelToken,
    ) -> Result<TurnEnd, DriveError> {
        let submission = SubmissionId::from_random_bytes([7; 16]);
        let prompt = "Review the diff.";
        controller
            .submit(
                &self.cx,
                &mut self.run,
                &self.session,
                submission,
                prompt,
                turn_cancel,
            )
            .await
    }

    /// The session's record, as the next process reads it.
    fn record(&self) -> SessionRecord {
        read_record(&self.root, &self.session)
    }

    /// The activity events, in order.
    fn run_events(&self) -> Vec<Event> {
        let events = self.events.0.lock().expect("not poisoned");
        events
            .iter()
            .filter(|event| matches!(event, Event::Activity(_)))
            .cloned()
            .collect()
    }
}

fn harness_dir(root: &Path) -> PathBuf {
    root.join("bin")
}

fn install(root: &Path, scenario: &Scenario) -> HarnessFixture {
    let dir = harness_dir(root);
    fs::create_dir_all(&dir).expect("create the harness directory");
    HarnessFixture::install(&dir, scenario)
}

/// The command the bypass step names, as the headless run passes its own.
/// The run's own command, `pandra run reviewer --headless --prompt ...`.
fn pinned() -> PinnedCommand {
    let cx = ContextBuilder::new("/work/reviewer")
        .var("HOME", "/home/u")
        .pandra_bin(workspace_bin("pandra"))
        .build()
        .expect("HOME is set");
    pinned_command(
        &cx,
        "run",
        "reviewer",
        PinnedOptions {
            workspace: None,
            output_schema: None,
            provider: None,
            target: None,
            harness: None,
            interaction: InteractionMode::Headless,
            prompt: Some(PinnedPrompt::Placeholder),
            prompt_append: &[],
            mode: PreflightMode::Run,
            name: None,
            remove: RemoveOnExit::Keep,
            harness_args: &[],
            options: &crate::RunOptions::default(),
        },
    )
}

fn bypass() -> CommandLine {
    pinned().bypass()
}

/// The steps of a failed auto-mode run of `pinned` on Claude Code, which signs in as `login`
/// says.
fn steps<'a>(pinned: &'a PinnedCommand, login: &'a LoginSteps) -> FailureSteps<'a> {
    FailureSteps {
        pinned,
        permission: PermissionMode::Auto,
        sign_in: ClaudeCode::new().sign_in(),
        login,
        model_origin: None,
        auto_needs: None,
    }
}

/// The steps that give Claude Code a login, as a run without a configuration file names them.
fn login_steps() -> LoginSteps {
    LoginSteps {
        harness_login: CommandLine::new(["pandra", "harness", "login", "claude-code"]),
        target: Remediation {
            command: CommandLine::new(
                "pandra config target set NAME --harness claude-code --login api-key --secret SECRET"
                    .split(' '),
            ),
            needs_user: true,
            description: "use a target with an API key".to_owned(),
        },
        target_args: "target set NAME --harness claude-code --login api-key --secret SECRET"
            .split(' ')
            .map(str::to_owned)
            .collect(),
        harness: ("claude-code", "Claude Code"),
    }
}

/// The resume of a session, `pandra resume SESSION --prompt ...`.
fn resume_pinned() -> PinnedCommand {
    let cx = ContextBuilder::new("/work/reviewer")
        .var("HOME", "/home/u")
        .pandra_bin(workspace_bin("pandra"))
        .build()
        .expect("HOME is set");
    pinned_command(
        &cx,
        "resume",
        "s1",
        PinnedOptions {
            workspace: None,
            output_schema: None,
            provider: None,
            target: None,
            harness: None,
            interaction: InteractionMode::Headless,
            prompt: Some(PinnedPrompt::Placeholder),
            prompt_append: &[],
            mode: PreflightMode::Run,
            name: None,
            remove: RemoveOnExit::Keep,
            harness_args: &[],
            options: &crate::RunOptions::default(),
        },
    )
}

/// The commands of `steps`, as printed.
fn commands(steps: &[pandra_protocol::RemediationStep]) -> Vec<&str> {
    steps
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default())
        .collect()
}

/// The code of the error a run reports for `error`.
fn code(error: DriveError) -> ErrorCode {
    error
        .into_op_error(&steps(&pinned(), &login_steps()))
        .code()
}

fn codec() -> Box<dyn Codec> {
    Box::new(ClaudeCodec::new(CodecConfig::new(CONVERSATION.to_owned())))
}

fn read_record(root: &Path, session: &SessionId) -> SessionRecord {
    let dirs = Dirs::from_env(&EnvVars::from_vars([(
        "HOME".into(),
        root.join("home").into(),
    )]))
    .expect("HOME is set");
    Sessions::open(&dirs)
        .expect("open the sessions")
        .read(session)
        .expect("a readable record")
        .expect("a record")
}

/// What the fake harness read, as the kind of each line: `user`, or a control request's
/// subtype.
fn received(harness: &HarnessFixture) -> Vec<String> {
    let invocations = harness.invocations();
    let [invocation] = invocations.as_slice() else {
        panic!("one start of the harness: {invocations:?}");
    };
    invocation
        .stdin
        .iter()
        .map(|line| {
            let line: Value = serde_json::from_str(line).expect("JSON lines");
            let kind = match line["type"].as_str() {
                Some("control_request") => line["request"]["subtype"].as_str(),
                other => other,
            };
            kind.unwrap_or_default().to_owned()
        })
        .collect()
}

/// Fails the test when `future` does not finish within [`LIMIT`].
async fn bounded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(LIMIT, future)
        .await
        .expect("finished within the limit")
}

/// Waits until the fake harness created `file`, an acknowledgement its scenario names.
async fn acknowledged(path: PathBuf) {
    bounded(async {
        while !path.exists() {
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
}

/// The steps of [`Scenario::answer`] up to the report that the turn started, then `tail`.
fn after_prompt(tail: impl IntoIterator<Item = Step>) -> Scenario {
    let mut scenario = Scenario::answer("unused");
    let started = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["subtype"] == "init"))
        .expect("the turn starts");
    scenario.steps.truncate(started + 1);
    scenario.steps.extend(tail);
    scenario
}

/// `scenario` with its last steps, which wait for the input to close and exit, replaced.
fn ending(mut scenario: Scenario, tail: impl IntoIterator<Item = Step>) -> Scenario {
    let ends = [Step::WaitEof, Step::Exit(0)];
    assert!(scenario.steps.ends_with(&ends), "{:?}", scenario.steps);
    scenario.steps.truncate(scenario.steps.len() - ends.len());
    scenario.steps.extend(tail);
    scenario
}

/// Reads the interrupt request, then acknowledges it.
fn expect_interrupt() -> Step {
    Step::Expect {
        pattern: json!({"type": "control_request", "request": {"subtype": "interrupt"}}),
        bind: BTreeMap::new(),
        ack: Some(INTERRUPT_ACK.to_owned()),
    }
}

/// A VM that stopped keeps its console's lines in the details, also when ssh failed before the
/// harness's end was known.
#[test]
fn a_stopped_vm_keeps_its_console_without_an_end() {
    let lines = vec!["kernel panic".to_owned()];
    let error = DriveError::ended(DriveErrorKind::GuestLost(GuestLoss::VmStopped(lines)), None);

    let error = error.into_op_error(&steps(&pinned(), &login_steps()));

    assert_eq!(
        (error.code(), error.to_error_object().details),
        (
            ErrorCode::HarnessExited,
            Some(json!({ "console": ["kernel panic"] }))
        )
    );
}

#[test]
fn a_harness_that_reports_no_login_names_both_ways() {
    let failure = HarnessFailure {
        kind: FailureKind::NotLoggedIn,
        message: "Invalid API key · Please run /login".to_owned(),
    };
    let error = DriveError::ended(DriveErrorKind::Failed(failure), None);

    let error = error.into_op_error(&steps(&pinned(), &login_steps()));

    assert_eq!(error.code(), ErrorCode::HarnessNotLoggedIn);
    assert_eq!(
        commands(&error.to_error_object().remediation),
        [
            "pandra harness login claude-code",
            "pandra config target set NAME --harness claude-code --login api-key --secret SECRET",
            "pandra run reviewer --target NAME --headless --prompt ...",
        ]
    );
}
