//! The quest's workspace: planned in the preflight, which creates nothing, then created once the
//! quest has its record, named by the quest's short ID as a session's generated workspace is by
//! its own, so every step works in it whatever carries out the first.

use std::path::{Path, PathBuf};

use pandra_git::WorktreeError;
use pandra_package::Escaped;
use pandra_protocol::{ErrorCode, QuestId, SessionId};
use pandra_state::{
    Force, Listed, QuestLock, QuestRecord, SessionRecord, Sessions, Store, WorkspaceKind,
    WorkspaceOwner, WorkspaceRecord, generated_workspace_dir,
};

use crate::error::{require_utf8, with_removal_step};
use crate::problems::Problems;
use crate::run::{Repeated, WorkspaceChoice, check_directory, check_worktree};
use crate::session::worktree::{owned_worktree, work_reasons};
use crate::store::lock_store;
use crate::{Context, OpError};

/// Plans the workspace `choice` asks for the quest `id`, without creating anything: the
/// canonical path of a directory of the user's, the quest's own generated workspace, or a
/// worktree of the repository that contains the current directory, on `pandra/<short quest ID>`.
/// `None` after adding why it cannot be planned to `problems`.
///
/// # Errors
///
/// `path_invalid` for a path that is not UTF-8, and the errors of `git` that no issue shows.
pub(super) fn plan(
    cx: &Context,
    id: &QuestId,
    choice: &WorkspaceChoice,
    problems: &mut Problems,
) -> Result<Option<WorkspaceRecord>, OpError> {
    let owner = WorkspaceOwner::Quest(*id);
    let (path, kind) = match choice {
        WorkspaceChoice::Directory(dir) => {
            // The quest's error leaves out every step that runs `pandra resume` (`without_runs`),
            // so the mode of the step to the session owning the directory needs no configuration.
            match check_directory(cx, dir, (Repeated::NONE, None), problems)? {
                Some(canonical) => (canonical, WorkspaceKind::External),
                None => return Ok(None),
            }
        }
        WorkspaceChoice::Generated => (
            generated_workspace_dir(cx.dirs().data_dir(), &owner),
            WorkspaceKind::Generated,
        ),
        WorkspaceChoice::Worktree => match check_worktree(cx, &owner, problems)? {
            Some((path, worktree)) => (path, WorkspaceKind::Worktree(worktree)),
            None => return Ok(None),
        },
        WorkspaceChoice::Quest(_) => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                "a quest works in a directory, a new workspace, or a worktree, not in another quest's workspace",
            ));
        }
    };
    Ok(Some(WorkspaceRecord {
        path: require_utf8(&path)?.to_owned(),
        kind,
    }))
}

/// Creates the workspace `record` plans for the quest `id`, whose record is written and locked
/// with `lock`, and returns its path with the lock; a directory of the user's is only named. On
/// failure the quest's record is removed with `lock`, so the quest fails as one with no ID: `Worktree::create` removes
/// what `git worktree add` left and never a branch it did not create, and a generated workspace
/// that exists already is not touched.
///
/// # Errors
///
/// `io_error` when the directory cannot be created, including when it exists, and for a
/// worktree when `git` is missing or fails, a branch that appeared since the plan included;
/// `record_invalid` for a worktree record that is not the quest's own.
pub(super) fn make(
    cx: &Context,
    id: &QuestId,
    record: &WorkspaceRecord,
    lock: QuestLock,
) -> Result<(PathBuf, QuestLock), OpError> {
    match create(cx, id, record) {
        Ok(path) => Ok((path, lock)),
        Err(error) => {
            // Best effort: the creation's error is the one to report.
            if let Ok(sessions) = cx.sessions() {
                let _ = sessions.remove_quest(lock);
            }
            Err(error)
        }
    }
}

/// Creates the workspace `record` plans for the quest `id`, and returns its path.
fn create(cx: &Context, id: &QuestId, record: &WorkspaceRecord) -> Result<PathBuf, OpError> {
    let owner = WorkspaceOwner::Quest(*id);
    match &record.kind {
        WorkspaceKind::External => Ok(PathBuf::from(&record.path)),
        WorkspaceKind::Generated => Ok(cx.sessions()?.create_generated(&owner)?),
        WorkspaceKind::Worktree(worktree) => {
            let worktree = owned_worktree(cx.dirs().data_dir(), &owner, worktree)?;
            worktree.create(cx.env_vars())?;
            Ok(worktree.path)
        }
    }
}

/// Why removing the worktree of the quest `record` would lose work, one sentence each, by Git's
/// rule as [`Worktree::work`](pandra_git::Worktree::work) finds it; empty for a workspace that is
/// not a worktree, which is removed whatever it holds or never removed.
///
/// # Errors
///
/// `record_invalid` for a worktree that is not the quest's own.
pub(crate) fn protection(cx: &Context, record: &QuestRecord) -> Result<Vec<String>, OpError> {
    let WorkspaceKind::Worktree(worktree) = &record.workspace.kind else {
        return Ok(Vec::new());
    };
    let owner = WorkspaceOwner::Quest(record.id);
    let worktree = owned_worktree(cx.dirs().data_dir(), &owner, worktree)?;
    Ok(work_reasons(&worktree, cx.env_vars()))
}

/// Why removing the quest's own sessions `own` would lose work: the [`protection`] of its
/// worktree, unless one of `users`, the sessions that work in it, is not among them and keeps it.
///
/// # Errors
///
/// `record_invalid` for a worktree that is not the quest's own.
pub(crate) fn protection_unless_shared(
    cx: &Context,
    record: &QuestRecord,
    users: &[SessionId],
    own: &[SessionId],
) -> Result<Vec<String>, OpError> {
    if users.iter().any(|user| !own.contains(user)) {
        return Ok(Vec::new());
    }
    protection(cx, record)
}

/// The sessions among `records` that work in the workspace of the quest `id`.
pub(crate) fn users_among(records: &[SessionRecord], id: &QuestId) -> Vec<SessionId> {
    let owner = WorkspaceOwner::Quest(*id);
    records
        .iter()
        .filter(|record| record.workspace_owner() == owner)
        .map(|record| record.id)
        .collect()
}

/// What [`remove`] did.
#[derive(Debug)]
pub(crate) enum QuestRemoved {
    /// The record is gone, and the workspace with it unless sessions still work in it.
    Removed {
        /// Whether the workspace went: one the quest created that no session works in.
        workspace_removed: bool,
        /// The sessions that keep the workspace, read under the same lock that decided it.
        kept_by: Vec<SessionId>,
    },
    /// The worktree holds work, so nothing was removed; the lock is given back, so the caller
    /// keeps the quest.
    Protected {
        /// The quest's lock.
        lock: QuestLock,
        /// Why, one sentence each.
        reasons: Vec<String>,
    },
}

/// Removes the ended quest `record`, whose `lock` the caller holds: its workspace when it is one
/// the quest created and no session works in it, then its record. Whether a session works in it
/// is read under the store-wide lock, which is held until the record is gone, so no session can
/// join the workspace meanwhile: a run in it reads the quest's record, and a TUI run joins it only
/// from a session that already works in it. A worktree that holds work keeps both unless `force`
/// is given; its location is recomputed from the quest's ID, never taken from the record.
///
/// # Errors
///
/// `record_invalid` when a session record cannot be read, since it may work in the workspace, or
/// for a worktree that is not the quest's own; `io_error` when the workspace or the record
/// cannot be removed, or `git` fails; the record stays until its workspace has gone.
pub(crate) async fn remove(
    cx: &Context,
    sessions: &Sessions,
    lock: QuestLock,
    record: &QuestRecord,
    force: Force,
) -> Result<QuestRemoved, OpError> {
    let store = Store::open(cx.dirs())?;
    let locks = store.lock_dir()?;
    let store_lock = lock_store(cx, &locks).await?;
    let owner = WorkspaceOwner::Quest(record.id);
    let kept_by = workspace_users(sessions, &record.id)?;
    let mut pending = None;
    let workspace_removed = match &record.workspace.kind {
        _ if !kept_by.is_empty() => false,
        WorkspaceKind::External => false,
        WorkspaceKind::Generated => {
            pending = sessions.take_workspace(&store_lock, &owner)?;
            true
        }
        WorkspaceKind::Worktree(worktree) => {
            let worktree = owned_worktree(cx.dirs().data_dir(), &owner, worktree)?;
            let removed = match force {
                Force::No => worktree.remove(cx.env_vars()),
                Force::Yes => worktree.remove_forced(cx.env_vars()),
            };
            match removed {
                Ok(()) => true,
                Err(WorktreeError::Protected(work)) => {
                    return Ok(QuestRemoved::Protected {
                        lock,
                        reasons: vec![work.to_string()],
                    });
                }
                // A branch that stays after the worktree went is `removal_incomplete`, and the
                // record stays for the next removal to finish it.
                Err(error) => return Err(error.into()),
            }
        }
    };
    if let Err(error) = sessions.remove_quest(lock) {
        let error = OpError::from(error);
        // The workspace went, so the error says the removal stopped part way.
        return Err(if workspace_removed {
            OpError::new(
                ErrorCode::RemovalIncomplete,
                format!(
                    "removing quest {} stopped part way: its workspace is gone and its record stays: {error}",
                    record.id
                ),
            )
        } else {
            error
        });
    }
    drop(store_lock);
    if let Some(pending) = pending {
        // Best effort: the directory is out of its place already, and what is left in tmp/
        // belongs to nothing.
        let _ = pending.finish();
    }
    Ok(QuestRemoved::Removed {
        workspace_removed,
        kept_by,
    })
}

/// Whether the workspace the quest `record` created is gone, and else the sessions that still work
/// in it, read together under the store-wide lock, for a quest whose own process removed it.
///
/// # Errors
///
/// `io_error` when the store lock cannot be taken, and `record_invalid` when a session record
/// cannot be read.
pub(crate) async fn left_behind(
    cx: &Context,
    sessions: &Sessions,
    record: &QuestRecord,
) -> Result<(bool, Vec<SessionId>), OpError> {
    if record.workspace.kind == WorkspaceKind::External {
        return Ok((false, Vec::new()));
    }
    let store = Store::open(cx.dirs())?;
    let locks = store.lock_dir()?;
    let _store_lock = lock_store(cx, &locks).await?;
    if !Path::new(&record.workspace.path).exists() {
        return Ok((true, Vec::new()));
    }
    Ok((false, workspace_users(sessions, &record.id)?))
}

/// The sessions that work in the workspace of the quest `id`.
///
/// # Errors
///
/// `record_invalid` when a session record cannot be read, since it may be one of them; for a
/// record of an older form, with the step that removes its session.
pub(crate) fn workspace_users(
    sessions: &Sessions,
    id: &QuestId,
) -> Result<Vec<SessionId>, OpError> {
    let owner = WorkspaceOwner::Quest(*id);
    let mut users = Vec::new();
    for listed in sessions.list()? {
        match listed {
            Listed::Record(record) if record.workspace_owner() == owner => users.push(record.id),
            Listed::Record(_) => {}
            Listed::Invalid {
                id: session,
                path,
                problem,
            } => {
                let error = OpError::new(
                    ErrorCode::RecordInvalid,
                    format!(
                        "{} cannot be read, so its session may work in the workspace of quest {id}",
                        Escaped(path.display())
                    ),
                );
                return Err(with_removal_step(error, &session, &problem));
            }
        }
    }
    Ok(users)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use pandra_state::testing::quest_record;
    use pandra_test_support::{GitFixture, TempDir, git_vars, hermetic_env};

    use super::*;
    use crate::testing::ContextBuilder;

    /// A context in the repository `app` under `temp`, with the test's own `PATH` for `git`.
    fn context(temp: &TempDir) -> Context {
        ContextBuilder::new(temp.path().join("app"))
            .vars(git_vars(&[]))
            .vars(hermetic_env(temp.path()))
            .build()
            .expect("HOME is set")
    }

    /// Writes the record of the quest `id` with `workspace`, and returns its lock.
    fn create_quest(cx: &Context, id: QuestId, workspace: &WorkspaceRecord) -> QuestLock {
        let record = QuestRecord {
            workspace: workspace.clone(),
            ..quest_record(id)
        };
        cx.sessions()
            .expect("open the sessions")
            .create_quest(&record, "")
            .expect("create the quest")
            .lock
    }

    #[test]
    fn a_generated_workspace_that_exists_is_left_as_it_is_and_the_record_removed() {
        let temp = TempDir::new();
        let cx = context(&temp);
        let id = QuestId::from_random_bytes([3; 16]);
        let path = generated_workspace_dir(cx.dirs().data_dir(), &WorkspaceOwner::Quest(id));
        let workspace = WorkspaceRecord {
            path: path.to_str().expect("UTF-8").to_owned(),
            kind: WorkspaceKind::Generated,
        };
        let lock = create_quest(&cx, id, &workspace);
        fs::create_dir(&path).expect("another's directory");
        fs::write(path.join("notes.md"), "Kept.\n").expect("a file");

        let error = make(&cx, &id, &workspace, lock).expect_err("it exists");

        assert_eq!(error.code(), ErrorCode::IoError, "{error}");
        assert_eq!(
            fs::read_to_string(path.join("notes.md")).expect("the file"),
            "Kept.\n"
        );
        let sessions = cx.sessions().expect("open the sessions");
        assert_eq!(sessions.read_quest(&id).expect("readable"), None);
    }

    #[test]
    fn a_branch_that_appeared_after_the_plan_is_left_as_it_is_and_the_record_removed() {
        let temp = TempDir::new();
        let repo = GitFixture::init(&temp.path().join("app"));
        repo.write("a.md", b"A.\n");
        repo.commit_all("first");
        repo.write("b.md", b"B.\n");
        repo.commit_all("second");
        let cx = context(&temp);
        let id = QuestId::from_random_bytes([3; 16]);
        let mut problems = Problems::default();
        let workspace = plan(&cx, &id, &WorkspaceChoice::Worktree, &mut problems)
            .expect("planned")
            .expect("a worktree");
        let lock = create_quest(&cx, id, &workspace);
        let branch = format!("pandra/{}", id.short());
        repo.git(&["branch", &branch, "HEAD~1"]);
        let first = repo.git(&["rev-parse", "HEAD~1"]);

        let error = make(&cx, &id, &workspace, lock).expect_err("the branch exists");

        assert_eq!(error.code(), ErrorCode::IoError, "{error}");
        assert_eq!(repo.git(&["rev-parse", &branch]), first);
        assert!(!Path::new(&workspace.path).exists(), "no worktree");
        let sessions = cx.sessions().expect("open the sessions");
        assert_eq!(sessions.read_quest(&id).expect("readable"), None);
    }
}
