//! Runs in the workspace a quest created, as every run of the quest works in it: the record that
//! says so, the refusals that leave the sessions as they were, and removal, which takes the
//! workspace with its last user and each harness home with its own session.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::common::Recorder;
use crate::common::runs::request;
use pandra_ops::session::{RemoveSessionsRequest, session_rm};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Context, Force, InitRequest, RunOutcome, RunRequest, WorkspaceChoice, init, run_in,
};
use pandra_protocol::{ErrorCode, ErrorObject, Event, IssueCode, LockKind, QuestId, SessionId};
use pandra_state::{CreatedQuest, SessionRecord, Sessions, Store, home_dir};
use pandra_test_support::{
    GitFixture, HarnessFixture, Scenario, TempDir, hermetic_env, link_git, workspace_bin,
};
use serde_json::{Value, json};

use crate::common::quests::quest_in_workspace;

/// The project `reviewer` made by `pandra init` and committed in a repository, as the current
/// directory of runs with the fake harness on `PATH`.
struct Fixture {
    temp: TempDir,
    repo: GitFixture,
    harness: HarnessFixture,
    cx: Context,
    events: Arc<Recorder>,
}

impl Fixture {
    async fn new() -> Self {
        let temp = TempDir::new();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).expect("create the harness directory");
        let harness = HarnessFixture::install(&bin, &Scenario::answer("done"));
        let repo = GitFixture::init(&temp.path().join("reviewer"));
        // The fake harness, and the host's `git` alone.
        link_git(&bin);
        let events = Arc::new(Recorder::default());
        let cx = ContextBuilder::new(repo.path())
            .vars(hermetic_env(temp.path()))
            .var("PATH", bin)
            .var("GIT_CONFIG_NOSYSTEM", "1")
            .pandra_bin(workspace_bin("pandra"))
            .build()
            .expect("HOME is set")
            .with_events(Arc::<Recorder>::clone(&events));
        init(&cx, InitRequest::default()).await.expect("init");
        repo.commit_all("the agent");
        Self {
            temp,
            repo,
            harness,
            cx,
            events,
        }
    }

    /// A headless run of the project in `workspace`, as it ended.
    async fn run(&self, workspace: WorkspaceChoice) -> RunOutcome {
        self.events.0.lock().expect("not poisoned").clear();
        let request = RunRequest {
            workspace,
            ..request()
        };
        run_in(&self.cx, request, self.temp.path()).await
    }

    /// The session of a headless run in `workspace` that succeeded.
    async fn session(&self, workspace: WorkspaceChoice) -> SessionId {
        let outcome = self.run(workspace).await;
        assert_eq!(outcome.exit_code(), 0, "{:?}", self.events);
        outcome.result.session_id.expect("a session was created")
    }

    async fn rm(&self, id: &SessionId) {
        let request = RemoveSessionsRequest {
            sessions: vec![id.to_string()],
            force: Force::No,
        };
        let removed = session_rm(&self.cx, request).await.expect("removed");
        assert_eq!(removed.removed.len(), 1, "{removed:?}");
    }

    fn record(&self, id: &SessionId) -> SessionRecord {
        Sessions::open(self.cx.dirs())
            .expect("open the sessions")
            .read(id)
            .expect("a readable record")
            .expect("a record")
    }

    fn workspace(&self, id: &SessionId) -> PathBuf {
        PathBuf::from(&self.record(id).workspace.path)
    }

    fn home(&self, id: &SessionId) -> PathBuf {
        home_dir(self.cx.dirs().data_dir(), id)
    }

    fn sessions_dir(&self) -> PathBuf {
        self.cx.dirs().data_dir().join("sessions")
    }

    fn sessions(&self) -> Sessions {
        Sessions::open(self.cx.dirs()).expect("open the sessions")
    }

    /// Creates the quest `byte` with its generated workspace, as a quest does before its first
    /// step.
    fn quest(&self, byte: u8) -> (QuestId, CreatedQuest, PathBuf) {
        quest_in_workspace(&self.sessions(), byte, None)
    }

    /// The directory where the harness ran last.
    fn last_cwd(&self) -> PathBuf {
        self.harness
            .invocations()
            .pop()
            .expect("the harness ran")
            .cwd
    }

    /// The local branches of the repository.
    fn branches(&self) -> Vec<String> {
        self.repo
            .git(&["for-each-ref", "--format=%(refname:short)", "refs/heads/"])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The first error the last operation reported.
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

#[tokio::test]
async fn a_known_workspace_sharer_and_an_unreadable_record_warn_only_about_the_home() {
    let f = Fixture::new().await;
    let (quest, created, directory) = f.quest(1);
    let owner = f.session(WorkspaceChoice::Quest(quest)).await;
    let sharer = f.session(WorkspaceChoice::Quest(quest)).await;
    f.sessions()
        .remove_quest(created.lock)
        .expect("the quest ended");
    let home = f.home(&owner);
    // List the unreadable record before the known sharer.
    let broken = f
        .sessions_dir()
        .join(SessionId::from_random_bytes([0; 16]).to_string());
    fs::create_dir(&broken).expect("create the session directory");
    let file = broken.join("session.json");
    fs::write(&file, b"not a record").expect("write the unreadable record");

    let removed = session_rm(
        &f.cx,
        RemoveSessionsRequest {
            sessions: vec![owner.to_string()],
            force: Force::No,
        },
    )
    .await
    .expect("removed");

    let warning = removed
        .warnings
        .iter()
        .find(|issue| issue.code == IssueCode::RecordInvalid)
        .expect("the unreadable record may use the home");
    assert_eq!(
        warning.details,
        Some(json!({"records": [file], "home": home, "workspace": null}))
    );
    assert!(home.is_dir(), "the unreadable session may use the home");
    assert!(directory.is_dir(), "the sharer still uses the workspace");
    assert_eq!(f.workspace(&sharer), directory);
}

#[tokio::test]
async fn runs_in_a_quests_workspace_share_it_and_record_the_quest() {
    let f = Fixture::new().await;
    let (quest, _created, directory) = f.quest(1);

    let first = f.session(WorkspaceChoice::Quest(quest)).await;
    assert_eq!(f.last_cwd(), directory, "it works in the quest's directory");
    let second = f.session(WorkspaceChoice::Quest(quest)).await;
    assert_eq!(f.last_cwd(), directory);
    for id in [first, second] {
        let record = f.record(&id);
        assert_eq!(
            (
                record.workspace_quest,
                record.shares_with,
                PathBuf::from(&record.workspace.path)
            ),
            (Some(quest), None, directory.clone())
        );
        assert!(f.home(&id).is_dir(), "each has a harness home of its own");
    }
}

#[tokio::test]
async fn a_quests_generated_workspace_goes_with_its_last_user() {
    let f = Fixture::new().await;
    let (quest, created, _) = f.quest(1);
    let first = f.session(WorkspaceChoice::Quest(quest)).await;
    let second = f.session(WorkspaceChoice::Quest(quest)).await;
    let directory = f.workspace(&first);
    f.sessions()
        .remove_quest(created.lock)
        .expect("remove the quest's record");

    f.rm(&second).await;
    assert!(directory.is_dir(), "the first still works in it");
    assert!(!f.home(&second).exists(), "the second's home goes with it");
    assert!(f.home(&first).is_dir());

    f.rm(&first).await;
    assert!(!directory.exists(), "the last session took it");
    assert!(!f.home(&first).exists());
}

#[tokio::test]
async fn a_run_in_a_quests_workspace_that_is_gone_is_refused_before_anything_starts() {
    let f = Fixture::new().await;
    let gone = QuestId::from_random_bytes([7; 16]);
    let sessions = || fs::read_dir(f.sessions_dir()).map_or(0, Iterator::count);
    let outcome = f.run(WorkspaceChoice::Quest(gone)).await;
    assert_ne!(outcome.exit_code(), 0, "refused");
    assert_eq!(
        f.error().code,
        ErrorCode::QuestIdNotFound,
        "{:?}",
        f.error()
    );
    assert_eq!(sessions(), 0, "no session was created");

    // As a resume of a session in it would be.
    let (emptied, _created, directory) = f.quest(2);
    fs::remove_dir(directory).expect("remove its workspace");
    let outcome = f.run(WorkspaceChoice::Quest(emptied)).await;
    assert_ne!(outcome.exit_code(), 0);
    assert_eq!(
        f.error().code,
        ErrorCode::WorkspaceMissing,
        "{:?}",
        f.error()
    );
    assert_eq!(sessions(), 0, "no session was created");
}

#[tokio::test]
async fn a_worktree_on_another_owners_branch_is_never_removed() {
    let f = Fixture::new().await;
    let (quest, created, _) = f.quest(1);
    let session = f.session(WorkspaceChoice::Quest(quest)).await;
    // The session's record names a worktree of the quest's directory on another's branch, as an
    // agent could write it.
    let file = f
        .sessions_dir()
        .join(session.to_string())
        .join("session.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&file).expect("read")).expect("JSON");
    record["workspace"]["kind"] = json!({ "worktree": {
        "common_dir": f.repo.path().join(".git"),
        "branch": format!("pandra/{}", "0".repeat(12)),
        "start_commit": f.repo.git(&["rev-parse", "HEAD"]).trim(),
    }});
    fs::write(&file, serde_json::to_vec(&record).expect("JSON")).expect("write");
    f.sessions()
        .remove_quest(created.lock)
        .expect("remove the quest's record");

    let request = RemoveSessionsRequest {
        sessions: vec![session.to_string()],
        force: Force::Yes,
    };
    let error = session_rm(&f.cx, request).await.expect_err("refused");
    assert_eq!(error.code(), ErrorCode::RecordInvalid, "{error:?}");
    assert!(f.workspace(&session).is_dir(), "nothing was removed");
}

#[tokio::test]
async fn a_worktree_a_run_joined_during_its_removal_stays() {
    let f = Fixture::new().await;
    let first = f.session(WorkspaceChoice::Worktree).await;
    let worktree = f.workspace(&first);
    let branch = format!("pandra/{}", first.short());

    // The store lock held, as by a run about to write a session in the worktree.
    let store = Store::open(f.cx.dirs()).expect("open the store");
    let locks = store.lock_dir().expect("the lock directory");
    let store_lock = locks.store(|| {}).await.expect("the store lock");
    let cx = f.cx.clone();
    let removal = tokio::spawn(async move {
        let request = RemoveSessionsRequest {
            sessions: vec![first.to_string()],
            force: Force::No,
        };
        session_rm(&cx, request).await
    });
    // The removal found the worktree unshared and now waits for the lock to check again.
    let waits = || {
        f.events
            .0
            .lock()
            .expect("not poisoned")
            .iter()
            .any(|event| {
                matches!(
                    event,
                    Event::LockWait {
                        lock: LockKind::Store
                    }
                )
            })
    };
    for _ in 0..1000 {
        if waits() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(waits(), "the removal waits for the store lock");

    let sessions = Sessions::open(f.cx.dirs()).expect("open the sessions");
    let mut joined = f.record(&first);
    joined.id = SessionId::from_random_bytes([9; 16]);
    joined.shares_with = Some(first);
    joined.runs = Vec::new();
    let session_lock = sessions
        .lock_new_session(&joined.id)
        .expect("a new session's lock");
    sessions
        .create_session(&store_lock, &session_lock, &joined)
        .expect("write the record");
    drop(store_lock);

    let removed = removal.await.expect("the removal ran").expect("removed");
    assert_eq!(removed.removed.len(), 1, "{removed:?}");
    assert!(worktree.is_dir(), "the joined session still works in it");
    assert!(f.branches().contains(&branch), "{:?}", f.branches());
}

#[tokio::test]
async fn the_quests_record_keeps_its_workspace_after_its_last_session() {
    let f = Fixture::new().await;
    let (quest, _created, directory) = f.quest(1);
    let session = f.session(WorkspaceChoice::Quest(quest)).await;

    f.rm(&session).await;

    assert!(directory.is_dir(), "the quest still holds it");
}
