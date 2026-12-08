//! Sessions in Git worktrees through the public operations: the worktree a run works in, and
//! what removing the session does to the worktree, its branch, and the user's branches, with the
//! fake harness on `PATH` and a fixture repository as the current directory.

use std::fs;
use std::path::{Path, PathBuf};

use crate::common::runs::{self, RunFixture};
use pandra_ops::session::{
    RemoveSessionsRequest, ResumePrompt, ResumeRequest, SessionChoice, session_rm,
};
use pandra_ops::testing::begin_root;
use pandra_ops::{
    Context, Force, LockfileMode, OpError, RemoveOnExit, RunOutcome, RunRequest, WorkspaceChoice,
    build_project,
};
use pandra_ops::{NewSession, PlannedWorkspace, RunOwner, SessionPackage, allocate_session_id};
use pandra_protocol::{
    ErrorCode, Event, HarnessKind, Identity, InteractionMode, IssueCode, PermissionMode, SessionId,
    SessionRemoveDocument, SessionState,
};
use pandra_state::{
    AgentRef, SessionRecord, Store, WorkspaceKind, WorkspaceOwner, WorktreeRecord,
    generated_workspace_dir,
};
use pandra_test_support::{GitFixture, Scenario, Step, link_git};

/// A repository whose work tree is the project `reviewer` made by `pandra init`, committed on
/// `main` next to the user's branch `feature`, as the current directory of runs with the fake
/// harness on `PATH`.
struct Fixture {
    inner: RunFixture,
    repo: GitFixture,
    cx: Context,
}

impl Fixture {
    async fn new(scenario: &Scenario) -> Self {
        let inner = RunFixture::builder()
            .scenario(scenario)
            .vars(&[("GIT_CONFIG_NOSYSTEM", "1")])
            .build()
            .await;
        // The fake harness, and the host's `git` alone.
        link_git(&inner.bin());
        let repo = GitFixture::init(&inner.project());
        repo.commit_all("the agent");
        repo.git(&["branch", "feature"]);
        let cx = inner.context(&[]);
        Self { inner, repo, cx }
    }

    async fn run(&self, remove: RemoveOnExit) -> SessionId {
        let outcome = self.run_outcome(remove).await;
        self.inner.assert_ok(&outcome);
        outcome.result.session_id.expect("a session was created")
    }

    /// A headless run of the project in a worktree, as it ended.
    async fn run_outcome(&self, remove: RemoveOnExit) -> RunOutcome {
        self.inner
            .run_in(&self.cx, request(WorkspaceChoice::Worktree, remove))
            .await
    }

    async fn rm(&self, id: &SessionId, force: Force) -> Result<SessionRemoveDocument, OpError> {
        let request = RemoveSessionsRequest {
            sessions: vec![id.to_string()],
            force,
        };
        session_rm(&self.cx, request).await
    }

    fn workspace(&self, id: &SessionId) -> PathBuf {
        generated_workspace_dir(self.cx.dirs().data_dir(), &WorkspaceOwner::Session(*id))
    }

    fn record(&self, id: &SessionId) -> Option<SessionRecord> {
        self.inner.sessions().read(id).expect("a readable record")
    }

    /// The worktree's record that a session `id` started at the current `HEAD` has.
    fn worktree_record(&self, id: &SessionId) -> WorktreeRecord {
        let common_dir = fs::canonicalize(self.repo.path().join(".git")).expect("canonical path");
        WorktreeRecord {
            common_dir: common_dir.to_str().expect("UTF-8").to_owned(),
            branch: format!("pandra/{}", id.short()),
            start_commit: self.repo.git(&["rev-parse", "HEAD"]),
        }
    }

    /// The local branches of the repository, in name order.
    fn branches(&self) -> Vec<String> {
        self.repo
            .git(&["for-each-ref", "--format=%(refname:short)", "refs/heads/"])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn warnings(&self) -> Vec<IssueCode> {
        self.inner
            .warnings()
            .into_iter()
            .map(|issue| issue.code)
            .collect()
    }
}

/// A headless run of the project in `workspace`, with `remove`.
fn request(workspace: WorkspaceChoice, remove: RemoveOnExit) -> RunRequest {
    RunRequest {
        workspace,
        remove,
        ..runs::request()
    }
}

#[tokio::test]
async fn run_in_a_worktree() {
    let f = Fixture::new(&Scenario::answer("done")).await;

    let id = f.run(RemoveOnExit::Keep).await;

    let workspace = f.workspace(&id);
    let started = f
        .inner
        .recorded()
        .into_iter()
        .find_map(|event| match event {
            Event::Session { started, .. } => Some(started.workspace),
            _ => None,
        })
        .expect("a session event");
    assert_eq!(Path::new(&started), workspace);
    let conversation = f
        .inner
        .conversations()
        .into_iter()
        .next()
        .expect("a conversation");
    assert_eq!(
        conversation.cwd,
        fs::canonicalize(&workspace).expect("canonical path")
    );
    let record = f.record(&id).expect("a record");
    assert_eq!(
        record.workspace.kind,
        WorkspaceKind::Worktree(f.worktree_record(&id))
    );
    assert_eq!(
        GitFixture::open(&workspace).git(&["symbolic-ref", "--short", "HEAD"]),
        format!("pandra/{}", id.short()),
        "the workspace is a worktree on the session's branch"
    );
}

/// A run that ends before the harness created a conversation is removed without `--rm`, but
/// a worktree that may hold work keeps it, `unavailable`, with no warning: nobody asked for a
/// removal. The workspace it keeps is named, as any kept workspace with work is.
#[tokio::test]
async fn a_session_without_a_conversation_keeps_its_work_quietly() {
    let f = Fixture::new(&Scenario {
        version: "2.1.285 (Claude Code)".to_owned(),
        steps: vec![
            Step::WriteFile {
                path: "notes.md".to_owned(),
                contents: "findings".to_owned(),
            },
            Step::Exit(5),
        ],
    })
    .await;

    let outcome = f.run_outcome(RemoveOnExit::Keep).await;

    let id = outcome.result.session_id.expect("a session was created");
    let record = f.record(&id).expect("the session stays with its work");
    assert_eq!(record.state, SessionState::Unavailable);
    assert_eq!(outcome.workspace_notice, Some(f.workspace(&id)));
    assert!(
        !f.warnings().contains(&IssueCode::WorkspaceProtected),
        "{:?}",
        f.warnings()
    );
}

#[tokio::test]
async fn rm_keeps_work_and_force_removes_it() {
    let mut scenario = Scenario::answer("done");
    scenario.steps.insert(
        0,
        Step::WriteFile {
            path: "notes.md".to_owned(),
            contents: "findings".to_owned(),
        },
    );
    let f = Fixture::new(&scenario).await;

    let id = f.run(RemoveOnExit::Remove).await;

    assert!(
        f.warnings().contains(&IssueCode::WorkspaceProtected),
        "--rm keeps a worktree with an uncommitted file: {:?}",
        f.warnings()
    );
    // The agent commits what it wrote.
    let commit = GitFixture::open(&f.workspace(&id)).commit_all("findings");
    let error = f
        .rm(&id, Force::No)
        .await
        .expect_err("the removal is refused")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::WorkspaceProtected);
    let steps: Vec<(Option<&str>, bool)> = error
        .remediation
        .iter()
        .map(|step| (step.command.as_deref(), step.needs_user))
        .collect();
    let force = format!("pandra session remove --force {id}");
    assert_eq!(steps, [(Some(force.as_str()), true)], "--force removes it");
    assert!(error.message.contains(&commit), "{}", error.message);
    let record = f.record(&id).expect("the session stays");
    assert_eq!(record.state, SessionState::Idle);
    assert!(record.resumable, "the session can still be resumed");
    assert!(f.workspace(&id).exists(), "the worktree stays");
    assert!(
        f.branches().contains(&format!("pandra/{}", id.short())),
        "the branch stays: {:?}",
        f.branches()
    );

    f.rm(&id, Force::Yes).await.expect("removed");

    assert!(f.record(&id).is_none(), "the session is gone");
    assert!(!f.workspace(&id).exists(), "the worktree is gone");
    assert_eq!(f.branches(), ["feature", "main"]);
}

/// A worktree the agent left work in is named at the end of the run, also when `--rm` keeps it.
#[tokio::test]
async fn a_worktree_run_names_its_workspace() {
    let mut scenario = Scenario::answer("done");
    scenario.steps.insert(
        0,
        Step::WriteFile {
            path: "notes.md".to_owned(),
            contents: "findings".to_owned(),
        },
    );
    let f = Fixture::new(&scenario).await;
    let mut kept = Vec::new();
    for remove in [RemoveOnExit::Keep, RemoveOnExit::Remove] {
        let outcome = f.run_outcome(remove).await;

        assert_eq!(outcome.exit_code(), 0, "{remove:?}");
        let id = outcome.result.session_id.expect("a session");
        assert!(f.record(&id).is_some(), "{remove:?}: the session stays");
        assert_eq!(
            outcome.workspace_notice,
            Some(f.workspace(&id)),
            "{remove:?}"
        );
        kept.push(id);
    }
    // Only the run with `--rm` met the work and kept the session.
    assert_eq!(f.warnings(), [IssueCode::WorkspaceProtected]);

    // A run in the kept worktree is pointed at the session that owns it, in the run's mode.
    let id = kept[0];
    let workspace = f.workspace(&id);
    let mut run_request = request(
        WorkspaceChoice::Directory(workspace.join(".")),
        RemoveOnExit::Keep,
    );
    run_request.options.permission = Some(PermissionMode::ReadOnly);
    let outcome = f.inner.run_in(&f.cx, run_request).await;
    assert_eq!(outcome.exit_code(), 1);
    let error = f.inner.last_error();
    let canonical = fs::canonicalize(&workspace).expect("the worktree");
    assert_eq!(
        error.issues[0].message,
        format!(
            "the workspace {} belongs to session {}, which removes it with the session",
            canonical.display(),
            id.short()
        )
    );
    assert_eq!(
        error.remediation[0].command.as_deref(),
        Some(format!("pandra resume {id} --permission-mode read-only --prompt ...").as_str())
    );
    // A dry run's step plans the resume.
    let mut planned_request = request(
        WorkspaceChoice::Directory(workspace.join(".")),
        RemoveOnExit::Keep,
    );
    planned_request.options.permission = Some(PermissionMode::ReadOnly);
    let planned = pandra_ops::dry_run(&f.cx, planned_request)
        .await
        .expect("a plan");
    let owned = planned
        .problems
        .iter()
        .find(|problem| problem.issue.code == IssueCode::WorkspaceInsideDataDir)
        .expect("the workspace's problem");
    assert_eq!(
        owned.remediation[0].command.as_deref(),
        Some(
            format!("pandra resume {id} --dry-run --permission-mode read-only --prompt ...")
                .as_str()
        )
    );
    assert_eq!(
        owned.remediation[0].description,
        "dry-run the resume of the session that owns it"
    );
}

#[tokio::test]
async fn rm_removes_a_clean_worktree() {
    let f = Fixture::new(&Scenario::answer("done")).await;
    let before = f.repo.git(&["for-each-ref", "refs/heads/"]);
    let id = f.run(RemoveOnExit::Keep).await;

    f.rm(&id, Force::No).await.expect("removed");

    assert!(!f.workspace(&id).exists(), "the worktree is gone");
    assert_eq!(
        f.repo.git(&["for-each-ref", "refs/heads/"]),
        before,
        "the session's branch is gone and the user's are untouched"
    );
    let listed = f.repo.git(&["worktree", "list", "--porcelain"]);
    assert!(!listed.contains(&id.short()), "{listed}");
}

impl Fixture {
    /// Creates a session with `worktree` as its record, before any worktree exists, as a crash
    /// before the worktree's creation leaves it.
    async fn session_with(&self, id: SessionId, worktree: WorktreeRecord) {
        let owner =
            RunOwner::start_in(&self.cx, self.inner.temp.path()).expect("start owning runs");
        let mut run = begin_root(&self.cx, &owner, InteractionMode::Headless, None).expect("begin");
        let built = build_project(&self.cx, self.repo.path(), LockfileMode::Frozen)
            .await
            .expect("build");
        let staged = Store::open(self.cx.dirs())
            .expect("open the store")
            .stage(&built.package)
            .expect("stage");
        let new = NewSession {
            id,
            name: None,
            agent: AgentRef {
                identity: Identity::LocalPath(self.repo.path().to_str().expect("UTF-8").to_owned()),
                package_digest: *staged.digest(),
                approval: pandra_state::PackageApproval::default(),
            },
            target: None,
            harness: HarnessKind::ClaudeCode,
            instructions_mode: None,
            added_instructions: Vec::new(),
            workspace: PlannedWorkspace::Worktree {
                path: self.workspace(&id),
                worktree,
            },
            package: SessionPackage::Publish(staged),
            lineage: None,
            environment: None,
            shares_with: None,
            preload: None,
            vm: None,
        };
        run.create_session(&self.cx, new).await.expect("created");
        // Dropping the run leaves the records as they are.
        drop(run);
    }
}

#[tokio::test]
async fn record_without_a_worktree_is_removed() {
    let f = Fixture::new(&Scenario::answer("done")).await;
    let id = allocate_session_id().expect("an ID");
    f.session_with(id, f.worktree_record(&id)).await;

    f.rm(&id, Force::No).await.expect("removed");

    assert!(f.record(&id).is_none(), "the session is gone");
    assert!(!f.workspace(&id).exists(), "no directory is left");
    assert_eq!(f.branches(), ["feature", "main"]);
}

#[tokio::test]
async fn record_naming_another_branch_is_refused_even_forced() {
    let f = Fixture::new(&Scenario::answer("done")).await;
    let id = allocate_session_id().expect("an ID");
    let mut worktree = f.worktree_record(&id);
    worktree.branch = "main".to_owned();
    f.session_with(id, worktree).await;

    let error = f
        .rm(&id, Force::Yes)
        .await
        .expect_err("the removal is refused")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::RecordInvalid);
    assert!(
        error.message.contains(&format!(
            "session {id} records a worktree that is not its own"
        )),
        "{}",
        error.message
    );
    let record = f.record(&id).expect("the session stays");
    assert_ne!(record.state, SessionState::Removing);
    assert_eq!(f.branches(), ["feature", "main"]);
}

#[tokio::test]
async fn a_missing_worktree_suggests_removing_the_session() {
    let f = Fixture::new(&Scenario::answer("done")).await;
    let id = f.run(RemoveOnExit::Keep).await;
    fs::remove_dir_all(f.workspace(&id)).expect("delete the worktree directory");
    let outcome = f
        .inner
        .resume_in(
            &f.cx,
            ResumeRequest {
                session: SessionChoice::Named(id.to_string()),
                prompt: ResumePrompt::Text("Again.".to_owned()),
                output_schema: None,
                interaction: InteractionMode::Headless,
                options: pandra_ops::RunOptions::default(),
            },
        )
        .await;
    assert_eq!(outcome.exit_code(), 1);
    let error = f.inner.errors().into_iter().next().expect("an error");
    assert_eq!(error.code, ErrorCode::WorkspaceMissing);
    assert_eq!(
        error.remediation[0].command.as_deref().unwrap_or_default(),
        format!("pandra session remove {id}")
    );
}
