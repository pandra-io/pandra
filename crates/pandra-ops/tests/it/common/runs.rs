//! A project with the fake harness on `PATH`, for the tests that run it at the top level and as a
//! nested invocation, on any harness.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_fs::{CancelToken, Clock};
use pandra_ops::session::{ResumeRequest, resume_in};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Context, ContextOptions, InitRequest, LockfileMode, OutputSchemaSource, PromptChoice,
    RemoveOnExit, RunOutcome, RunRequest, WorkspaceChoice, init, run_in,
};
use pandra_protocol::{ErrorObject, Event, FinalAnswer, InteractionMode, Issue, SessionId};
use pandra_state::{SessionRecord, Sessions};
use pandra_test_support::{
    HarnessFixture, Invocation, SCENARIO_SUFFIX, Scenario, TempDir, ToolAnswer, ToolScenario,
    hermetic_env, workspace_bin,
};

use super::{Recorder, SETTLE};

/// Builds a [`RunFixture`]. Without a call that sets them, the fixture installs the fake harness
/// as `claude` answering `Done.`, reads its configuration from the default location, and gives
/// its contexts no variables besides the home and `PATH`, and the default options.
pub(crate) struct RunFixtureBuilder {
    program: String,
    scenario: Option<Scenario>,
    config_file: Option<String>,
    vars: Vec<(OsString, OsString)>,
    options: ContextOptions,
    runners: Vec<String>,
    clock: Option<Arc<dyn Clock>>,
}

impl RunFixtureBuilder {
    /// Installs the fake harness as `program`, such as `codex` or `pi`.
    pub(crate) fn program(mut self, program: &str) -> Self {
        program.clone_into(&mut self.program);
        self
    }

    /// Has the fake harness play `scenario`.
    pub(crate) fn scenario(mut self, scenario: &Scenario) -> Self {
        self.scenario = Some(scenario.clone());
        self
    }

    /// Leaves the harness off `PATH`.
    pub(crate) fn without_harness(mut self) -> Self {
        self.scenario = None;
        self
    }

    /// Writes `text` as `config.toml` in the fixture's directory, which every context reads as
    /// `--config-file` names it.
    pub(crate) fn config_file(mut self, text: &str) -> Self {
        self.config_file = Some(text.to_owned());
        self
    }

    /// Sets each variable of `vars` to its value in every context.
    pub(crate) fn vars(mut self, vars: &[(&str, &str)]) -> Self {
        self.vars.extend(
            vars.iter()
                .map(|&(name, value)| (name.into(), value.into())),
        );
        self
    }

    /// Gives every context `options`.
    pub(crate) fn options(mut self, options: ContextOptions) -> Self {
        self.options = options;
        self
    }

    /// Puts a program named after each of `runners` on `PATH` that does nothing, such as the
    /// `npx` a stdio server's command names.
    /// Its contexts' clock, in place of the system's.
    pub(crate) fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    pub(crate) fn runners(mut self, runners: &[&str]) -> Self {
        self.runners = runners.iter().map(|&runner| runner.to_owned()).collect();
        self
    }

    /// Makes the fixture, with the project made by `pandra init`.
    pub(crate) async fn build(self) -> RunFixture {
        // Under `/tmp`, since a title shows a path under it whole only up to 100 characters and
        // the temporary directory on macOS is long.
        let temp = TempDir::new_in(Path::new("/tmp"));
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).expect("create the harness directory");
        let harness = self
            .scenario
            .map(|scenario| Arc::new(HarnessFixture::install_as(&bin, &self.program, &scenario)));
        for runner in &self.runners {
            let runner = bin.join(runner);
            fs::write(&runner, "#!/bin/sh\n").expect("write the runner");
            fs::set_permissions(&runner, fs::Permissions::from_mode(0o755))
                .expect("make it executable");
        }
        fs::create_dir(temp.path().join("reviewer")).expect("create the project directory");
        let mut options = self.options;
        if let Some(text) = self.config_file {
            let file = temp.path().join("config.toml");
            fs::write(&file, text).expect("write the configuration");
            options.config_file = Some(file);
        }
        let fixture = RunFixture {
            temp,
            program: self.program,
            harness,
            vars: self.vars,
            options,
            recorder: Arc::new(Recorder::default()),
            cancel: CancelToken::new(),
            clock: self.clock,
        };
        init(&fixture.context(&[]), InitRequest::default())
            .await
            .expect("init");
        fixture
    }
}

/// A project `reviewer` made by `pandra init`, a home, and the fake harness on `PATH`. Every
/// context it makes records its events in one [`Recorder`] and stops its runs when
/// [`Self::cancel`] is cancelled.
pub(crate) struct RunFixture {
    pub(crate) temp: TempDir,
    program: String,
    harness: Option<Arc<HarnessFixture>>,
    vars: Vec<(OsString, OsString)>,
    options: ContextOptions,
    recorder: Arc<Recorder>,
    cancel: CancelToken,
    clock: Option<Arc<dyn Clock>>,
}

impl RunFixture {
    /// A builder of a fixture.
    pub(crate) fn builder() -> RunFixtureBuilder {
        RunFixtureBuilder {
            program: "claude".to_owned(),
            scenario: Some(Scenario::answer("Done.")),
            config_file: None,
            vars: Vec::new(),
            options: ContextOptions::default(),
            runners: Vec::new(),
            clock: None,
        }
    }

    pub(crate) async fn new() -> Self {
        Self::builder().build().await
    }

    /// The fixture with the fake harness playing `scenario`.
    pub(crate) async fn with_scenario(scenario: &Scenario) -> Self {
        Self::builder().scenario(scenario).build().await
    }

    /// The fake harness.
    pub(crate) fn harness(&self) -> &Arc<HarnessFixture> {
        self.harness.as_ref().expect("the harness is installed")
    }

    /// Replaces the scenario the next start of the harness plays.
    pub(crate) fn play(&self, scenario: &Scenario) {
        let path = self
            .bin()
            .join(format!("{}{SCENARIO_SUFFIX}", self.program));
        fs::write(path, serde_json::to_vec(scenario).expect("JSON")).expect("write the scenario");
    }

    /// The starts of the harness that ran a conversation, oldest first: not `--version` or
    /// another query.
    pub(crate) fn conversations(&self) -> Vec<Invocation> {
        let marker = match self.program.as_str() {
            "claude" => "-p",
            "codex" => "app-server",
            "pi" => "--mode",
            "agy" => "acp",
            other => panic!("no conversation argument known for {other}"),
        };
        self.harness()
            .invocations()
            .into_iter()
            .filter(|invocation| invocation.argv.iter().any(|arg| arg == marker))
            .collect()
    }

    /// The project directory.
    pub(crate) fn project(&self) -> PathBuf {
        self.temp.path().join("reviewer")
    }

    /// The project's identity, as grants and assignments name it.
    pub(crate) fn identity(&self) -> String {
        fs::canonicalize(self.project())
            .expect("the project")
            .display()
            .to_string()
    }

    /// Appends `text` to the project's `pandra.toml`.
    pub(crate) fn define(&self, text: &str) {
        let definition = self.project().join("pandra.toml");
        let mut written = fs::read_to_string(&definition).expect("read pandra.toml");
        written.push_str(text);
        fs::write(&definition, written).expect("write pandra.toml");
    }

    /// The directory on the context's `PATH`, which holds the fake harness.
    pub(crate) fn bin(&self) -> PathBuf {
        self.temp.path().join("bin")
    }

    /// Pandra's data directory.
    pub(crate) fn data_dir(&self) -> PathBuf {
        self.context(&[]).dirs().data_dir().to_path_buf()
    }

    /// Writes the configuration file every context reads: the one [`RunFixtureBuilder::config_file`]
    /// made, or the one at the default location.
    pub(crate) fn configure(&self, text: &str) {
        let file = self.options.config_file.clone().unwrap_or_else(|| {
            let dir = self.context(&[]).dirs().config_dir().to_path_buf();
            fs::create_dir_all(&dir).expect("create the configuration directory");
            dir.join("config.toml")
        });
        fs::write(file, text).expect("write the configuration");
    }

    /// The token that stops the runs of every context, as a signal does.
    pub(crate) fn cancel(&self) -> &CancelToken {
        &self.cancel
    }

    /// The sink of every context's events.
    pub(crate) fn recorder(&self) -> &Arc<Recorder> {
        &self.recorder
    }

    /// The options every context has.
    pub(crate) fn options(&self) -> ContextOptions {
        self.options.clone()
    }

    /// A context in the project, with `extra` variables beside the fixture's.
    pub(crate) fn context(&self, extra: &[(&str, String)]) -> Context {
        self.context_with(self.options(), extra)
    }

    /// [`Self::context`], reading the configuration file `config_file` names as `--config-file`
    /// does.
    pub(crate) fn context_on(
        &self,
        config_file: Option<PathBuf>,
        extra: &[(&str, String)],
    ) -> Context {
        self.context_with(
            ContextOptions {
                config_file,
                ..self.options()
            },
            extra,
        )
    }

    /// [`Self::context`] with `options` in place of the fixture's.
    pub(crate) fn context_with(
        &self,
        options: ContextOptions,
        extra: &[(&str, String)],
    ) -> Context {
        self.context_at(self.project(), options, extra)
    }

    /// [`Self::context`] with `dir` as the current directory.
    pub(crate) fn context_in(&self, dir: PathBuf, extra: &[(&str, String)]) -> Context {
        self.context_at(dir, self.options(), extra)
    }

    fn context_at(
        &self,
        current_dir: PathBuf,
        mut options: ContextOptions,
        extra: &[(&str, String)],
    ) -> Context {
        options.background_settle.get_or_insert(SETTLE);
        let mut builder = ContextBuilder::new(current_dir);
        if let Some(clock) = &self.clock {
            builder = builder.clock(Arc::clone(clock));
        }
        builder
            .vars(hermetic_env(self.temp.path()))
            .var("PATH", self.bin())
            .vars(self.vars.iter().cloned())
            .vars(extra.iter().cloned())
            .pandra_bin(workspace_bin("pandra"))
            .options(options)
            .build()
            .expect("HOME is set")
            .with_events(Arc::<Recorder>::clone(&self.recorder))
            .with_cancel(self.cancel.clone())
    }

    /// Runs `request` in the fixture's context.
    pub(crate) async fn run(&self, request: RunRequest) -> RunOutcome {
        self.run_in(&self.context(&[]), request).await
    }

    /// Runs `request` in `cx`.
    pub(crate) async fn run_in(&self, cx: &Context, request: RunRequest) -> RunOutcome {
        run_in(cx, request, self.root()).await
    }

    /// Resumes `request` in the fixture's context.
    pub(crate) async fn resume(&self, request: ResumeRequest) -> RunOutcome {
        self.resume_in(&self.context(&[]), request).await
    }

    /// Resumes `request` in `cx`.
    pub(crate) async fn resume_in(&self, cx: &Context, request: ResumeRequest) -> RunOutcome {
        resume_in(cx, request, self.root()).await
    }

    fn root(&self) -> &Path {
        self.temp.path()
    }

    /// The session records of the data directory.
    pub(crate) fn sessions(&self) -> Sessions {
        Sessions::open(self.context(&[]).dirs()).expect("open the sessions")
    }

    /// The record of the session `id`.
    pub(crate) fn record(&self, id: &SessionId) -> SessionRecord {
        self.sessions()
            .read(id)
            .expect("a readable record")
            .expect("a record")
    }

    /// Asserts that `outcome` exits with 0, showing every event when it does not.
    pub(crate) fn assert_ok(&self, outcome: &RunOutcome) {
        assert_eq!(outcome.exit_code(), 0, "{}", self.events());
    }

    /// Every event so far, in order.
    pub(crate) fn recorded(&self) -> Vec<Event> {
        self.recorder.events()
    }

    /// Forgets the events so far, so the next checks see only later ones.
    pub(crate) fn forget_events(&self) {
        self.recorder.0.lock().expect("not poisoned").clear();
    }

    /// Runs `read` on the events so far, under the recorder's lock, so a query clones only what
    /// it returns.
    pub(crate) fn with_events<T>(&self, read: impl FnOnce(&[Event]) -> T) -> T {
        read(&self.recorder.0.lock().expect("not poisoned"))
    }

    /// What `pick` takes from each event so far, in order.
    fn selected<T>(&self, pick: impl FnMut(&Event) -> Option<T>) -> Vec<T> {
        self.with_events(|events| events.iter().filter_map(pick).collect())
    }

    /// The last error a run reported.
    pub(crate) fn last_error(&self) -> ErrorObject {
        self.with_events(|events| {
            events.iter().rev().find_map(|event| match event {
                Event::Error(error) => Some(error.clone()),
                _ => None,
            })
        })
        .expect("an error")
    }

    /// Every error the runs reported, in order.
    pub(crate) fn errors(&self) -> Vec<ErrorObject> {
        self.selected(|event| match event {
            Event::Error(error) => Some(error.clone()),
            _ => None,
        })
    }

    /// The `answer` events so far, in order.
    pub(crate) fn answers(&self) -> Vec<FinalAnswer> {
        self.selected(|event| match event {
            Event::Answer(answer) => Some(answer.clone()),
            _ => None,
        })
    }

    /// The texts of the `answer` events so far, in order.
    pub(crate) fn answer_texts(&self) -> Vec<String> {
        self.selected(|event| match event {
            Event::Answer(answer) => answer.text.clone(),
            _ => None,
        })
    }

    /// The phases of the progress events so far, in order.
    pub(crate) fn phases(&self) -> Vec<pandra_protocol::Phase> {
        self.selected(|event| match event {
            Event::Progress { phase, .. } => Some(*phase),
            _ => None,
        })
    }

    /// The warnings so far, in order.
    pub(crate) fn warnings(&self) -> Vec<Issue> {
        self.selected(|event| match event {
            Event::Warning(issue) => Some(issue.clone()),
            _ => None,
        })
    }

    /// Every event so far, for a failure message.
    pub(crate) fn events(&self) -> String {
        self.with_events(|events| format!("{events:?}"))
    }

    /// Waits, without blocking the runtime the run shares, until the run reported an event whose
    /// debug form holds `text`; a test that waits longer than 10 seconds fails.
    pub(crate) async fn reported(&self, text: &str) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while !self.events().contains(text) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the run did not report {text} within 10 seconds"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// Waits, without blocking the runtime the run shares, until the run says that it waits for
    /// the harness's background work; a test that waits longer than 10 seconds fails.
    pub(crate) async fn waiting_for_background(&self) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while !self.with_events(|events| {
            events
                .iter()
                .any(|event| matches!(event, Event::BackgroundWait))
        }) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the run did not wait for background work within 10 seconds"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
}

/// A run of the project with a prompt, keeping the session.
///
/// The tests build their requests from it with struct-update syntax, and
/// `cargo xtask run-requests` refuses a `RunRequest` literal without a base outside this file, so
/// a new field of `RunRequest` changes this function alone.
pub(crate) fn request() -> RunRequest {
    RunRequest {
        reference: ".".to_owned(),
        prompt: PromptChoice::Text("Review the diff.".to_owned()),
        prompt_append: Vec::new(),
        workspace: WorkspaceChoice::Generated,
        name: None,
        remove: RemoveOnExit::Keep,
        provider: None,
        target: None,
        harness: None,
        output_schema: None,
        lockfile: LockfileMode::Frozen,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    }
}

/// The schema of the structured rows' answers.
pub(crate) const WORD: &str = r#"{"type": "object", "properties": {"word": {"type": "string"}}, "required": ["word"], "additionalProperties": false}"#;

/// [`request`] whose answer must match [`WORD`], written into `f`'s directory.
pub(crate) fn structured_request(f: &RunFixture) -> RunRequest {
    let schema = f.temp.path().join("word.schema.json");
    fs::write(&schema, WORD).expect("write the schema");
    RunRequest {
        output_schema: Some(OutputSchemaSource::File(schema)),
        ..request()
    }
}

/// Sends `text` from outside every run to the run that owns the one session of `cx`'s data
/// directory, through the socket its record names, once the run has begun.
pub(crate) async fn send_message(cx: &Context, text: &str) -> Result<(), pandra_ops::ControlError> {
    let (run, mut client) = owner(cx).await;
    client.send(&run, text, None).await
}

/// Stops the run that owns the one session of `cx`'s data directory, as `session stop` does.
pub(crate) async fn stop_run(cx: &Context) {
    let (run, mut client) = owner(cx).await;
    client.stop(&run).await.expect("the run takes the stop");
}

/// The run that owns the one session of `cx`'s data directory, and a client of its socket,
/// once the run has begun.
async fn owner(cx: &Context) -> (pandra_protocol::RunId, pandra_ops::ControlClient) {
    let sessions = pandra_state::Sessions::open(cx.dirs()).expect("open the sessions");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let (run, socket) = loop {
        let owned = sessions
            .list()
            .expect("listed")
            .into_iter()
            .find_map(|listed| match listed {
                pandra_state::Listed::Record(record) => record.owner,
                pandra_state::Listed::Invalid { .. } => None,
            })
            .and_then(|run| {
                let record = sessions.read_run(&run).ok().flatten()?;
                Some((run, record.socket?))
            });
        if let Some(found) = owned {
            break found;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no run owned a session within 10 seconds"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    };
    let client = pandra_ops::ControlClient::connect(Path::new(&socket))
        .await
        .expect("connect");
    (run, client)
}

/// Waits, without blocking the runtime the run shares, until `harness` created `file`, an
/// acknowledgement its scenario names; a test that waits longer than 10 seconds fails.
pub(crate) async fn acknowledged(harness: &HarnessFixture, file: &str) {
    let path = harness.path_dir().join(file);
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !path.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the fake harness did not create {}", path.display()));
}

/// A fake fnox of the pinned version, then `answers` to every read.
pub(crate) fn fnox(answers: Vec<ToolAnswer>) -> ToolScenario {
    ToolScenario::new(
        std::iter::once(ToolAnswer::ok(&["--version"], "fnox 1.48.0\n")).chain(answers),
    )
}

/// A fnox report recorded from the pinned binary.
pub(crate) fn recorded_fnox(name: &str) -> Vec<ToolAnswer> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../pandra-secrets/data/fnox/scenarios")
        .join(format!("{name}.json"));
    let scenario: ToolScenario =
        serde_json::from_str(&fs::read_to_string(&path).expect("read the recorded scenario"))
            .expect("a scenario");
    scenario.answers
}
