//! The preflight's checks of where a run works: a generated directory, an existing one, a new Git
//! worktree, or the workspace a resumed session recorded.

use std::fs;
use std::path::{Path, PathBuf};

use pandra_config::Configuration;
use pandra_fs::error_chain;
use pandra_git::{LocalRepository, RepositoryRoot, Worktree, WorktreeError};
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{
    CommandLine, ErrorCode, Issue, IssueCode, PermissionMode, QuestId, SessionId, SessionState,
};
use pandra_state::{
    QuestRecord, SessionRecord, Sessions, WorkspaceError, WorkspaceKind, WorkspaceOwner,
    WorktreeRecord, external_workspace, generated_workspace_dir,
};
use serde_json::json;

use super::PlannedWorkspace;
use super::mode::resume_step_mode;
use super::plan::{PreflightMode, Repeated, lossy};
use super::{RunRequest, WorkspaceChoice};
use crate::error::require_utf8;
use crate::problems::{Problems, issue};
use crate::remedy::pandra_command;
use crate::session::{list_sessions, session_label, session_selector};
use crate::{Context, OpError, Remediation};

/// The workspace a session recorded, which a resume uses again.
pub(super) fn recorded_workspace(record: &SessionRecord) -> PlannedWorkspace {
    match &record.workspace.kind {
        WorkspaceKind::Generated => PlannedWorkspace::Generated,
        WorkspaceKind::External => {
            PlannedWorkspace::External(PathBuf::from(&record.workspace.path))
        }
        WorkspaceKind::Worktree(worktree) => PlannedWorkspace::Worktree {
            path: PathBuf::from(&record.workspace.path),
            worktree: worktree.clone(),
        },
    }
}

/// Checks the workspace the request names for the session `session`. `None` after reporting a
/// problem, and for a worktree in a dry run, which would have to run Git: the plan lists it as
/// checked when the run starts. A step that resumes the session owning the directory runs in
/// `permission`, or the mode `config` gives that session, and plans it in a dry run.
pub(crate) fn check_workspace(
    cx: &Context,
    request: &RunRequest,
    (session, permission, config): (&SessionId, Option<PermissionMode>, Option<&Configuration>),
    mode: PreflightMode,
    problems: &mut Problems,
) -> Result<Option<PlannedWorkspace>, OpError> {
    let dir = match &request.workspace {
        WorkspaceChoice::Generated => return Ok(Some(PlannedWorkspace::Generated)),
        WorkspaceChoice::Worktree if mode == PreflightMode::DryRun => {
            // Without a repository root, of any owner, no repository contains the directory,
            // which the run would refuse; the rest needs Git, which a dry run does not start.
            let dir = cx.current_dir();
            if RepositoryRoot::find(dir, cx.env_vars()).is_none() {
                problems.add(no_repository(dir), Vec::new());
            }
            return Ok(None);
        }
        WorkspaceChoice::Worktree => {
            let planned = check_worktree(cx, &WorkspaceOwner::Session(*session), problems)?;
            return Ok(
                planned.map(|(path, worktree)| PlannedWorkspace::Worktree { path, worktree })
            );
        }
        WorkspaceChoice::Quest(id) => return check_quest_workspace(cx, id).map(Some),
        WorkspaceChoice::Directory(dir) => dir,
    };
    Ok(
        check_directory(cx, dir, (Repeated { mode, permission }, config), problems)?
            .map(PlannedWorkspace::External),
    )
}

/// Checks the existing directory `dir`, relative to the current directory when it is, as
/// `--workspace DIR` names it: its canonical path, or `None` after reporting why it cannot be
/// used. A step that resumes the session owning it repeats what the [`Repeated`] of `step` gives
/// of the invocation, in the mode [`resume_step_mode`] picks for that session from the
/// configuration of `step`.
pub(crate) fn check_directory(
    cx: &Context,
    dir: &Path,
    step: (Repeated, Option<&Configuration>),
    problems: &mut Problems,
) -> Result<Option<PathBuf>, OpError> {
    match external_workspace(&cx.current_dir().join(dir), cx.dirs().data_dir()) {
        Ok(canonical) => Ok(Some(canonical)),
        Err(error) => {
            // Inside the data directory, the step is the pinned run in a new generated workspace,
            // after resuming the session whose workspace it is, if one owns it.
            // The rerun would name the same file.
            if matches!(error, WorkspaceError::NotDirectory { .. }) {
                problems.omit_rerun();
            }
            let (issue, steps) = workspace_problem(cx, &error, step)?;
            problems.add(issue, steps);
            Ok(None)
        }
    }
}

/// Checks that the quest `id` has a workspace a new session may work in. The quest created it
/// and holds its record, so a failure here fails the run.
fn check_quest_workspace(cx: &Context, id: &QuestId) -> Result<PlannedWorkspace, OpError> {
    let record = quest_workspace(&cx.sessions()?, id)?;
    // As a resume refuses a session's: the run would start in no directory.
    let path = Path::new(&record.workspace.path);
    if !fs::metadata(path).is_ok_and(|found| found.is_dir()) {
        return Err(OpError::new(
            ErrorCode::WorkspaceMissing,
            format!(
                "the workspace {} of quest {id} no longer exists",
                Escaped(path.display())
            ),
        )
        .with_details(json!({ "quest_id": id, "path": record.workspace.path })));
    }
    Ok(PlannedWorkspace::Quest(*id))
}

/// The record of the quest `id`, whose generated workspace or worktree a new session is to work
/// in, as [`WorkspaceChoice::Quest`] asks.
///
/// # Errors
///
/// `quest_id_not_found` when the quest's record is gone, `path_invalid` when the quest works in
/// a directory of the user's, which it did not create, and `io_error` and `record_invalid` for
/// the record.
pub(crate) fn quest_workspace(sessions: &Sessions, id: &QuestId) -> Result<QuestRecord, OpError> {
    let record = sessions.read_quest(id)?.ok_or_else(|| {
        OpError::new(
            ErrorCode::QuestIdNotFound,
            format!("quest {id} is gone, so a run cannot work in its workspace"),
        )
    })?;
    if record.workspace.kind == WorkspaceKind::External {
        return Err(OpError::new(
            ErrorCode::PathInvalid,
            format!(
                "quest {id} works in {}, a directory it did not create",
                Escaped(&record.workspace.path)
            ),
        ));
    }
    Ok(record)
}

/// The workspace the pinned rerun takes for `requested`, and the description of its step when it
/// replaces the one requested: a new generated workspace for one inside the data directory, and
/// for a `--worktree` that cannot be made, the current directory, the workspace a run takes
/// without options, unless the data directory holds it too. `None` keeps `requested`.
pub(super) fn pinned_workspace(
    cx: &Context,
    problems: &Problems,
    requested: &WorkspaceChoice,
) -> (WorkspaceChoice, Option<&'static str>) {
    if problems.has(IssueCode::WorkspaceInsideDataDir) {
        return (
            WorkspaceChoice::Generated,
            Some("run it in a new generated workspace instead"),
        );
    }
    if !problems.has(IssueCode::WorktreeUnavailable) {
        return (requested.clone(), None);
    }
    match external_workspace(cx.current_dir(), cx.dirs().data_dir()) {
        Err(WorkspaceError::InsideDataDir { .. }) => (
            WorkspaceChoice::Generated,
            Some("run it in a new generated workspace instead, without a worktree"),
        ),
        _ => (
            WorkspaceChoice::Directory(".".into()),
            Some("run it in the current directory instead, without a worktree"),
        ),
    }
}

/// The problem of `--worktree` in `dir` for the reason `why`.
fn worktree_unavailable(dir: &Path, why: &str) -> Issue {
    issue(
        IssueCode::WorktreeUnavailable,
        format!("--worktree needs {why}"),
        json!({ "path": lossy(dir) }),
    )
}

/// The problem of `--worktree` in `dir`, which no repository contains.
fn no_repository(dir: &Path) -> Issue {
    let why = format!(
        "a Git repository, and none contains {}",
        Escaped(dir.display())
    );
    worktree_unavailable(dir, &why)
}

/// Plans the worktree `--worktree` asks for, without creating anything: in the repository that
/// contains the current directory, on the branch `pandra/<short ID>` of `owner`, at its generated
/// workspace; its path and record, or `None` after reporting why there is none.
///
/// # Errors
///
/// `path_invalid` for a path that is not UTF-8, and the errors of `git` that no issue shows.
pub(crate) fn check_worktree(
    cx: &Context,
    owner: &WorkspaceOwner,
    problems: &mut Problems,
) -> Result<Option<(PathBuf, WorktreeRecord)>, OpError> {
    let dir = cx.current_dir();
    let Some(repository) = LocalRepository::discover(dir, cx.env_vars())? else {
        problems.add(no_repository(dir), Vec::new());
        return Ok(None);
    };
    let path = generated_workspace_dir(cx.dirs().data_dir(), owner);
    let error = match repository.plan_worktree(&owner.short(), &path) {
        Ok(worktree) => return Ok(Some((path, worktree_record(&worktree)?))),
        Err(error) => error,
    };
    let problem = worktree_issue(repository.work_dir(), &error).ok_or(error)?;
    problems.add(problem, Vec::new());
    Ok(None)
}

/// The record of the planned `worktree`.
///
/// # Errors
///
/// `path_invalid` when its repository's path is not UTF-8.
fn worktree_record(worktree: &Worktree) -> Result<WorktreeRecord, OpError> {
    Ok(WorktreeRecord {
        common_dir: require_utf8(&worktree.common_dir)?.to_owned(),
        branch: worktree.branch.clone(),
        start_commit: worktree.start.to_string(),
    })
}

/// The preflight's issue for `error`, planning a worktree in the repository at `work_dir`:
/// `worktree_unavailable` for a repository with no commit yet, `worktree_branch_exists` for a
/// branch that exists already; `None` for an error no issue shows.
fn worktree_issue(work_dir: &Path, error: &WorktreeError) -> Option<Issue> {
    match error {
        WorktreeError::NoCommit => Some(worktree_unavailable(
            work_dir,
            &format!(
                "a commit to start from, and the repository at {} has none yet",
                Escaped(work_dir.display())
            ),
        )),
        WorktreeError::BranchExists { branch } => Some(issue(
            IssueCode::WorktreeBranchExists,
            format!(
                "the branch {} that the worktree would start on exists already",
                Untrusted(branch)
            ),
            json!({ "branch": branch }),
        )),
        _ => None,
    }
}

/// The problem of a workspace `dir`, a canonical path, inside Pandra's data directory: a
/// session's generated workspace or kept worktree names the session that removes it with itself,
/// and resuming that session, in a mode its harness has, is the first step; any other directory
/// there is no place for an agent to work.
fn inside_data_dir(
    cx: &Context,
    dir: &Path,
    (repeated, config): (Repeated, Option<&Configuration>),
) -> (Issue, Vec<Remediation>) {
    // Without a listing, the directory is still no place to work.
    let listing = list_sessions(cx).map(|listing| listing.sessions);
    let owner = listing.iter().flatten().find(|record| {
        let path = Path::new(&record.workspace.path);
        record.workspace.kind != WorkspaceKind::External
            && dir.starts_with(fs::canonicalize(path).as_deref().unwrap_or(path))
    });
    let Some(owner) = owner else {
        return (
            issue(
                IssueCode::WorkspaceInsideDataDir,
                format!(
                    "the workspace {} is inside Pandra's data directory, where agents must not work",
                    Escaped(dir.display())
                ),
                json!({ "path": lossy(dir) }),
            ),
            Vec::new(),
        );
    };
    let label = session_label(owner);
    let (permission, needs_user) = resume_step_mode(cx, config, owner, repeated.permission);
    let repeated = Repeated {
        permission,
        ..repeated
    };
    (
        issue(
            IssueCode::WorkspaceInsideDataDir,
            format!(
                "the workspace {} belongs to session {label}, which removes it with the session",
                Escaped(dir.display())
            ),
            json!({ "path": lossy(dir), "session_id": owner.id }),
        ),
        // A session that cannot be resumed now gets no step that would fail.
        (owner.state == SessionState::Idle)
            .then(|| Remediation {
                command: pandra_command(
                    cx,
                    ["resume", session_selector(owner).as_str()]
                        .into_iter()
                        .chain(repeated.args())
                        .chain(["--prompt", "..."]),
                ),
                needs_user,
                description: repeated.describe(
                    "continue the session that owns it",
                    "dry-run the resume of the session that owns it",
                ),
            })
            .into_iter()
            .collect(),
    )
}

/// The issue and steps for an unusable workspace. A path that is not UTF-8, and a directory that
/// cannot be examined, fail the run outright instead.
fn workspace_problem(
    cx: &Context,
    error: &WorkspaceError,
    step: (Repeated, Option<&Configuration>),
) -> Result<(Issue, Vec<Remediation>), OpError> {
    let (code, text, dir, steps) = match error {
        WorkspaceError::NotFound { dir } => (
            IssueCode::WorkspaceNotFound,
            "does not exist",
            dir,
            vec![Remediation {
                command: CommandLine::new(["mkdir".to_owned(), "-p".to_owned(), lossy(dir)]),
                needs_user: false,
                description: "create the workspace directory".to_owned(),
            }],
        ),
        WorkspaceError::NotDirectory { dir } => (
            IssueCode::WorkspaceNotDirectory,
            "is not a directory",
            dir,
            Vec::new(),
        ),
        WorkspaceError::InsideDataDir { dir } => return Ok(inside_data_dir(cx, dir, step)),
        WorkspaceError::NotUtf8 { dir } => {
            return Err(OpError::new(
                ErrorCode::PathInvalid,
                format!("{}: {}", Escaped(dir.display()), error_chain(error)),
            ));
        }
        WorkspaceError::Io { path, .. } => {
            return Err(OpError::new(
                ErrorCode::IoError,
                format!("{}: {}", Escaped(path.display()), error_chain(error)),
            ));
        }
    };
    Ok((
        issue(
            code,
            format!("the workspace {} {text}", Escaped(dir.display())),
            json!({ "path": lossy(dir) }),
        ),
        steps,
    ))
}

/// The workspace of the session `record` still exists.
///
/// # Errors
///
/// `workspace_missing` when it does not.
pub(super) fn check_session_workspace(record: &SessionRecord) -> Result<(), OpError> {
    let path = Path::new(&record.workspace.path);
    if fs::metadata(path).is_ok_and(|found| found.is_dir()) {
        return Ok(());
    }
    Err(OpError::new(
        ErrorCode::WorkspaceMissing,
        format!(
            "the workspace {} of session {} no longer exists",
            Escaped(path.display()),
            record.id
        ),
    )
    .with_details(json!({ "session_id": record.id, "path": record.workspace.path }))
    .with_remediation(Remediation {
        command: if matches!(record.workspace.kind, WorkspaceKind::Worktree(_)) {
            CommandLine::new([
                "pandra".to_owned(),
                "session".to_owned(),
                "remove".to_owned(),
                record.id.to_string(),
            ])
        } else {
            CommandLine::new(["mkdir".to_owned(), "-p".to_owned(), lossy(path)])
        },
        // The directory was removed on purpose or by accident; only the person knows which.
        needs_user: true,
        description: if matches!(record.workspace.kind, WorkspaceKind::Worktree(_)) {
            "remove the session and start a new one"
        } else {
            "create the workspace directory again, empty, or start a new session"
        }
        .to_owned(),
    }))
}
