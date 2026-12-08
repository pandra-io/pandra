//! The Git worktree a session's or a quest's record names, rebuilt for creating, checking, and
//! removing it.

use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_git::{BRANCH_PREFIX, CommitId, Worktree};
use pandra_protocol::ErrorCode;
use pandra_state::{WorkspaceOwner, WorktreeRecord, generated_workspace_dir};

use crate::OpError;

/// The worktree `record` names for `owner`, a session or a quest, at the owner's own workspace
/// under `data_dir`. A record is input an agent can write, so its path is never used, and its
/// repository and branch must be ones that removal may touch: an absolute path, and the owner's
/// own `pandra/<short ID>`, the branch the worktree was created on.
///
/// # Errors
///
/// `record_invalid` when the repository is not an absolute path, the branch is another one, or
/// the start commit is not a full commit ID.
pub(crate) fn owned_worktree(
    data_dir: &Path,
    owner: &WorkspaceOwner,
    record: &WorktreeRecord,
) -> Result<Worktree, OpError> {
    let common_dir = PathBuf::from(&record.common_dir);
    let branch = format!("{BRANCH_PREFIX}{}", owner.short());
    match CommitId::try_new(&record.start_commit) {
        Ok(start) if common_dir.is_absolute() && record.branch == branch => Ok(Worktree {
            common_dir,
            path: generated_workspace_dir(data_dir, owner),
            branch,
            start,
        }),
        _ => Err(OpError::new(
            ErrorCode::RecordInvalid,
            format!(
                "{} records a worktree that is not its own: a repository that is not an absolute path, another branch than {branch}, or a start that is not a commit",
                owner_label(owner)
            ),
        )),
    }
}

/// How a message names `owner`.
fn owner_label(owner: &WorkspaceOwner) -> String {
    match owner {
        WorkspaceOwner::Session(id) => format!("session {id}"),
        WorkspaceOwner::Quest(id) => format!("quest {id}"),
    }
}

/// Why removing `worktree` would lose work, one sentence each; empty when it holds none.
pub(crate) fn work_reasons(worktree: &Worktree, env: &EnvVars) -> Vec<String> {
    worktree.work(env).iter().map(ToString::to_string).collect()
}
