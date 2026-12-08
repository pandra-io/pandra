//! Removing a session whose record cannot be used, which `session remove --force` does for any
//! record but one that a newer Pandra wrote, and prune for a record of an older form.
//!
//! Pandra reads nothing of such a record but its version and ID, so it takes no location from it
//! and runs no `git`: under the store-wide lock it removes what the ID names, the generated
//! workspace by the short ID and the harness home by the full ID, each unless a session whose
//! record can be read uses it, then the session's directory and lock. The directory goes last, so
//! a removal that stops part way leaves the record that the same removal finds again.

use std::fs;
use std::io;
use std::path::Path;

use pandra_fs::StoreLock;
use pandra_package::ShownCommand;
use pandra_protocol::{CommandLine, ErrorCode, Issue, IssueCode, SessionId};
use pandra_state::{
    Environments, Force, PendingDelete, SessionError, SessionLock, Sessions, Store, WorkspaceOwner,
    generated_workspace_dir,
};
use serde_json::json;

use super::remove::{RemoveRefusal, Removed, failed};
use crate::store::lock_store;
use crate::{Context, OpError};

/// What a removal took out of its place, waiting to be deleted after the store-wide lock.
#[derive(Default)]
struct Taken {
    workspace: Option<PendingDelete>,
    home: Option<PendingDelete>,
    session: Option<PendingDelete>,
}

impl Taken {
    /// The resources taken, with their verb, as a removal that stopped names them; `None` when
    /// nothing was.
    fn removed(&self) -> Option<&'static str> {
        match (self.workspace.is_some(), self.home.is_some()) {
            (true, true) => Some("workspace and home were"),
            (true, false) => Some("workspace was"),
            (false, true) => Some("home was"),
            (false, false) => None,
        }
    }
}

/// What a removal by the ID alone does with a generated workspace that has a `.git` file, as a
/// worktree has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Worktree {
    /// It refuses the removal, since without the record the worktree's work cannot be checked.
    Refuse,
    /// It removes the workspace and warns that the worktree's branch may stay.
    Warn,
}

/// Removes the session whose `lock` the caller holds and whose record cannot be used (see the
/// module documentation).
///
/// # Errors
///
/// `Failed` for an error before anything was removed, and `Unreadable` with `removal_incomplete`
/// for one after the workspace or the home was, which names what was removed.
pub(super) async fn remove_unreadable(
    cx: &Context,
    sessions: &Sessions,
    lock: SessionLock,
) -> Result<Removed, RemoveRefusal> {
    remove_by_id(cx, sessions, lock, Worktree::Warn).await
}

/// Removes the session whose `lock` the caller holds, as prune does: only when its record, read
/// under the lock, is still of an older form, and never with a workspace that has a `.git` file.
/// `None` when the record reads by now, is gone, or is damaged, which prune leaves.
///
/// # Errors
///
/// As for [`remove_unreadable`], and `Protected` for a workspace that has a `.git` file.
pub(super) async fn prune_unreadable(
    cx: &Context,
    sessions: &Sessions,
    lock: SessionLock,
) -> Result<Option<Removed>, RemoveRefusal> {
    match sessions.read(lock.id()) {
        Err(SessionError::Invalid { problem, .. }) if problem.is_older_form() => {
            remove_by_id(cx, sessions, lock, Worktree::Refuse)
                .await
                .map(Some)
        }
        Ok(_) | Err(SessionError::Invalid { .. }) => Ok(None),
        Err(error) => Err(failed(error)),
    }
}

/// Removes the session whose `lock` the caller holds by its ID alone, doing `worktree` with a
/// workspace that has a `.git` file.
async fn remove_by_id(
    cx: &Context,
    sessions: &Sessions,
    lock: SessionLock,
    worktree: Worktree,
) -> Result<Removed, RemoveRefusal> {
    let id = *lock.id();
    let store = Store::open(cx.dirs()).map_err(failed)?;
    let environments = Environments::open(cx.dirs()).map_err(failed)?;
    let locks = store.lock_dir().map_err(failed)?;
    let store_lock = lock_store(cx, &locks)
        .await
        .map_err(RemoveRefusal::Failed)?;
    let mut taken = Taken::default();
    let result = take(
        cx,
        sessions,
        &environments,
        &store_lock,
        lock,
        worktree,
        &mut taken,
    );
    drop(store_lock);
    let worktree = taken
        .workspace
        .as_ref()
        .is_some_and(|workspace| matches!(has_git_file(workspace.dir()), Ok(true)));
    let workspace_removed = taken.workspace.is_some();
    let removed = taken.removed();
    for pending in [taken.workspace, taken.home, taken.session]
        .into_iter()
        .flatten()
    {
        // Best effort: the files are out of their place already, and what is left in tmp/
        // belongs to nothing.
        let _ = pending.finish();
    }
    if let Err(error) = result {
        return Err(match removed {
            None if error.code() == ErrorCode::WorkspaceProtected => RemoveRefusal::Protected {
                reasons: vec![error.message().to_owned()],
            },
            None => RemoveRefusal::Failed(error),
            // The workspace is gone now, so the retry cannot find its `.git` to warn again.
            Some(removed) => RemoveRefusal::Unreadable(
                OpError::new(
                    ErrorCode::RemovalIncomplete,
                    format!(
                        "removing session {id} stopped part way after its {removed} removed: {error}"
                    ),
                )
                .with_issues(worktree.then(|| branch_left(cx, &id))),
            ),
        });
    }
    Ok(Removed {
        session_id: id,
        name: None,
        workspace_removed,
        quest_id: None,
        workspace_quest: None,
        force: Force::Yes,
        warnings: worktree.then(|| branch_left(cx, &id)).into_iter().collect(),
    })
}

/// Takes, under the store-wide lock, the workspace and the home that `lock`'s session ID names
/// and that no readable session uses, then the session's directory, into `taken`. With
/// `Worktree::Refuse`, a workspace that has a `.git` file refuses it with `workspace_protected`
/// before anything is taken: the session's lock keeps its runs from writing the workspace
/// meanwhile.
fn take(
    cx: &Context,
    sessions: &Sessions,
    environments: &Environments,
    store_lock: &StoreLock<'_>,
    lock: SessionLock,
    worktree: Worktree,
    taken: &mut Taken,
) -> Result<(), OpError> {
    let id = *lock.id();
    // A link at `sessions/` is the store's problem: refused before the workspace or the home is
    // taken, rather than by `take_unreadable` after them.
    sessions.check_sessions_dir()?;
    let users = sessions.users_of_id(&id)?;
    if !users.workspace {
        let owner = WorkspaceOwner::Session(id);
        let data_dir = cx.dirs().data_dir();
        // A guest can write inside the workspace, so a link or a file in its place, or above
        // it, refuses the removal before anything changes.
        let workspace = generated_workspace_dir(data_dir, &owner);
        if pandra_fs::check_own_dir(data_dir, &workspace)? {
            if worktree == Worktree::Refuse {
                match has_git_file(&workspace) {
                    Ok(false) => {}
                    Ok(true) => {
                        return Err(OpError::new(
                            ErrorCode::WorkspaceProtected,
                            "its workspace has a .git file, as a worktree has, and without the record its work cannot be checked",
                        ));
                    }
                    Err(error) => {
                        return Err(OpError::new(
                            ErrorCode::WorkspaceProtected,
                            format!(
                                "its workspace cannot be checked for a .git file, as a worktree has: {error}"
                            ),
                        ));
                    }
                }
            }
            taken.workspace = sessions.take_workspace(store_lock, &owner)?;
        }
    }
    if !users.home {
        taken.home = environments.take_home(store_lock, &id)?;
    }
    taken.session = sessions.take_unreadable(store_lock, lock)?;
    Ok(())
}

/// Whether `dir`, a workspace that `check_own_dir` found a real directory, has a regular file
/// `.git` at its root, as a worktree has.
///
/// # Errors
///
/// The error of inspecting `.git`, other than its absence: a caller that would remove the
/// workspace keeps it then, since its work cannot be checked.
pub(super) fn has_git_file(dir: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(dir.join(".git")) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The warning that the branch of the session `id`'s worktree, and Git's entry for it, may stay
/// in its repository, with the step that drops the entry: Pandra adds its worktrees locked,
/// which `git worktree prune` skips. Only the user knows the repository, so the step names it
/// `REPOSITORY`.
fn branch_left(cx: &Context, id: &SessionId) -> Issue {
    let branch = format!("pandra/{}", id.short());
    let workspace = generated_workspace_dir(cx.dirs().data_dir(), &WorkspaceOwner::Session(*id));
    let workspace = workspace.to_string_lossy();
    let command = CommandLine::new([
        "git",
        "-C",
        "REPOSITORY",
        "worktree",
        "remove",
        "--force",
        "--force",
        &workspace,
    ]);
    Issue {
        code: IssueCode::RecordInvalid,
        message: format!(
            "session {id}: its record cannot be read, so if its workspace was a Git worktree, its branch {branch} and Git's entry for the worktree stay in the worktree's repository. To drop the entry, with REPOSITORY the repository the worktree was made from:\n  {}",
            ShownCommand(command.render())
        ),
        details: Some(json!({ "session_id": id, "branch": branch })),
    }
}
