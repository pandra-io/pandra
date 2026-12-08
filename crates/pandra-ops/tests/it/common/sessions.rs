//! A home with a project and an owner of runs, for the tests of the session commands and the
//! session log, with a clock that moves only when a test moves it.
//!
//! An owner is simulated in the test itself: a run of this process holds the session's lock.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use pandra_fs::Clock;
use pandra_ops::testing::{ContextBuilder, begin_root};
use pandra_ops::{
    Context, ContextOptions, InitRequest, LockfileMode, NewSession, OperationLimits,
    PlannedWorkspace, Run, RunEnd, RunOwner, SessionPackage, allocate_session_id, build_project,
    init,
};
use pandra_package::Package;
use pandra_protocol::{
    HarnessKind, Identity, InteractionMode, Outcome, RunId, SessionId, SessionName, Usage,
};
use pandra_state::{AgentRef, EnvironmentRef, LockAttempt, Sessions, Store};
use pandra_test_support::{HarnessFixture, Scenario, TempDir, hermetic_env};

/// 2026-11-10T00:00:00Z, where every test clock starts.
pub(crate) const START: u64 = 1_794_268_800;

/// How a run that finished normally ends.
pub(crate) const COMPLETED: RunEnd = RunEnd {
    outcome: Outcome::Completed,
    exit_code: Some(0),
    skills: Vec::new(),
    usage: Usage {
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        cost_usd: None,
    },
};

/// A clock that moves only when a test moves it.
#[derive(Debug)]
pub(crate) struct TestClock(pub(crate) AtomicU64);

impl TestClock {
    /// Moves the clock a minute on.
    pub(crate) fn advance(&self) {
        self.0.fetch_add(60, Ordering::SeqCst);
    }

    /// Sets the clock to `seconds` after the Unix epoch.
    pub(crate) fn set(&self, seconds: u64) {
        self.0.store(seconds, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(self.0.load(Ordering::SeqCst))
    }
}

/// A project named `reviewer` made by `pandra init` in a home of its own, with `claude` on `PATH`
/// when asked for, and the owner of the runs a test starts.
pub(crate) struct Fixture {
    pub(crate) temp: TempDir,
    pub(crate) dir: PathBuf,
    pub(crate) clock: Arc<TestClock>,
    pub(crate) cx: Context,
    pub(crate) owner: RunOwner,
    /// The limits of every context the fixture builds.
    limits: OperationLimits,
}

impl Fixture {
    pub(crate) async fn new() -> Self {
        let temp = TempDir::new();
        let dir = temp.path().join("reviewer");
        fs::create_dir(&dir).expect("create the project directory");
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).expect("create the harness directory");
        let clock = Arc::new(TestClock(AtomicU64::new(START)));
        let shared: Arc<dyn Clock> = Arc::<TestClock>::clone(&clock);
        let cx = ContextBuilder::new(&dir)
            .vars(hermetic_env(temp.path()))
            .var("PATH", bin)
            .clock(shared)
            .build()
            .expect("HOME is set");
        init(&cx, InitRequest::default()).await.expect("init");
        let owner = RunOwner::start_in(&cx, temp.path()).expect("start owning runs");
        Self {
            temp,
            dir,
            clock,
            cx,
            owner,
            limits: OperationLimits::default(),
        }
    }

    /// The fixture whose contexts, `cx` included, have `limits`.
    pub(crate) fn with_limits(self, limits: OperationLimits) -> Self {
        let fixture = Self { limits, ..self };
        let cx = fixture.context(None);
        Self { cx, ..fixture }
    }

    /// Installs the fake harness as `claude` on the `PATH` of the context.
    pub(crate) fn install_harness(&self) {
        HarnessFixture::install(
            &self.temp.path().join("bin"),
            &Scenario {
                version: "2.1.285 (Claude Code)".to_owned(),
                steps: Vec::new(),
            },
        );
    }

    pub(crate) fn begin(&self) -> Run {
        begin_root(&self.cx, &self.owner, InteractionMode::Headless, None).expect("begin")
    }

    /// A run that takes the idle session `id` to resume it.
    pub(crate) fn resume(&self, id: &SessionId) -> Run {
        let mut run = self.begin();
        let LockAttempt::Acquired(lock) = self.sessions().try_lock_session(id).expect("tried")
        else {
            panic!("session {id} is free");
        };
        run.activate_session(&self.cx, id, lock).expect("activated");
        run
    }

    /// Creates a session named `name` in `run`, launching from `environment`.
    pub(crate) async fn create(
        &self,
        run: &mut Run,
        name: Option<&str>,
        environment: Option<EnvironmentRef>,
    ) -> SessionId {
        let built = build_project(&self.cx, &self.dir, LockfileMode::Frozen)
            .await
            .expect("build");
        self.create_from(run, name, environment, &built.package)
            .await
    }

    /// Creates a session of `package` in `run`, as [`Fixture::create`] does with the project's.
    pub(crate) async fn create_from(
        &self,
        run: &mut Run,
        name: Option<&str>,
        environment: Option<EnvironmentRef>,
        package: &Package,
    ) -> SessionId {
        let staged = Store::open(self.cx.dirs())
            .expect("open the store")
            .stage(package)
            .expect("stage");
        let new = NewSession {
            id: allocate_session_id().expect("an ID"),
            name: name.map(|name| SessionName::try_new(name).expect("a name")),
            agent: AgentRef {
                identity: Identity::LocalPath(self.dir.to_str().expect("UTF-8").to_owned()),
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
            environment,
            shares_with: None,
            preload: None,
            vm: None,
        };
        let id = run.create_session(&self.cx, new).await.expect("created");
        run.make_workspace(&self.cx, &id).expect("workspace made");
        id
    }

    /// A session whose run ended leaving a conversation to resume.
    pub(crate) async fn idle_session(&self, name: Option<&str>) -> SessionId {
        let mut run = self.begin();
        let id = self.create(&mut run, name, None).await;
        run.update_session(&self.cx, &id, |record| record.resumable = true)
            .expect("updated");
        run.finish(&self.cx, COMPLETED).expect("finished");
        self.clock.advance();
        id
    }

    pub(crate) fn sessions(&self) -> Sessions {
        Sessions::open(self.cx.dirs()).expect("open the sessions")
    }

    /// The context of a command an agent of `run` starts: the fixture's, with `PANDRA_RUN_ID`.
    pub(crate) fn in_run(&self, run: &RunId) -> Context {
        self.context(Some(run))
    }

    /// The fixture's context with its limits, and `PANDRA_RUN_ID` when `run` is given.
    fn context(&self, run: Option<&RunId>) -> Context {
        let shared: Arc<dyn Clock> = Arc::<TestClock>::clone(&self.clock);
        ContextBuilder::new(&self.dir)
            .env(self.cx.env_vars())
            .vars(run.map(|run| ("PANDRA_RUN_ID", run.to_string())))
            .clock(shared)
            .options(ContextOptions {
                limits: self.limits,
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
    }
}

/// How a planted session record cannot be used.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Unusable {
    /// A record of an older form: without `added_instructions`, as a Pandra before them wrote it.
    OlderForm,
    /// Not JSON at all.
    Damaged,
}

/// Plants the record of the session `id` in the data directory of `cx`, written as a run writes
/// it and then made unusable as `unusable` says, and returns the record's file.
pub(crate) fn plant_unusable_record(cx: &Context, id: SessionId, unusable: Unusable) -> PathBuf {
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let store = Store::open(cx.dirs()).expect("open the store");
    let locks = store.lock_dir().expect("the lock directory");
    let lock =
        super::block_on(locks.store(|| panic!("nothing else holds the lock"))).expect("lock");
    let session_lock = sessions.lock_new_session(&id).expect("lock the session");
    let record = pandra_state::testing::session_record(sessions.data_dir(), id);
    sessions
        .create_session(&lock, &session_lock, &record)
        .expect("create the session");
    let file = sessions
        .data_dir()
        .join("sessions")
        .join(id.to_string())
        .join("session.json");
    let text = match unusable {
        Unusable::OlderForm => {
            let mut value: serde_json::Value =
                serde_json::from_slice(&fs::read(&file).expect("read the record")).expect("JSON");
            value
                .as_object_mut()
                .expect("an object")
                .remove("added_instructions")
                .expect("the record has added instructions");
            serde_json::to_string(&value).expect("JSON")
        }
        Unusable::Damaged => "{".to_owned(),
    };
    fs::write(&file, text).expect("write the record");
    file
}
