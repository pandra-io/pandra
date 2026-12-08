//! The run object: the records it writes, the order it creates sessions in, and the locks it holds
//! until it ends.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use pandra_fs::{CancelToken, Clock};
use pandra_ops::testing::{ContextBuilder, begin_root};
use pandra_ops::{
    AgentRemoveRequest, BuildOutput, BuildRequest, Context, Force, InitRequest, LockfileMode,
    OpError, agent_rm, build, build_project, init, package_users,
};
use pandra_ops::{
    NewSession, PlannedWorkspace, Run, RunEnd, RunOwner, SessionPackage, allocate_session_id,
};
use pandra_package::Digest;
use pandra_protocol::{
    ErrorCode, HarnessKind, Identity, InteractionMode, LocalName, Outcome, QuestId, RunState,
    SessionId, SessionName, SessionState, Timestamp, Usage,
};
use pandra_state::testing::quest_record;
use pandra_state::{
    AgentRef, LockAttempt, PackageUser, QuestRecord, Sessions, Staged, Store, WorkspaceKind,
    WorkspaceOwner, WorkspaceRecord, generated_workspace_dir,
};
use pandra_test_support::{TempDir, hermetic_env, skip_as_root};
use tokio::runtime::{Builder, Runtime};

use crate::common::block_on;
use crate::common::sessions::TestClock;

/// 2026-11-10T00:00:00Z, where every test clock starts.
const START: u64 = 1_794_268_800;

/// A project named `reviewer` made by `pandra init` in a home of its own, and the owner of the
/// runs a test starts.
struct Fixture {
    _temp: TempDir,
    dir: PathBuf,
    clock: Arc<TestClock>,
    cx: Context,
    owner: RunOwner,
    /// Holds the owner's control socket task, which these tests never drive.
    _runtime: Runtime,
}

impl Fixture {
    fn new() -> Self {
        Self::with_cancel(CancelToken::new())
    }

    /// A fixture whose context stops when `token` is cancelled.
    fn with_cancel(token: CancelToken) -> Self {
        let temp = TempDir::new();
        let dir = temp.path().join("reviewer");
        fs::create_dir(&dir).expect("create the project directory");
        let clock = Arc::new(TestClock(AtomicU64::new(START)));
        let shared: Arc<dyn Clock> = Arc::<TestClock>::clone(&clock);
        let cx = ContextBuilder::new(&dir)
            .vars(hermetic_env(temp.path()))
            .clock(shared)
            .build()
            .expect("HOME is set")
            .with_cancel(token);
        block_on(init(&cx, InitRequest::default())).expect("init");
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let owner = {
            let _entered = runtime.enter();
            RunOwner::start_in(&cx, temp.path()).expect("start owning runs")
        };
        Self {
            _temp: temp,
            dir,
            clock,
            cx,
            owner,
            _runtime: runtime,
        }
    }

    /// Begins a headless run at the root of a tree.
    fn begin(&self) -> Run {
        begin_root(&self.cx, &self.owner, InteractionMode::Headless, None).expect("begin")
    }

    /// Builds the project into the store under `reviewer` and returns the digest.
    fn build_into_store(&self) -> Digest {
        block_on(build(
            &self.cx,
            BuildRequest {
                project: None,
                output: BuildOutput::Store { name: None },
                lockfile: LockfileMode::Frozen,
            },
        ))
        .expect("build")
        .package
        .package_digest
    }

    /// Changes the instructions, so the next build has another digest.
    fn edit(&self) {
        fs::write(self.dir.join("instructions.md"), "Review the diff.\n")
            .expect("edit the instructions");
    }

    /// Builds the project and stages its package, as a run of a project does.
    fn stage(&self) -> Staged {
        let built =
            block_on(build_project(&self.cx, &self.dir, LockfileMode::Frozen)).expect("build");
        self.store().stage(&built.package).expect("stage")
    }

    fn store(&self) -> Store {
        Store::open(self.cx.dirs()).expect("open the store")
    }

    /// The records as another process sees them, through lock files it opens itself.
    fn sessions(&self) -> Sessions {
        Sessions::open(self.cx.dirs()).expect("open the sessions")
    }

    fn data_dir(&self) -> &Path {
        self.cx.dirs().data_dir()
    }

    /// The agent of a run of the project itself, whose package is `digest`.
    fn project_agent(&self, digest: Digest) -> AgentRef {
        AgentRef {
            identity: Identity::LocalPath(self.dir.to_str().expect("a UTF-8 path").to_owned()),
            package_digest: digest,
            approval: pandra_state::PackageApproval::default(),
        }
    }

    /// The record of `id`, read from disk.
    fn read(&self, id: &SessionId) -> pandra_state::SessionRecord {
        self.sessions()
            .read(id)
            .expect("a readable record")
            .expect("a record")
    }
}

/// The stored agent `reviewer` at `digest`.
fn reviewer(digest: Digest) -> AgentRef {
    AgentRef {
        identity: Identity::LocalName(LocalName::try_new("reviewer").expect("a name")),
        package_digest: digest,
        approval: pandra_state::PackageApproval::default(),
    }
}

/// A new session of `agent` in a generated workspace.
fn new_session(agent: AgentRef, package: SessionPackage, name: Option<&str>) -> NewSession {
    NewSession {
        id: allocate_session_id().expect("a session ID"),
        name: name.map(|name| SessionName::try_new(name).expect("a session name")),
        agent,
        target: None,
        harness: HarnessKind::ClaudeCode,
        instructions_mode: None,
        added_instructions: Vec::new(),
        workspace: PlannedWorkspace::Generated,
        package,
        lineage: None,
        environment: None,
        shares_with: None,
        preload: None,
        vm: None,
    }
}

/// Creates `new`, which names no agent environment, so that only failures can stop it.
fn create(run: &mut Run, cx: &Context, new: NewSession) -> Result<SessionId, OpError> {
    block_on(run.create_session(cx, new))
}

#[test]
fn begin_writes_the_run_record() {
    let fixture = Fixture::new();
    let run = fixture.begin();

    let record = fixture
        .sessions()
        .read_run(run.id())
        .expect("a readable record")
        .expect("a record");
    assert_eq!(record.owner_pid, std::process::id());
    assert_eq!(record.ancestry.depth, 0);
    assert_eq!(record.interaction, InteractionMode::Headless);
    assert_eq!(record.ended_at, None);
    assert!(
        fixture.owner.registry().get(run.id()).is_some(),
        "the control socket reaches the run"
    );
}

#[test]
fn create_session_follows_the_creation_order() {
    let fixture = Fixture::new();
    let digest = fixture.build_into_store();
    let mut run = fixture.begin();

    let id = create(
        &mut run,
        &fixture.cx,
        new_session(reviewer(digest), SessionPackage::Stored, None),
    )
    .expect("created");

    let record = fixture.read(&id);
    assert_eq!(record.state, SessionState::Creating);
    assert_eq!(record.owner, Some(*run.id()));
    let workspace = generated_workspace_dir(fixture.data_dir(), &WorkspaceOwner::Session(id));
    assert_eq!(Path::new(&record.workspace.path), workspace);
    assert!(
        !workspace.exists(),
        "no workspace before the session is reported"
    );
    let sessions = fixture.sessions();
    assert!(
        matches!(
            sessions.try_lock_session(&id).expect("tried"),
            LockAttempt::Busy
        ),
        "the run holds the session's lock"
    );
    let run_record = sessions
        .read_run(run.id())
        .expect("a readable record")
        .expect("a record");
    assert_eq!(run_record.sessions_created, [id]);

    assert_eq!(
        run.make_workspace(&fixture.cx, &id).expect("made"),
        workspace
    );
    assert!(workspace.is_dir(), "the workspace comes after the report");
}

#[test]
fn create_session_publishes_under_one_lock() {
    let fixture = Fixture::new();
    let staged = fixture.stage();
    let digest = *staged.digest();
    let mut run = fixture.begin();

    let id = create(
        &mut run,
        &fixture.cx,
        new_session(
            fixture.project_agent(digest),
            SessionPackage::Publish(staged),
            None,
        ),
    )
    .expect("created");

    let store = fixture.store();
    assert!(
        store.package(&digest).expect("readable").is_some(),
        "the package is published"
    );
    let locks = store.lock_dir().expect("lock directory");
    let lock = block_on(locks.store(|| panic!("nothing else holds the lock"))).expect("lock");
    let users = package_users(&fixture.cx)
        .users_of(&lock, &digest)
        .expect("the records are scanned");
    assert_eq!(
        users,
        [PackageUser {
            session_id: id.to_string()
        }]
    );
}

#[test]
fn names_are_checked_before_publication() {
    let fixture = Fixture::new();
    let stored = fixture.build_into_store();
    let mut first = fixture.begin();
    let taken = create(
        &mut first,
        &fixture.cx,
        new_session(reviewer(stored), SessionPackage::Stored, Some("pr-12")),
    )
    .expect("the first session");
    fixture.edit();
    let staged = fixture.stage();
    let digest = *staged.digest();
    let mut second = fixture.begin();

    let new = new_session(
        fixture.project_agent(digest),
        SessionPackage::Publish(staged),
        Some("pr-12"),
    );
    let attempted = new.id;
    let error = create(&mut second, &fixture.cx, new).expect_err("the name is taken");

    assert_eq!(error.code(), ErrorCode::SessionNameTaken);
    assert!(
        error.to_string().contains(&taken.to_string()),
        "the first session is named: {error}"
    );
    assert!(
        fixture
            .store()
            .package(&digest)
            .expect("readable")
            .is_none(),
        "nothing was published"
    );
    assert!(
        fixture
            .sessions()
            .read(&attempted)
            .expect("readable")
            .is_none(),
        "no record was written"
    );
}

#[test]
fn failed_records_release_their_package() {
    if skip_as_root() {
        return;
    }
    let fixture = Fixture::new();
    let staged = fixture.stage();
    let digest = *staged.digest();
    let mut run = fixture.begin();
    // Listing still works, so the name check passes; creating the session's directory fails.
    let records = fixture.data_dir().join("sessions");
    fs::set_permissions(&records, Permissions::from_mode(0o555)).expect("make read-only");

    let result = create(
        &mut run,
        &fixture.cx,
        new_session(
            fixture.project_agent(digest),
            SessionPackage::Publish(staged),
            Some("pr-12"),
        ),
    );
    fs::set_permissions(&records, Permissions::from_mode(0o700)).expect("make writable");

    let error = result.expect_err("the record cannot be written");
    assert_eq!(error.code(), ErrorCode::IoError);
    assert!(
        fixture
            .store()
            .package(&digest)
            .expect("readable")
            .is_none(),
        "the package published for the record is released"
    );
}

#[test]
fn stored_packages_are_revalidated() {
    let fixture = Fixture::new();
    let resolved = fixture.build_into_store();
    fixture.edit();
    let rebuilt = fixture.build_into_store();
    let mut run = fixture.begin();

    let moved = create(
        &mut run,
        &fixture.cx,
        new_session(reviewer(resolved), SessionPackage::Stored, None),
    )
    .expect_err("the name moved");
    assert_eq!(moved.code(), ErrorCode::NameMoved);

    block_on(agent_rm(
        &fixture.cx,
        AgentRemoveRequest {
            references: vec!["reviewer".to_owned()],
            force: Force::No,
        },
    ))
    .expect("removed");
    let removed = create(
        &mut run,
        &fixture.cx,
        new_session(reviewer(rebuilt), SessionPackage::Stored, None),
    )
    .expect_err("the agent is gone");
    assert_eq!(removed.code(), ErrorCode::AgentNotFound);

    assert!(
        fixture.sessions().list().expect("listed").is_empty(),
        "no session was created"
    );
    assert_eq!(run.record().sessions_created, []);
}

#[test]
fn finish_sets_states_from_resumable() {
    for (resumable, state) in [
        (true, SessionState::Idle),
        (false, SessionState::Unavailable),
    ] {
        let fixture = Fixture::new();
        let digest = fixture.build_into_store();
        let mut run = fixture.begin();
        let run_id = *run.id();
        let id = create(
            &mut run,
            &fixture.cx,
            new_session(reviewer(digest), SessionPackage::Stored, None),
        )
        .expect("created");
        run.update_session(&fixture.cx, &id, |record| record.resumable = resumable)
            .expect("updated");
        fixture.clock.advance();
        let ended = Timestamp::from_system_time(fixture.clock.now());
        let usage = Usage {
            input_tokens: Some(18_432),
            output_tokens: Some(912),
            cached_input_tokens: Some(15_360),
            cost_usd: Some(0.0421),
        };

        run.finish(
            &fixture.cx,
            RunEnd {
                outcome: Outcome::Completed,
                exit_code: Some(0),
                skills: Vec::new(),
                usage,
            },
        )
        .expect("finished");

        let session = fixture.read(&id);
        assert_eq!((session.state, session.owner), (state, None), "{state:?}");
        let sessions = fixture.sessions();
        let record = sessions
            .read_run(&run_id)
            .expect("a readable record")
            .expect("a record");
        assert_eq!(
            (
                record.outcome,
                record.exit_code,
                record.usage,
                record.ended_at
            ),
            (Some(Outcome::Completed), Some(0), usage, Some(ended))
        );
        assert!(
            matches!(
                sessions.try_lock_session(&id).expect("tried"),
                LockAttempt::Acquired(_)
            ),
            "the session is free"
        );
        assert!(
            fixture.owner.registry().get(&run_id).is_none(),
            "the run left the registry"
        );
    }
}

#[test]
fn stop_reaches_the_stop_token() {
    let fixture = Fixture::new();
    let run = fixture.begin();
    let control = run.control();
    assert_eq!(control.status().state, RunState::Running);

    let answers = [control.request_stop(), control.request_stop()];

    assert_eq!(answers, [RunState::Stopping; 2]);
    assert!(control.stop_token().is_cancelled());
    assert_eq!(control.status().state, RunState::Stopping);

    let token = CancelToken::new();
    let interrupted = Fixture::with_cancel(token.clone());
    let run = interrupted.begin();
    token.cancel();
    assert!(
        run.control().stop_token().is_cancelled(),
        "an interrupt of the operation reaches the run"
    );
}

#[test]
fn a_quests_workspace_is_checked_again_before_publication() {
    let fixture = Fixture::new();
    let sessions = fixture.sessions();
    // A quest in a directory of the user's, which it did not create.
    let external = QuestId::from_random_bytes([1; 16]);
    let _created = sessions
        .create_quest(
            &QuestRecord {
                workspace: WorkspaceRecord {
                    path: fixture.dir.display().to_string(),
                    kind: WorkspaceKind::External,
                },
                ..quest_record(external)
            },
            "",
        )
        .expect("create the quest");
    // Removed since the preflight.
    let gone = QuestId::from_random_bytes([7; 16]);
    fixture.edit();
    let mut second = fixture.begin();
    for (quest, code) in [
        (external, ErrorCode::PathInvalid),
        (gone, ErrorCode::QuestIdNotFound),
    ] {
        let staged = fixture.stage();
        let digest = *staged.digest();
        let mut new = new_session(
            fixture.project_agent(digest),
            SessionPackage::Publish(staged),
            None,
        );
        new.workspace = PlannedWorkspace::Quest(quest);
        let attempted = new.id;
        let error = create(&mut second, &fixture.cx, new).expect_err("refused");

        assert_eq!(error.code(), code, "{error}");
        assert!(
            fixture
                .store()
                .package(&digest)
                .expect("readable")
                .is_none(),
            "nothing was published"
        );
        assert!(
            fixture
                .sessions()
                .read(&attempted)
                .expect("readable")
                .is_none(),
            "no record was written"
        );
    }
}
