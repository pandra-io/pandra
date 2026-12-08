//! `pandra session prune` through the public operation: what the confirmation says, which
//! sessions are skipped and why, and what a failed removal reports. Sessions are made the way a
//! run makes them, in a repository so that one can work in a worktree.

use std::fs;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use pandra_ops::session::{
    PruneAnswer, RemoveRefusal, remove_session_in, session_prune, session_prune_outcome,
};
use pandra_ops::testing::{ContextBuilder, begin_root};
use pandra_ops::{
    Answer, Confirmations, Context, ContextOptions, InitRequest, Interaction, LockfileMode,
    PromptError, Prompter, Question, build_project, init,
};
use pandra_ops::{
    NewSession, PlannedWorkspace, PruneRequest, Run, RunEnd, RunOwner, SessionPackage,
    allocate_session_id, system_prune_in,
};
use pandra_protocol::{
    ErrorCode, HarnessKind, Identity, InteractionMode, IssueCode, Outcome, QuestId,
    RemediationStep, SessionId, SessionState, SessionsKept, Usage,
};
use pandra_state::testing::quest_record;
use pandra_state::{
    AgentRef, Force, LockAttempt, RemovalIntent, SessionLock, Sessions, Store, WorkspaceOwner,
    WorktreeRecord, generated_workspace_dir,
};
use pandra_test_support::{GitFixture, TempDir, git_vars, hermetic_env, skip_as_root};

mod older;

/// Gives the answer it is set to and keeps what it was asked.
#[derive(Debug)]
struct TestPrompter {
    answer: Answer,
    asked: Mutex<Vec<Question>>,
}

impl Prompter for TestPrompter {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        self.asked
            .lock()
            .expect("not poisoned")
            .push(question.clone());
        Ok(self.answer.clone())
    }
}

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

/// A repository holding the project `reviewer` made by `pandra init`, as the current directory.
struct Fixture {
    temp: TempDir,
    repo: GitFixture,
    prompter: Arc<TestPrompter>,
    cx: Context,
    owner: RunOwner,
}

impl Fixture {
    async fn new(interaction: Interaction, confirmations: Confirmations, answer: Answer) -> Self {
        let temp = TempDir::new();
        let repo = GitFixture::init(&temp.path().join("reviewer"));
        let prompter = Arc::new(TestPrompter {
            answer,
            asked: Mutex::new(Vec::new()),
        });
        let cx = ContextBuilder::new(repo.path())
            .vars(git_vars(&[]))
            .vars(hermetic_env(temp.path()))
            .options(ContextOptions {
                interaction,
                confirmations,
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
            .with_prompter(Arc::<TestPrompter>::clone(&prompter));
        init(&cx, InitRequest::default()).await.expect("init");
        repo.commit_all("the agent");
        let owner = RunOwner::start_in(&cx, temp.path()).expect("start owning runs");
        Self {
            temp,
            repo,
            prompter,
            cx,
            owner,
        }
    }

    /// A run that has created a session in `workspace`, with the workspace made.
    async fn start(&self, id: SessionId, workspace: PlannedWorkspace) -> (Run, SessionId) {
        let mut run =
            begin_root(&self.cx, &self.owner, InteractionMode::Headless, None).expect("begin");
        let built = build_project(&self.cx, self.repo.path(), LockfileMode::Frozen)
            .await
            .expect("build");
        let staged = Store::open(self.cx.dirs())
            .expect("open the store")
            .stage(&built.package)
            .expect("stage");
        let id = run
            .create_session(
                &self.cx,
                NewSession {
                    id,
                    name: None,
                    agent: AgentRef {
                        identity: Identity::LocalPath(
                            self.repo.path().to_str().expect("UTF-8").to_owned(),
                        ),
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
                },
            )
            .await
            .expect("created");
        run.make_workspace(&self.cx, &id).expect("workspace made");
        (run, id)
    }

    /// A session whose run ended, `idle` or `unavailable` as `state` says, whose workspace holds
    /// `files`.
    async fn ended(
        &self,
        state: SessionState,
        files: &[&str],
        workspace: PlannedWorkspace,
    ) -> SessionId {
        let (mut run, id) = self
            .start(allocate_session_id().expect("an ID"), workspace)
            .await;
        for file in files {
            fs::write(self.workspace(&id).join(file), "work\n").expect("write a file");
        }
        run.update_session(&self.cx, &id, |record| {
            record.resumable = state == SessionState::Idle;
        })
        .expect("updated");
        run.finish(&self.cx, INTERRUPTED).expect("finished");
        id
    }

    /// An idle session in a worktree that holds an untracked file, so its removal is refused.
    async fn worktree_with_work(&self) -> SessionId {
        let id = allocate_session_id().expect("an ID");
        let (mut run, id) = self.start(id, self.worktree(&id)).await;
        fs::write(self.workspace(&id).join("notes.md"), "work\n").expect("write a file");
        run.update_session(&self.cx, &id, |record| record.resumable = true)
            .expect("updated");
        run.finish(&self.cx, INTERRUPTED).expect("finished");
        id
    }

    /// A session that `run` creates in the workspace of its session `launch`, as a TUI's
    /// conversation switch does.
    async fn share(&self, run: &mut Run, launch: SessionId) -> SessionId {
        let agent = run.session(&launch).agent.clone();
        run.create_session(
            &self.cx,
            NewSession {
                id: allocate_session_id().expect("an ID"),
                name: None,
                agent,
                target: None,
                harness: HarnessKind::ClaudeCode,
                instructions_mode: None,
                added_instructions: Vec::new(),
                workspace: PlannedWorkspace::Generated,
                package: SessionPackage::Stored,
                lineage: None,
                environment: None,
                shares_with: Some(launch),
                preload: None,
                vm: None,
            },
        )
        .await
        .expect("created")
    }

    /// A worktree of the repository for the session `id`, on a branch of its own.
    fn worktree(&self, id: &SessionId) -> PlannedWorkspace {
        PlannedWorkspace::Worktree {
            path: self.workspace(id),
            worktree: WorktreeRecord {
                common_dir: fs::canonicalize(self.repo.path().join(".git"))
                    .expect("canonical path")
                    .to_str()
                    .expect("UTF-8")
                    .to_owned(),
                branch: format!("pandra/{}", id.short()),
                start_commit: self.repo.git(&["rev-parse", "HEAD"]),
            },
        }
    }

    /// Records that a removal of `id` started with `force` and stopped part way.
    fn interrupt_removal(&self, id: &SessionId, force: Force) {
        let sessions = Sessions::open(self.cx.dirs()).expect("open the sessions");
        let LockAttempt::Acquired(lock) = sessions.try_lock_session(id).expect("tried") else {
            panic!("the session is free");
        };
        let mut record = sessions.read(id).expect("readable").expect("a record");
        record.state = SessionState::Removing;
        record.removal = Some(RemovalIntent {
            started_at: record.updated_at,
            force,
        });
        sessions.update(&lock, &record).expect("rewritten");
    }

    fn workspace(&self, id: &SessionId) -> PathBuf {
        generated_workspace_dir(self.cx.dirs().data_dir(), &WorkspaceOwner::Session(*id))
    }

    fn exists(&self, id: &SessionId) -> bool {
        Sessions::open(self.cx.dirs())
            .expect("open the sessions")
            .read(id)
            .expect("a readable record")
            .is_some()
    }

    fn asked(&self) -> Vec<Question> {
        self.prompter.asked.lock().expect("not poisoned").clone()
    }
}

#[tokio::test]
async fn prune_asks_with_counts() {
    for (files, expected) in [
        (&[][..], "1 workspace with content"),
        (&["other.md"][..], "2 workspaces with content"),
    ] {
        let f = Fixture::new(Interaction::Terminal, Confirmations::Ask, Answer::No).await;
        let with_file = f
            .ended(
                SessionState::Idle,
                &["notes.md"],
                PlannedWorkspace::Generated,
            )
            .await;
        let empty = f
            .ended(SessionState::Idle, files, PlannedWorkspace::Generated)
            .await;
        let unavailable = f
            .ended(SessionState::Unavailable, &[], PlannedWorkspace::Generated)
            .await;

        let declined = session_prune(&f.cx).await.expect("declined");

        assert_eq!(declined.removed, []);
        let asked = f.asked();
        let [Question::Confirm { message, .. }] = asked.as_slice() else {
            panic!("one confirmation was asked: {asked:?}");
        };
        assert!(message.contains("3 sessions"), "{message}");
        assert!(message.contains(expected), "{message}");
        assert!(
            [with_file, empty, unavailable]
                .iter()
                .all(|id| f.exists(id))
        );
    }

    // A cancel ends the command and removes nothing.
    let cancelled =
        Fixture::new(Interaction::Terminal, Confirmations::Ask, Answer::Cancelled).await;
    let kept = cancelled
        .ended(
            SessionState::Idle,
            &["notes.md"],
            PlannedWorkspace::Generated,
        )
        .await;
    let error = session_prune(&cancelled.cx)
        .await
        .expect_err("cancelled")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::Interrupted);
    assert!(cancelled.exists(&kept));

    let yes = Fixture::new(Interaction::Terminal, Confirmations::Ask, Answer::Yes).await;
    let idle = yes
        .ended(
            SessionState::Idle,
            &["notes.md"],
            PlannedWorkspace::Generated,
        )
        .await;
    let done = session_prune(&yes.cx).await.expect("pruned");
    assert_eq!(done.removed.len(), 1);
    assert!(!yes.exists(&idle));
}

/// Sessions of one TUI run share a workspace, which is counted once, and not at all while a session
/// that keeps it is skipped.
#[tokio::test]
async fn prune_counts_a_shared_workspace_once() {
    let f = Fixture::new(Interaction::Terminal, Confirmations::Ask, Answer::No).await;
    let (mut run, launch) = f
        .start(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    fs::write(f.workspace(&launch).join("notes.md"), "work\n").expect("write a file");
    let sharing = f.share(&mut run, launch).await;
    run.update_session(&f.cx, &sharing, |record| record.resumable = true)
        .expect("updated");
    run.finish(&f.cx, INTERRUPTED).expect("finished");

    session_prune(&f.cx).await.expect("declined");
    let asked = f.asked();
    let [Question::Confirm { message, .. }] = asked.as_slice() else {
        panic!("one confirmation was asked: {asked:?}");
    };
    assert!(message.contains("2 sessions"), "{message}");
    assert!(message.contains("1 workspace with content"), "{message}");

    // A run that holds the sharing session keeps the workspace whatever the prune removes.
    let (mut holder, _) = f
        .start(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let LockAttempt::Acquired(lock) = Sessions::open(f.cx.dirs())
        .expect("open the sessions")
        .try_lock_session(&sharing)
        .expect("tried")
    else {
        panic!("the session is free");
    };
    holder
        .activate_session(&f.cx, &sharing, lock)
        .expect("activated");
    session_prune(&f.cx).await.expect("declined");
    let asked = f.asked();
    let Some(Question::Confirm { message, .. }) = asked.last() else {
        panic!("a confirmation was asked: {asked:?}");
    };
    assert!(message.contains("0 workspaces with content"), "{message}");
}

#[tokio::test]
async fn prune_skips_and_reports() {
    let f = Fixture::new(
        Interaction::NonInteractive,
        Confirmations::AssumeYes,
        Answer::No,
    )
    .await;
    let (_owning, owned) = f
        .start(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let protected = f.worktree_with_work().await;
    let forged = f.worktree_with_work().await;
    f.interrupt_removal(&forged, Force::Yes);
    let sessions = Sessions::open(f.cx.dirs()).expect("sessions");
    let LockAttempt::Acquired(lock) = sessions.try_lock_session(&forged).expect("lock") else {
        panic!("idle")
    };
    let mut record = sessions.read(&forged).expect("read").expect("record");
    record.state = SessionState::Idle;
    sessions.update(&lock, &record).expect("rewrite");
    drop(lock);
    assert!(matches!(
        remove_session_in(&f.cx, &forged, Force::No, f.temp.path()).await,
        Err(RemoveRefusal::Protected { .. })
    ));
    let removable = f
        .ended(SessionState::Idle, &[], PlannedWorkspace::Generated)
        .await;

    let document = session_prune(&f.cx).await.expect("exit code 0");

    let mut skipped: Vec<_> = document
        .skipped
        .iter()
        .map(|skip| (skip.session_id.to_string(), skip.reason))
        .collect();
    skipped.sort_by(|a, b| a.0.cmp(&b.0));
    let mut expected = vec![
        (owned.to_string(), IssueCode::SessionBusy),
        (protected.to_string(), IssueCode::WorkspaceProtected),
        (forged.to_string(), IssueCode::WorkspaceProtected),
    ];
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(skipped, expected);
    assert_eq!(
        document
            .removed
            .iter()
            .map(|removed| removed.session_id)
            .collect::<Vec<_>>(),
        [removable]
    );
    assert!(f.exists(&owned) && f.exists(&protected));
}

#[tokio::test]
async fn prune_finishes_removing() {
    let f = Fixture::new(
        Interaction::NonInteractive,
        Confirmations::AssumeYes,
        Answer::No,
    )
    .await;
    let unforced = f
        .ended(SessionState::Idle, &[], PlannedWorkspace::Generated)
        .await;
    f.interrupt_removal(&unforced, Force::No);
    // `session remove --force` stopped part way: its work no longer protects the worktree.
    let forced = f.worktree_with_work().await;
    f.interrupt_removal(&forced, Force::Yes);

    let document = session_prune(&f.cx).await.expect("pruned");

    let mut removed: Vec<_> = document
        .removed
        .iter()
        .map(|removed| removed.session_id.to_string())
        .collect();
    removed.sort();
    let mut expected = vec![unforced.to_string(), forced.to_string()];
    expected.sort();
    assert_eq!(removed, expected);
    assert_eq!(document.skipped, []);
    assert!(!f.exists(&unforced) && !f.exists(&forced));
}

#[tokio::test]
async fn failures_exit_one() {
    if skip_as_root() {
        return;
    }
    let f = Fixture::new(
        Interaction::NonInteractive,
        Confirmations::AssumeYes,
        Answer::No,
    )
    .await;
    let external = f.temp.path().join("elsewhere");
    fs::create_dir(&external).expect("create the directory");
    let external = fs::canonicalize(external).expect("canonical path");
    let kept = f
        .ended(
            SessionState::Idle,
            &[],
            PlannedWorkspace::External(external),
        )
        .await;
    let stuck = f
        .ended(
            SessionState::Idle,
            &["notes.md"],
            PlannedWorkspace::Generated,
        )
        .await;
    // The workspace cannot be moved out of its place.
    let parent = f.workspace(&stuck).parent().expect("a parent").to_owned();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o555)).expect("read-only");

    let result = session_prune(&f.cx).await;

    fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).expect("writable again");
    let error = result.expect_err("a removal failed").to_error_object();
    assert_eq!(error.code, ErrorCode::RemovalIncomplete);
    let details = error.details.expect("details");
    assert_eq!(details["removed"][0]["session_id"], kept.to_string());
    assert_eq!(details["skipped"], serde_json::json!([]));
    assert_eq!(details["failed"][0]["session_id"], stuck.to_string());
    assert_eq!(details["failed"][0]["code"], "removal_incomplete");
    assert!(
        details["failed"][0]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty())
    );
    assert_eq!(
        error.remediation[0].command.as_deref(),
        Some("pandra session prune")
    );
    assert!(
        error.message.contains(&stuck.to_string()),
        "{}",
        error.message
    );
    assert_eq!(
        Sessions::open(f.cx.dirs())
            .expect("open the sessions")
            .read(&stuck)
            .expect("a readable record")
            .map(|record| record.state),
        Some(SessionState::Removing)
    );
}

#[tokio::test]
async fn non_interactive_needs_yes() {
    let f = Fixture::new(Interaction::NonInteractive, Confirmations::Ask, Answer::Yes).await;
    let id = f
        .ended(SessionState::Idle, &[], PlannedWorkspace::Generated)
        .await;

    let error = session_prune(&f.cx)
        .await
        .expect_err("a confirmation is due")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::ConfirmationRequired);
    assert_eq!(
        error.remediation[0].command.as_deref(),
        Some("pandra session prune --yes")
    );
    assert!(f.exists(&id));
}

#[tokio::test]
async fn nothing_to_prune_asks_nothing() {
    let f = Fixture::new(Interaction::NonInteractive, Confirmations::Ask, Answer::Yes).await;
    let (_owning, owned) = f
        .start(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;

    let document = session_prune(&f.cx).await.expect("nothing to do");

    assert_eq!(document.removed, []);
    assert_eq!(document.skipped.len(), 1);
    assert_eq!(document.skipped[0].session_id, owned);
    assert_eq!(f.asked(), []);
}

#[tokio::test]
async fn system_prune_counts_what_sessions_would_remove() {
    let f = Fixture::new(
        Interaction::NonInteractive,
        Confirmations::AssumeYes,
        Answer::No,
    )
    .await;
    let (_owning, _owned) = f
        .start(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let removable = f
        .ended(SessionState::Idle, &[], PlannedWorkspace::Generated)
        .await;
    let fallback_root = TempDir::new();

    let document = system_prune_in(&f.cx, PruneRequest::default(), fallback_root.path())
        .await
        .expect("pruned");

    // The running session is skipped as `session prune` skips it.
    assert_eq!(
        document.sessions_kept,
        Some(SessionsKept {
            sessions: 1,
            remediation: vec![RemediationStep {
                command: Some("pandra system prune --sessions".to_owned()),
                needs_user: true,
                description: "remove it too".to_owned(),
            }],
        })
    );
    assert!(f.exists(&removable), "only --sessions removes it");
}

/// Two idle sessions of one TUI run share a worktree that holds work: `--sessions` removes the
/// first and keeps the last, whose removal would lose the work, and the count without it says
/// the same.
#[tokio::test]
async fn system_prune_counts_the_last_user_of_a_worktree_with_work_as_kept() {
    let f = Fixture::new(
        Interaction::NonInteractive,
        Confirmations::AssumeYes,
        Answer::No,
    )
    .await;
    let id = allocate_session_id().expect("an ID");
    let (mut run, launch) = f.start(id, f.worktree(&id)).await;
    fs::write(f.workspace(&launch).join("notes.md"), "work\n").expect("write a file");
    let sharing = f.share(&mut run, launch).await;
    for id in [launch, sharing] {
        run.update_session(&f.cx, &id, |record| record.resumable = true)
            .expect("updated");
    }
    run.finish(&f.cx, INTERRUPTED).expect("finished");
    let fallback_root = TempDir::new();

    let document = system_prune_in(&f.cx, PruneRequest::default(), fallback_root.path())
        .await
        .expect("pruned");
    assert_eq!(document.sessions_kept.map(|kept| kept.sessions), Some(1));

    system_prune_in(&f.cx, PruneRequest { sessions: true }, fallback_root.path())
        .await
        .expect("pruned with the sessions");
    let left: Vec<SessionId> = [launch, sharing]
        .into_iter()
        .filter(|id| f.exists(id))
        .collect();
    assert_eq!(left.len(), 1, "one of the two is kept: {left:?}");
}

#[tokio::test]
async fn system_prune_counts_nothing_while_a_session_record_cannot_be_used() {
    let f = Fixture::new(
        Interaction::NonInteractive,
        Confirmations::AssumeYes,
        Answer::No,
    )
    .await;
    f.ended(SessionState::Idle, &[], PlannedWorkspace::Generated)
        .await;
    let unreadable =
        f.cx.dirs()
            .data_dir()
            .join("sessions")
            .join(allocate_session_id().expect("an ID").to_string());
    fs::create_dir(&unreadable).expect("create a session directory");
    fs::write(unreadable.join("session.json"), "{").expect("plant a damaged record");
    let fallback_root = TempDir::new();

    let document = system_prune_in(&f.cx, PruneRequest::default(), fallback_root.path())
        .await
        .expect("pruned");

    assert_eq!(document.sessions_kept, None);
}

/// Takes the lock of a session when asked, as a run that resumes it while the person reads the
/// question, and answers yes.
#[derive(Debug)]
struct TakesASession {
    sessions: Sessions,
    id: SessionId,
    held: Mutex<Option<SessionLock>>,
}

impl Prompter for TakesASession {
    fn ask(&self, _question: &Question) -> Result<Answer, PromptError> {
        // A lock it cannot take leaves the session to the prune, which the row then sees removed.
        if let Ok(LockAttempt::Acquired(lock)) = self.sessions.try_lock_session(&self.id) {
            *self.held.lock().expect("not poisoned") = Some(lock);
        }
        Ok(Answer::Yes)
    }
}

/// A fixture and the context that prunes it.
type Setup = Pin<Box<dyn Future<Output = (Fixture, Context)>>>;

/// No session and no quest.
fn no_candidate() -> Setup {
    Box::pin(async {
        let f = Fixture::new(Interaction::Terminal, Confirmations::Ask, Answer::Yes).await;
        let cx = f.cx.clone();
        (f, cx)
    })
}

/// An idle session, and a no to the question.
fn a_declined_question() -> Setup {
    Box::pin(async {
        let f = Fixture::new(Interaction::Terminal, Confirmations::Ask, Answer::No).await;
        f.ended(SessionState::Idle, &[], PlannedWorkspace::Generated)
            .await;
        let cx = f.cx.clone();
        (f, cx)
    })
}

/// A quest that ended, with no session and no workspace of its own.
fn an_ended_quest() -> Setup {
    Box::pin(async {
        let f = Fixture::new(
            Interaction::NonInteractive,
            Confirmations::AssumeYes,
            Answer::No,
        )
        .await;
        let created = Sessions::open(f.cx.dirs())
            .expect("open the sessions")
            .create_quest(&quest_record(QuestId::from_random_bytes([3; 16])), "")
            .expect("the record");
        drop(created);
        let cx = f.cx.clone();
        (f, cx)
    })
}

/// Two idle sessions.
fn two_sessions() -> Setup {
    Box::pin(async {
        let f = Fixture::new(
            Interaction::NonInteractive,
            Confirmations::AssumeYes,
            Answer::No,
        )
        .await;
        for _ in 0..2 {
            f.ended(SessionState::Idle, &[], PlannedWorkspace::Generated)
                .await;
        }
        let cx = f.cx.clone();
        (f, cx)
    })
}

/// An idle session that a run takes while the question is open.
fn a_session_taken_meanwhile() -> Setup {
    Box::pin(async {
        let f = Fixture::new(Interaction::Terminal, Confirmations::Ask, Answer::No).await;
        let id = f
            .ended(SessionState::Idle, &[], PlannedWorkspace::Generated)
            .await;
        let cx = f.cx.clone().with_prompter(Arc::new(TakesASession {
            sessions: Sessions::open(f.cx.dirs()).expect("open the sessions"),
            id,
            held: Mutex::new(None),
        }));
        (f, cx)
    })
}

#[tokio::test]
async fn prune_says_what_it_asked() {
    let rows: [(&str, Setup, PruneAnswer, usize); 5] = [
        ("no candidate", no_candidate(), PruneAnswer::Nothing, 0),
        ("declined", a_declined_question(), PruneAnswer::Declined, 0),
        (
            "an ended quest alone",
            an_ended_quest(),
            PruneAnswer::Accepted { quests: 1 },
            0,
        ),
        (
            "two sessions",
            two_sessions(),
            PruneAnswer::Accepted { quests: 0 },
            2,
        ),
        (
            "a session taken meanwhile",
            a_session_taken_meanwhile(),
            PruneAnswer::Accepted { quests: 0 },
            0,
        ),
    ];
    for (row, setup, answer, removed) in rows {
        let (_fixture, cx) = setup.await;

        let outcome = session_prune_outcome(&cx).await.expect("pruned");

        assert_eq!(
            (outcome.answer, outcome.document.removed.len()),
            (answer, removed),
            "{row}"
        );
    }
}
