//! Owners in other processes: a killed owner reads as released, a stop reaches an owner through its
//! socket, an interrupted removal is shown and finished, and a resume that raced a removal finds
//! nothing.
//!
//! The owners are the test binary itself, run as children that execute the `#[ignore]`d helper
//! tests below. A child tells the parent it is ready on stdout and ends when it is stopped or
//! when its stdin closes.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use pandra_ops::session::{ListRequest, ListScope, list_sessions, remove_session_in, session_ls};
use pandra_ops::testing::{ContextBuilder, begin_root};
use pandra_ops::{Context, ContextOptions, Force, InitRequest, LockfileMode};
use pandra_ops::{
    NewSession, PlannedWorkspace, Run, RunEnd, RunOwner, SessionPackage, allocate_session_id,
};
use pandra_ops::{build_project, init};
use pandra_protocol::{
    HarnessKind, Identity, InteractionMode, Outcome, SessionId, SessionState, Usage,
};
use pandra_state::{AgentRef, Sessions, Store, WorkspaceOwner, generated_workspace_dir};
use pandra_test_support::{CHILD_ENV, ChildTest, TempDir, hermetic_env};

/// Names the directory a test works in; a child derives its home, project, and socket directory
/// from it.
pub(crate) const ROOT: &str = "PANDRA_TEST_DATA";
/// Names the session a remover child removes.
pub(crate) const SESSION: &str = "PANDRA_TEST_SESSION";
/// Names the failpoint a remover child aborts at.
pub(crate) const FAILPOINT: &str = "PANDRA_TEST_FAILPOINT";

/// Set when the child removes with `--force`.
pub(crate) const FORCE: &str = "PANDRA_TEST_FORCE";

/// How a run that was stopped ends.
const INTERRUPTED: RunEnd = RunEnd {
    outcome: Outcome::Interrupted,
    exit_code: None,
    skills: Vec::new(),
    usage: Usage {
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        cost_usd: None,
    },
};

/// The context of a process working in `root`: a home and a project named `reviewer` of its own.
fn context(root: &Path, options: ContextOptions) -> Context {
    ContextBuilder::new(root.join("reviewer"))
        .vars(hermetic_env(root))
        .options(options)
        .build()
        .expect("HOME is set")
}

/// Creates a session of the project in `run`, with its package published and its workspace made.
async fn create_session(cx: &Context, root: &Path, run: &mut Run) -> SessionId {
    let dir = root.join("reviewer");
    let built = build_project(cx, &dir, LockfileMode::Frozen)
        .await
        .expect("build");
    let staged = Store::open(cx.dirs())
        .expect("open the store")
        .stage(&built.package)
        .expect("stage");
    let new = NewSession {
        id: allocate_session_id().expect("an ID"),
        name: None,
        agent: AgentRef {
            identity: Identity::LocalPath(dir.to_str().expect("UTF-8").to_owned()),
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
    let id = run.create_session(cx, new).await.expect("created");
    run.make_workspace(cx, &id).expect("workspace made");
    id
}

/// The directory of a helper test that plays `role`, or `None` when it was run by hand.
fn child_root(role: &str) -> Option<PathBuf> {
    (std::env::var(CHILD_ENV).as_deref() == Ok(role))
        .then(|| PathBuf::from(std::env::var_os(ROOT).expect("the parent names the directory")))
}

/// The child half of every test that needs an owner in another process: owns a run with one
/// session, says `ready`, and keeps them until it is asked to stop or its stdin closes.
#[tokio::test]
#[ignore = "runs only as a child of the tests that need an owner in another process"]
async fn owner_role() {
    let Some(root) = child_root("owner") else {
        return;
    };
    let cx = context(&root, ContextOptions::default());
    let owner = RunOwner::start_in(&cx, &root).expect("start owning runs");
    let mut run = begin_root(&cx, &owner, InteractionMode::Headless, None).expect("begin");
    create_session(&cx, &root, &mut run).await;
    println!("ready");
    let stopped = run.control().stop_token().clone();
    let closed = tokio::task::spawn_blocking(|| {
        std::io::stdin()
            .read_to_end(&mut Vec::new())
            .expect("read stdin")
    });
    tokio::select! {
        () = stopped.cancelled() => {}
        _ = closed => {}
    }
    run.finish(&cx, INTERRUPTED).expect("finished");
}

/// The child half of the interrupted removal: removes the session named in the environment and
/// dies at the failpoint named there.
#[tokio::test]
#[ignore = "runs only as a child of the tests that need a process that dies mid-removal"]
async fn remover_role() {
    let Some(root) = child_root("remover") else {
        return;
    };
    let point = match std::env::var(FAILPOINT).expect("a failpoint").as_str() {
        "AfterRemovalIntent" => pandra_ops::Failpoint::AfterRemovalIntent,
        "AfterWorkspaceRemoved" => pandra_ops::Failpoint::AfterWorkspaceRemoved,
        other => panic!("unknown failpoint {other}"),
    };
    let id: SessionId = std::env::var(SESSION)
        .expect("a session")
        .parse()
        .expect("a session ID");
    let cx = context(
        &root,
        ContextOptions {
            failpoints: HashSet::from([point]),
            ..ContextOptions::default()
        },
    );
    let force = if std::env::var_os(FORCE).is_some() {
        Force::Yes
    } else {
        Force::No
    };
    let outcome = remove_session_in(&cx, &id, force, &root).await;
    panic!("the process should have died at {point:?}: {outcome:?}");
}

/// A project named `reviewer` made by `pandra init` in a home of its own.
struct Fixture {
    temp: TempDir,
    cx: Context,
}

impl Fixture {
    async fn new() -> Self {
        let temp = TempDir::new();
        fs::create_dir(temp.path().join("reviewer")).expect("create the project directory");
        let cx = context(temp.path(), ContextOptions::default());
        init(&cx, InitRequest::default()).await.expect("init");
        Self { temp, cx }
    }

    fn root(&self) -> &Path {
        self.temp.path()
    }

    fn sessions(&self) -> Sessions {
        Sessions::open(self.cx.dirs()).expect("open the sessions")
    }

    /// Starts a child owner and waits until it owns its run and session; returns them.
    fn start_owner(&self) -> (ChildTest, SessionId) {
        let mut child = ChildTest::spawn(
            "owners::owner_role",
            "owner",
            &[(ROOT, self.root().as_os_str())],
        );
        child.wait_line("ready");
        let listing = list_sessions(&self.cx).expect("listed");
        let [record] = listing.sessions.as_slice() else {
            panic!("one session: {listing:?}");
        };
        assert_eq!(
            record.state,
            SessionState::Creating,
            "the owner never activated the session"
        );
        (child, record.id)
    }

    /// A session whose run ended leaving a conversation to resume, with a file in its workspace.
    async fn idle_session(&self) -> SessionId {
        let owner = RunOwner::start_in(&self.cx, self.root()).expect("start owning runs");
        let mut run = begin_root(&self.cx, &owner, InteractionMode::Headless, None).expect("begin");
        let id = create_session(&self.cx, self.root(), &mut run).await;
        let workspace =
            generated_workspace_dir(self.cx.dirs().data_dir(), &WorkspaceOwner::Session(id));
        fs::write(workspace.join("notes.md"), "work\n").expect("write a file");
        run.update_session(&self.cx, &id, |record| record.resumable = true)
            .expect("updated");
        run.finish(&self.cx, INTERRUPTED).expect("finished");
        id
    }
}

#[tokio::test]
async fn killed_owner_reads_as_released() {
    let fixture = Fixture::new().await;
    let (mut child, id) = fixture.start_owner();
    let record = fixture
        .sessions()
        .read(&id)
        .expect("read")
        .expect("a record");
    let run_id = record.owner.expect("owned");
    let workspace =
        generated_workspace_dir(fixture.cx.dirs().data_dir(), &WorkspaceOwner::Session(id));

    child.kill();
    let listing = list_sessions(&fixture.cx).expect("listed");

    let [shown] = listing.sessions.as_slice() else {
        panic!("one session: {listing:?}");
    };
    // No conversation was persisted, so there is nothing to resume.
    assert_eq!((shown.id, shown.state), (id, SessionState::Unavailable));
    let summaries = session_ls(
        &fixture.cx,
        ListRequest {
            all: ListScope::All,
        },
    )
    .await
    .expect("listed");
    assert_eq!(
        summaries.sessions[0].last_run_outcome,
        Some(Outcome::Interrupted)
    );
    // Readers write nothing: the records are as the dead owner left them.
    assert_eq!(
        fixture.sessions().read(&id).expect("read"),
        Some(record.clone())
    );
    let run = fixture
        .sessions()
        .read_run(&run_id)
        .expect("read")
        .expect("the run's record");
    assert_eq!((run.outcome, run.ended_at), (None, None));
    assert!(workspace.is_dir(), "nothing is removed");
}

#[tokio::test]
async fn stop_reaches_another_process() {
    let fixture = Fixture::new().await;
    let (mut child, id) = fixture.start_owner();
    let workspace =
        generated_workspace_dir(fixture.cx.dirs().data_dir(), &WorkspaceOwner::Session(id));

    let removed = remove_session_in(&fixture.cx, &id, Force::Yes, fixture.root())
        .await
        .expect("stopped and removed");

    assert_eq!(removed.session_id, id);
    assert_eq!(fixture.sessions().read(&id).expect("read"), None);
    assert!(!workspace.exists(), "the workspace is gone");
    assert!(child.wait().success(), "the owner ended its run and exited");
}

#[tokio::test]
async fn interrupted_removal_shows_removing() {
    // Where the removal dies, and whether its workspace is still there afterwards.
    for (point, workspace_left) in [
        ("AfterRemovalIntent", true),
        ("AfterWorkspaceRemoved", false),
    ] {
        let fixture = Fixture::new().await;
        let id = fixture.idle_session().await;
        let workspace =
            generated_workspace_dir(fixture.cx.dirs().data_dir(), &WorkspaceOwner::Session(id));
        let id_text = id.to_string();

        let mut child = ChildTest::spawn(
            "owners::remover_role",
            "remover",
            &[
                (ROOT, fixture.root().as_os_str()),
                (SESSION, OsStr::new(&id_text)),
                (FAILPOINT, OsStr::new(point)),
            ],
        );
        assert!(!child.wait().success(), "{point}: the remover died");

        let listing = list_sessions(&fixture.cx).expect("listed");
        let [shown] = listing.sessions.as_slice() else {
            panic!("{point}: one session: {listing:?}");
        };
        assert_eq!(shown.state, SessionState::Removing, "{point}");
        assert_eq!(workspace.exists(), workspace_left, "{point}");

        let removed = remove_session_in(&fixture.cx, &id, Force::No, fixture.root())
            .await
            .expect("finished");

        // A workspace that is already gone counts as removed.
        assert!(removed.workspace_removed, "{point}");
        assert_eq!(fixture.sessions().read(&id).expect("read"), None, "{point}");
        assert!(!workspace.exists(), "{point}");
    }
}

#[tokio::test]
async fn racing_resume_finds_nothing() {
    let fixture = Fixture::new().await;
    let id = fixture.idle_session().await;
    let lock_file = fixture
        .cx
        .dirs()
        .data_dir()
        .join(format!("locks/session-{id}.lock"));
    // A resume that looked the session up before the removal began holds its lock file open.
    let early = File::open(&lock_file).expect("open the lock file");

    remove_session_in(&fixture.cx, &id, Force::No, fixture.root())
        .await
        .expect("removed");

    // The removal deleted the file but not what the early handle points at: it still locks, and
    // the re-read under the lock finds no record.
    early.try_lock().expect("the removal released the lock");
    assert_eq!(fixture.sessions().read(&id).expect("read"), None);
    // A resume that starts now finds no lock file, and reports the session gone.
    let attempt = fixture.sessions().try_lock_session(&id).expect("tried");
    assert!(matches!(attempt, pandra_state::LockAttempt::Gone));
}
