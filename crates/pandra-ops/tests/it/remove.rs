//! Listing and removing sessions: derived states and order, selection, the removal order, what
//! removal never touches, owned and interrupted sessions, and run records shared by sessions.
//!
//! An owner is simulated in the test itself: a run of this process holds the session's lock and
//! serves the control socket.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use pandra_fs::Clock;
use pandra_ops::session::{
    RemoveRefusal, Removed, SessionListing, find_session, list_sessions, remove_session_in,
};
use pandra_ops::testing::{ContextBuilder, begin_root};
use pandra_ops::{Context, Force, InitRequest, LockfileMode};
use pandra_ops::{
    NewSession, PlannedWorkspace, Run, RunEnd, RunOwner, SessionPackage, allocate_session_id,
};
use pandra_ops::{build_project, init};
use pandra_protocol::{
    ErrorCode, HarnessKind, Identity, InteractionMode, IssueCode, Outcome, RunId, SessionId,
    SessionName, SessionSelector, SessionState, Usage,
};
use pandra_state::{
    AgentRef, LockAttempt, RemovalIntent, SessionRecord, Sessions, Store, WorkspaceOwner,
    external_workspace, generated_workspace_dir,
};
use pandra_test_support::{TempDir, hermetic_env};
use serde_json::json;

use crate::common::sessions::{Unusable, plant_unusable_record};
use tokio::net::UnixListener;
use tokio::time::Instant;

/// 2026-11-10T00:00:00Z, where every test clock starts.
const START: u64 = 1_794_268_800;

/// How a run that was stopped ends.
pub(crate) const INTERRUPTED: RunEnd = RunEnd {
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

/// A clock that moves only when a test moves it.
#[derive(Debug)]
struct TestClock(AtomicU64);

impl TestClock {
    fn advance(&self) {
        self.0.fetch_add(60, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(self.0.load(Ordering::SeqCst))
    }
}

/// A project named `reviewer` made by `pandra init` in a home of its own, and the owner of the
/// runs a test starts, whose fallback socket directory is inside the test's directory.
pub(crate) struct Fixture {
    pub(crate) temp: TempDir,
    pub(crate) dir: PathBuf,
    clock: Arc<TestClock>,
    pub(crate) cx: Context,
    owner: RunOwner,
}

impl Fixture {
    pub(crate) async fn new() -> Self {
        // Under `/tmp`, so the owner binds its socket in the data directory, where the tests look
        // for it, however long the temporary directory is.
        let temp = TempDir::new_in(Path::new("/tmp"));
        let dir = temp.path().join("reviewer");
        fs::create_dir(&dir).expect("create the project directory");
        let clock = Arc::new(TestClock(AtomicU64::new(START)));
        let shared: Arc<dyn Clock> = Arc::<TestClock>::clone(&clock);
        let cx = ContextBuilder::new(&dir)
            .vars(hermetic_env(temp.path()))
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
        }
    }

    /// Begins a headless run at the root of a tree.
    pub(crate) fn begin(&self) -> Run {
        begin_root(&self.cx, &self.owner, InteractionMode::Headless, None).expect("begin")
    }

    /// Creates a session of the project in `run`, with the package published for it and its
    /// workspace made, as a run of `pandra run .` does.
    pub(crate) async fn create(&self, run: &mut Run, new: NewSession) -> SessionId {
        let id = run.create_session(&self.cx, new).await.expect("created");
        run.make_workspace(&self.cx, &id).expect("workspace made");
        id
    }

    /// A new session of the project with the ID `id`, in `workspace`.
    pub(crate) async fn new_session(
        &self,
        id: SessionId,
        workspace: PlannedWorkspace,
    ) -> NewSession {
        let built = build_project(&self.cx, &self.dir, LockfileMode::Frozen)
            .await
            .expect("build");
        let staged = self.store().stage(&built.package).expect("stage");
        NewSession {
            id,
            name: None,
            agent: AgentRef {
                identity: Identity::LocalPath(self.dir.to_str().expect("UTF-8").to_owned()),
                package_digest: *staged.digest(),
                approval: pandra_state::PackageApproval::default(),
            },
            target: None,
            harness: HarnessKind::ClaudeCode,
            instructions_mode: None,
            added_instructions: Vec::new(),
            workspace,
            package: SessionPackage::Publish(staged),
            lineage: None,
            environment: None,
            shares_with: None,
            preload: None,
            vm: None,
        }
    }

    /// A session in a generated workspace holding a file, whose run ended leaving a conversation
    /// to resume; returns it with its run.
    pub(crate) async fn idle_session(&self) -> (SessionId, RunId) {
        let mut run = self.begin();
        let run_id = *run.id();
        let new = self
            .new_session(
                allocate_session_id().expect("an ID"),
                PlannedWorkspace::Generated,
            )
            .await;
        let id = self.create(&mut run, new).await;
        fs::write(self.workspace(&id).join("notes.md"), "work\n").expect("write a file");
        run.update_session(&self.cx, &id, |record| record.resumable = true)
            .expect("updated");
        run.finish(&self.cx, INTERRUPTED).expect("finished");
        (id, run_id)
    }

    pub(crate) async fn remove(
        &self,
        id: &SessionId,
        force: Force,
    ) -> Result<Removed, RemoveRefusal> {
        remove_session_in(&self.cx, id, force, self.temp.path()).await
    }

    fn store(&self) -> Store {
        Store::open(self.cx.dirs()).expect("open the store")
    }

    /// The records as another process sees them, through lock files it opens itself.
    pub(crate) fn sessions(&self) -> Sessions {
        Sessions::open(self.cx.dirs()).expect("open the sessions")
    }

    /// The control socket that the record of `run` names.
    pub(crate) fn socket(&self, run: &RunId) -> PathBuf {
        let socket = self
            .sessions()
            .read_run(run)
            .expect("readable")
            .and_then(|record| record.socket)
            .expect("the run names its socket");
        PathBuf::from(socket)
    }

    pub(crate) fn data_dir(&self) -> &Path {
        self.cx.dirs().data_dir()
    }

    pub(crate) fn workspace(&self, id: &SessionId) -> PathBuf {
        generated_workspace_dir(self.data_dir(), &WorkspaceOwner::Session(*id))
    }

    pub(crate) fn session_lock_file(&self, id: &SessionId) -> PathBuf {
        self.data_dir().join(format!("locks/session-{id}.lock"))
    }

    /// The record of `id`, read from disk.
    pub(crate) fn read(&self, id: &SessionId) -> Option<SessionRecord> {
        self.sessions().read(id).expect("a readable record")
    }

    fn has_run(&self, id: &RunId) -> bool {
        self.sessions()
            .read_run(id)
            .expect("a readable record")
            .is_some()
    }

    /// Rewrites the record of the free session `id` with `change`, as an agent or an interrupted
    /// command could leave it.
    pub(crate) fn rewrite(&self, id: &SessionId, change: impl FnOnce(&mut SessionRecord)) {
        let sessions = self.sessions();
        let LockAttempt::Acquired(lock) = sessions.try_lock_session(id).expect("tried") else {
            panic!("the session is free");
        };
        let mut record = self.read(id).expect("a record");
        change(&mut record);
        sessions.update(&lock, &record).expect("rewritten");
    }
}

/// The session ID that starts with `prefix`, followed by fixed bytes, so tests choose how IDs
/// share a prefix.
fn fixed_id(prefix: [u8; 3]) -> SessionId {
    let mut bytes = [0x11; 16];
    bytes[..3].copy_from_slice(&prefix);
    SessionId::from_random_bytes(bytes)
}

#[tokio::test]
async fn listing_derives_states_and_sorts() {
    let fixture = Fixture::new().await;
    let mut first = fixture.begin();
    let new = fixture
        .new_session(fixed_id([0x01, 0, 0]), PlannedWorkspace::Generated)
        .await;
    let oldest = fixture.create(&mut first, new).await;
    fixture.clock.advance();
    let mut second = fixture.begin();
    let new = fixture
        .new_session(fixed_id([0x02, 0, 0]), PlannedWorkspace::Generated)
        .await;
    let newer = fixture.create(&mut second, new).await;
    fixture.clock.advance();
    // Both end together, so their last activity ties and their creation decides.
    first.finish(&fixture.cx, INTERRUPTED).expect("finished");
    second.finish(&fixture.cx, INTERRUPTED).expect("finished");
    fixture.clock.advance();
    let mut crashed = fixture.begin();
    let new = fixture
        .new_session(fixed_id([0x03, 0, 0]), PlannedWorkspace::Generated)
        .await;
    let orphan = fixture.create(&mut crashed, new).await;
    crashed
        .update_session(&fixture.cx, &orphan, |record| record.resumable = true)
        .expect("updated");
    // Its owner dies without ending the run.
    drop(crashed);
    fixture.clock.advance();

    let listing = list_sessions(&fixture.cx).expect("listed");

    let order: Vec<SessionId> = listing.sessions.iter().map(|record| record.id).collect();
    assert_eq!(order, [orphan, newer, oldest]);
    assert_eq!(listing.sessions[0].state, SessionState::Idle);
    assert_eq!(listing.warnings, []);
}

#[tokio::test]
async fn selection_reports_ambiguity() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let mut ids = Vec::new();
    for (id, name) in [
        (fixed_id([0xab, 0xcd, 0x01]), None),
        (fixed_id([0xab, 0xcd, 0x02]), None),
        (fixed_id([0x12, 0x34, 0x56]), Some("pr-12")),
    ] {
        let mut new = fixture.new_session(id, PlannedWorkspace::Generated).await;
        new.name = name.map(|name| SessionName::try_new(name).expect("a name"));
        ids.push(fixture.create(&mut run, new).await);
    }
    let listing = list_sessions(&fixture.cx).expect("listed");
    let select = |text: &str| {
        find_session(&listing, &SessionSelector::parse(text).expect("a selector"))
            .map(|record| record.id)
    };

    let error = select("abcd").expect_err("ambiguous");
    assert_eq!(error.code(), ErrorCode::SessionAmbiguous);
    let message = error.to_string();
    for id in &ids[..2] {
        assert!(message.contains(&id.short()), "{id} is listed: {message}");
    }
    let details = error.to_error_object().details.expect("details");
    assert_eq!(details["count"], 2);

    assert_eq!(select("ABCD01").expect("a prefix of one"), ids[0]);
    assert_eq!(select("pr-12").expect("a name"), ids[2]);
    assert_eq!(
        select("ffff").expect_err("nothing matches").code(),
        ErrorCode::SessionNotFound
    );
}

#[test]
fn a_selector_that_matches_nothing_names_the_closest_names() {
    // The listing's order, the most recently active first, differs from the names' order, so a
    // tie that follows the names or a ranking that follows the listing gives other names.
    let names = [
        Some("unfetched-sources-review"),
        Some("pr-15"),
        Some("unfetched-sources-fetch"),
        None,
        Some("pr-12"),
        Some("abcdef"),
        Some("pr-14"),
        Some("pr-13"),
        Some("docs"),
        // A second session of the same name, which is named once.
        Some("docs"),
        // A name of a full ID's shape, which a selector reads as an ID.
        Some("ffffffffffffffffffffffffffffffff"),
    ];
    let data = TempDir::new();
    let listing = SessionListing {
        sessions: names
            .iter()
            .zip(0u8..)
            .map(|(name, n)| SessionRecord {
                name: name.map(|name| SessionName::try_new(name).expect("a name")),
                ..pandra_state::testing::session_record(data.path(), fixed_id([0x77, 0x77, n]))
            })
            .collect(),
        warnings: Vec::new(),
    };
    for (label, text, message, details) in [
        (
            "a word added to a name",
            "unfetched-sources-fetch-dev",
            "no session matches unfetched-sources-fetch-dev; the closest name is unfetched-sources-fetch",
            Some(json!({"closest": ["unfetched-sources-fetch"]})),
        ),
        (
            "the start of two names, the closer first",
            "unfetched-sources",
            "no session matches unfetched-sources; the closest names are unfetched-sources-fetch, unfetched-sources-review",
            Some(json!({"closest": ["unfetched-sources-fetch", "unfetched-sources-review"]})),
        ),
        (
            "four equally close names, three in the listing's order",
            "pr-1",
            "no session matches pr-1; the closest names are pr-15, pr-12, pr-14",
            Some(json!({"closest": ["pr-15", "pr-12", "pr-14"]})),
        ),
        (
            "two edits",
            "dosc",
            "no session matches dosc; the closest name is docs",
            Some(json!({"closest": ["docs"]})),
        ),
        ("three edits", "dxyzs", "no session matches dxyzs", None),
        (
            "an ID prefix that no ID starts with",
            "abcdee",
            "no session matches abcdee; the closest name is abcdef",
            Some(json!({"closest": ["abcdef"]})),
        ),
        (
            "a name of a full ID's shape",
            "fffffffffffffffffffffffffffffff",
            "no session matches fffffffffffffffffffffffffffffff",
            None,
        ),
        (
            "a full ID",
            "abcdef00000000000000000000000000",
            "no session matches abcdef00000000000000000000000000",
            None,
        ),
    ] {
        let selector = SessionSelector::parse(text).expect("a selector");
        let error = find_session(&listing, &selector).expect_err(label);
        let object = error.to_error_object();
        let steps: Vec<Option<&str>> = object
            .remediation
            .iter()
            .map(|step| step.command.as_deref())
            .collect();
        assert_eq!(
            (object.code, object.message.as_str(), object.details, steps),
            (
                ErrorCode::SessionNotFound,
                message,
                details,
                vec![Some("pandra ps -a")]
            ),
            "{label}"
        );
    }
}

#[tokio::test]
async fn removal_follows_the_order() {
    let fixture = Fixture::new().await;
    let (id, run_id) = fixture.idle_session().await;
    let digest = fixture.read(&id).expect("a record").agent.package_digest;

    let removed = fixture.remove(&id, Force::No).await.expect("removed");

    assert_eq!(
        removed,
        Removed {
            session_id: id,
            name: None,
            workspace_removed: true,
            quest_id: None,
            workspace_quest: None,
            force: Force::No,
            warnings: Vec::new(),
        }
    );
    assert!(!fixture.workspace(&id).exists(), "the workspace is gone");
    assert_eq!(fixture.read(&id), None, "the record is gone");
    assert!(
        !fixture
            .data_dir()
            .join("sessions")
            .join(id.to_string())
            .exists(),
        "the session's directory is gone"
    );
    assert!(
        fixture
            .store()
            .package(&digest)
            .expect("readable")
            .is_none(),
        "the package its last session used is released"
    );
    assert!(!fixture.has_run(&run_id), "the run record is gone");
    assert!(
        !fixture.session_lock_file(&id).exists(),
        "the lock file is gone"
    );
    let leftovers: Vec<_> = fs::read_dir(fixture.data_dir().join("tmp"))
        .expect("tmp/ exists")
        .collect();
    assert!(
        leftovers.is_empty(),
        "what was renamed away is deleted: {leftovers:?}"
    );
}

#[tokio::test]
async fn unreleased_packages_are_warnings() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    let digest = fixture.read(&id).expect("a record").agent.package_digest;
    // Another session's record that cannot be read could name the package, so it is kept.
    let unreadable = fixture
        .data_dir()
        .join("sessions")
        .join(allocate_session_id().expect("an ID").to_string());
    fs::create_dir(&unreadable).expect("create a session directory");
    fs::write(unreadable.join("session.json"), "{").expect("plant a damaged record");

    let removed = fixture.remove(&id, Force::No).await.expect("removed");

    // The home and workspace stay too: the unreadable record could be a session that shares them.
    let [kept, warning] = removed.warnings.as_slice() else {
        panic!("two warnings: {:?}", removed.warnings);
    };
    assert_eq!(kept.code, IssueCode::RecordInvalid);
    assert_eq!(warning.code, IssueCode::PackageKept);
    assert!(
        warning.message.contains(&digest.to_string()),
        "{}",
        warning.message
    );
    assert_eq!(fixture.read(&id), None, "the record is gone");
    assert!(
        !fixture.session_lock_file(&id).exists(),
        "the lock file is gone"
    );
    assert!(
        fixture
            .store()
            .package(&digest)
            .expect("readable")
            .is_some(),
        "the package stays for a later release"
    );
}

/// The step of the warning that keeps a package for another session's record of an older form
/// removes that session, run as printed.
#[tokio::test]
async fn the_step_of_a_kept_package_removes_the_older_forms_session() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    let older = allocate_session_id().expect("an ID");
    plant_unusable_record(&fixture.cx, older, Unusable::OlderForm);

    let removed = fixture.remove(&id, Force::No).await.expect("removed");

    let kept = removed
        .warnings
        .iter()
        .find(|warning| warning.code == IssueCode::PackageKept)
        .unwrap_or_else(|| panic!("a package_kept warning: {:?}", removed.warnings));
    let details = kept.details.as_ref().expect("details");
    let step = details["remediation"][0]["command"]
        .as_str()
        .unwrap_or_else(|| panic!("a step: {details}"));
    let words = shlex::split(step).expect("a shell command line");
    let [pandra, session, remove, force, printed] = words.as_slice() else {
        panic!("five words: {words:?}");
    };
    assert_eq!(
        [pandra, session, remove, force].map(String::as_str),
        ["pandra", "session", "remove", "--force"]
    );
    fixture
        .remove(&printed.parse().expect("a session ID"), Force::Yes)
        .await
        .expect("the printed step removes the session");
    assert!(
        !fixture
            .data_dir()
            .join("sessions")
            .join(older.to_string())
            .exists(),
        "the older form's session is gone"
    );
}

#[tokio::test]
async fn external_workspaces_are_never_removed() {
    let fixture = Fixture::new().await;
    let external = fixture.temp.path().join("project");
    fs::create_dir(&external).expect("create the external directory");
    fs::write(external.join("main.rs"), "fn main() {}\n").expect("write a file");
    let canonical = external_workspace(&external, fixture.data_dir()).expect("usable");
    let mut run = fixture.begin();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::External(canonical),
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    run.finish(&fixture.cx, INTERRUPTED).expect("finished");

    let removed = fixture.remove(&id, Force::No).await.expect("removed");

    assert!(!removed.workspace_removed);
    assert_eq!(fixture.read(&id), None, "the session is removed");
    assert_eq!(
        fs::read_to_string(external.join("main.rs")).expect("the file is kept"),
        "fn main() {}\n"
    );
}

#[tokio::test]
async fn owned_sessions_are_skipped() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    let before = fixture.read(&id);

    let refusal = fixture.remove(&id, Force::No).await.expect_err("owned");

    assert_eq!(
        refusal,
        RemoveRefusal::Busy {
            run: Some(*run.id())
        }
    );
    assert_eq!(fixture.read(&id), before, "the record is unchanged");
    assert!(fixture.workspace(&id).is_dir(), "the workspace stays");
    assert!(
        !run.control().stop_token().is_cancelled(),
        "the run was not asked to stop"
    );
}

#[tokio::test(start_paused = true)]
async fn force_stops_the_owner_first() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let run_id = *run.id();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    let cx = &fixture.cx;
    // The owner ends its run when it is asked to stop, and gives up waiting long after the
    // removal would have.
    let owner = async move {
        let token = run.control().stop_token().clone();
        let stopped = tokio::time::timeout(Duration::from_secs(60), token.cancelled())
            .await
            .is_ok();
        (stopped, run.finish(cx, INTERRUPTED))
    };

    let ((stopped, finished), removed) = tokio::join!(owner, fixture.remove(&id, Force::Yes));

    assert!(stopped, "the owner was asked to stop");
    finished.expect("the owner ended its run");
    assert_eq!(removed.expect("removed").session_id, id);
    assert_eq!(fixture.read(&id), None, "the record is gone");
    assert!(!fixture.workspace(&id).exists(), "the workspace is gone");
    assert!(!fixture.has_run(&run_id), "the ended run's record is gone");
}

/// A run asked to stop may remove the session itself as it ends, as a run removes a `/new`
/// session that never had a conversation; the forced removal reports that removal, and the
/// workspace the session shares with the launch session stays with it.
#[tokio::test(start_paused = true)]
async fn force_reports_a_session_its_run_removed() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let launch = fixture.create(&mut run, new).await;
    let new = NewSession {
        shares_with: Some(launch),
        ..fixture
            .new_session(
                allocate_session_id().expect("an ID"),
                PlannedWorkspace::Generated,
            )
            .await
    };
    let id = run.create_session(&fixture.cx, new).await.expect("created");
    let cx = &fixture.cx;
    let root = fixture.temp.path();
    // The owner ends its run when it is asked to stop and removes the session itself, before
    // the forced removal tries the lock again.
    let owner = async move {
        let token = run.control().stop_token().clone();
        let stopped = tokio::time::timeout(Duration::from_secs(60), token.cancelled())
            .await
            .is_ok();
        run.finish(cx, INTERRUPTED).expect("finished");
        let removed = remove_session_in(cx, &id, Force::No, root).await;
        (stopped, removed.expect("the run removed it"))
    };

    let ((stopped, _), removed) = tokio::join!(owner, fixture.remove(&id, Force::Yes));

    assert!(stopped, "the owner was asked to stop");
    assert_eq!(
        removed,
        Ok(Removed {
            session_id: id,
            name: None,
            workspace_removed: false,
            quest_id: None,
            workspace_quest: None,
            force: Force::Yes,
            warnings: Vec::new(),
        })
    );
    assert!(
        fixture.workspace(&launch).is_dir(),
        "the launch session keeps it"
    );
}

#[tokio::test(start_paused = true)]
async fn stop_timeout_when_the_owner_ignores_stop() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    let before = fixture.read(&id);
    let start = Instant::now();

    let refusal = fixture
        .remove(&id, Force::Yes)
        .await
        .expect_err("not released");

    let waited = start.elapsed();
    let RemoveRefusal::Failed(error) = refusal else {
        panic!("a failure: {refusal:?}");
    };
    assert_eq!(error.code(), ErrorCode::StopTimeout, "{error}");
    assert!(
        (Duration::from_secs(25)..Duration::from_secs(26)).contains(&waited),
        "waited {waited:?}"
    );
    assert!(
        run.control().stop_token().is_cancelled(),
        "the run was asked to stop"
    );
    assert_eq!(fixture.read(&id), before, "the record is unchanged");
}

#[tokio::test(start_paused = true)]
async fn stop_timeout_when_the_owner_cannot_be_reached() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    // The owner holds the session, and nothing listens where its record names its socket.
    fs::remove_file(fixture.socket(run.id())).expect("remove the owner's socket");

    unreached_owner_times_out(&fixture, &id).await;
}

#[tokio::test(start_paused = true)]
async fn stop_timeout_when_the_owner_does_not_answer() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    // The owner takes every connection and answers nothing, not even the `hello`, whose own limit
    // of 10 seconds would end a try past the 25 seconds.
    let socket = fixture.socket(run.id());
    fs::remove_file(&socket).expect("remove the owner's socket");
    let listener = UnixListener::bind(&socket).expect("listen in its place");
    // Ends with the test's runtime.
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let (connection, _) = listener.accept().await.expect("accept");
            held.push(connection);
        }
    });

    unreached_owner_times_out(&fixture, &id).await;
}

/// Removes the session `id` with `--force` while its owner cannot be reached, and checks that the
/// removal fails with `stop_timeout` 25 seconds after it started, leaving the session's record.
async fn unreached_owner_times_out(fixture: &Fixture, id: &SessionId) {
    let before = fixture.read(id);
    let start = Instant::now();

    let refusal = fixture
        .remove(id, Force::Yes)
        .await
        .expect_err("not released");

    let waited = start.elapsed();
    let RemoveRefusal::Failed(error) = refusal else {
        panic!("a failure: {refusal:?}");
    };
    assert_eq!(error.code(), ErrorCode::StopTimeout, "{error}");
    assert!(
        error
            .to_string()
            .ends_with("within 25 seconds while its owner could not be reached"),
        "{error}"
    );
    assert!(
        (Duration::from_secs(25)..Duration::from_secs(26)).contains(&waited),
        "waited {waited:?}"
    );
    assert_eq!(fixture.read(id), before, "the record is unchanged");
}

#[tokio::test(start_paused = true)]
async fn an_owner_reached_late_has_the_whole_wait_after_it_is_asked() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    // The owner's socket is out of reach for 20 seconds.
    let socket = fixture.socket(run.id());
    let away = socket.with_extension("away");
    fs::rename(&socket, &away).expect("move the owner's socket away");
    let cx = &fixture.cx;
    // Asked at 20 seconds, the owner ends its run 20 seconds later: past 25 seconds from the
    // removal's start, and within 25 of being asked.
    let owner = async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        fs::rename(&away, &socket).expect("put the owner's socket back");
        let token = run.control().stop_token().clone();
        tokio::time::timeout(Duration::from_secs(60), token.cancelled())
            .await
            .expect("the owner was asked to stop");
        tokio::time::sleep(Duration::from_secs(20)).await;
        run.finish(cx, INTERRUPTED).expect("finished");
    };

    let ((), removed) = tokio::join!(owner, fixture.remove(&id, Force::Yes));

    assert_eq!(removed.expect("removed").session_id, id);
}

#[tokio::test]
async fn removing_sessions_are_finished() {
    for workspace_left in [true, false] {
        let fixture = Fixture::new().await;
        let (id, _) = fixture.idle_session().await;
        // An earlier removal recorded its intent and stopped, before or after the workspace went.
        fixture.rewrite(&id, |record| {
            record.state = SessionState::Removing;
            record.removal = Some(RemovalIntent {
                started_at: record.updated_at,
                force: Force::No,
            });
        });
        if !workspace_left {
            fs::remove_dir_all(fixture.workspace(&id)).expect("delete the workspace");
        }

        let removed = fixture.remove(&id, Force::No).await;

        assert_eq!(
            removed.expect("finished").session_id,
            id,
            "workspace left: {workspace_left}"
        );
        assert_eq!(fixture.read(&id), None, "workspace left: {workspace_left}");
        assert!(!fixture.workspace(&id).exists());
    }
}

#[tokio::test]
async fn recorded_paths_are_never_trusted() {
    let fixture = Fixture::new().await;
    let (edited, edited_run) = fixture.idle_session().await;
    let (neighbor, _) = fixture.idle_session().await;
    let elsewhere = fixture.temp.path().join("elsewhere");
    fs::create_dir(&elsewhere).expect("create the other directory");
    fs::write(elsewhere.join("keep.md"), "keep\n").expect("write a file");
    fixture.rewrite(&edited, |record| {
        record.workspace.path = elsewhere.to_str().expect("UTF-8").to_owned();
    });

    let listing = list_sessions(&fixture.cx).expect("listed");
    let listed: Vec<SessionId> = listing.sessions.iter().map(|record| record.id).collect();
    assert_eq!(listed, [neighbor], "the edited record is not listed");
    let [warning] = listing.warnings.as_slice() else {
        panic!("one warning: {:?}", listing.warnings);
    };
    assert_eq!(warning.code, IssueCode::RecordInvalid);
    assert!(
        warning.message.contains(&edited.to_string()) && warning.message.contains("inconsistent"),
        "{}",
        warning.message
    );

    // Removal reads the record like every command, so it reports the record and removes nothing;
    // only `--force` removes a session whose record is of an older form.
    let refused = fixture
        .remove(&edited, Force::No)
        .await
        .expect_err("the record cannot be used");

    let RemoveRefusal::Unreadable(error) = refused else {
        panic!("a failure: {refused:?}");
    };
    assert_eq!(error.code(), ErrorCode::RecordInvalid);
    assert!(
        fixture.workspace(&edited).exists(),
        "nothing of the session is removed"
    );
    assert_eq!(
        fs::read_to_string(elsewhere.join("keep.md")).expect("the file is kept"),
        "keep\n",
        "the recorded path is never followed"
    );
    assert!(fixture.has_run(&edited_run), "its run record stays");
}

#[tokio::test]
async fn shared_runs_survive_one_session() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let run_id = *run.id();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let new = fixture
            .new_session(
                allocate_session_id().expect("an ID"),
                PlannedWorkspace::Generated,
            )
            .await;
        ids.push(fixture.create(&mut run, new).await);
    }
    run.finish(&fixture.cx, INTERRUPTED).expect("finished");

    fixture.remove(&ids[0], Force::No).await.expect("removed");
    assert!(
        fixture.has_run(&run_id),
        "the other session still names the run"
    );

    fixture.remove(&ids[1], Force::No).await.expect("removed");
    assert!(!fixture.has_run(&run_id), "no session names the run");
}
