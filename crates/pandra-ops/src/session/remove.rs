//! Removing a session: its workspace when Pandra made it, its harness home, its record, its
//! package when nothing else uses it, and the records of its runs that
//! no other session names.
//!
//! A record is input an agent can write, so removal takes no location from it: the workspace it
//! deletes is recomputed from the ID of the session that owns it, and an external workspace is
//! never touched. The session's lock comes first; with `force`, the run that holds it is asked to
//! stop through its control socket. Protection is checked before anything changes, so a refused removal leaves the
//! session as it was. The intent is recorded before the first resource goes, so an interrupted
//! removal leaves the session `removing`, which a later removal finishes. A worktree is removed
//! with `git` first, outside the store-wide lock, which guards nothing in the user's repository.
//! Under the store-wide lock the workspace and home are renamed away and the record is deleted,
//! which releases the package; their files are deleted after the lock is released. Agent
//! environments that no session uses stay until `pandra system prune`. Once the record is gone
//! the session is removed, so a package that cannot be released then is a warning: it stays in
//! the store.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pandra_backend::Leftover;
use pandra_fs::{Dirs, StoreLock};
use pandra_git::Worktree;
use pandra_protocol::{
    CommandLine, ErrorCode, Issue, IssueCode, QuestId, RunId, SessionId, SessionName, SessionState,
};
use pandra_state::{
    Force, HomeLock, Listed, LockAttempt, MayShare, PendingDelete, QuestLock, RemovalIntent,
    Resource, RunRecord, SOCKET_FALLBACK_ROOT, SessionError, SessionLock, SessionRecord,
    SessionScan, Sessions, Store, WorkspaceKind, is_socket_path, launch_dir,
};
use tokio::time;

use super::quest_id;
use super::resources::{Resources, take_session_resources};
use super::stop::stop_and_wait;
use super::unreadable::remove_unreadable;
use super::worktree::{owned_worktree, work_reasons};
use crate::context::failpoint::{self, Failpoint};
use crate::run::now;
use crate::store::{finish, lock_store, package_kept, package_users};
use crate::{Context, OpError, Remediation};

/// How long a forced removal waits for the run it asked to stop to release the session: the 15
/// seconds a run's cancellation may take (10 for the turn to end, 5 after SIGTERM), and 10 more.
pub(crate) const STOP_WAIT: Duration = Duration::from_secs(25);

/// How often a forced removal tries the session's lock while it waits.
pub(super) const STOP_POLL: Duration = Duration::from_millis(100);

/// A session that was removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    /// The session.
    pub session_id: SessionId,
    /// Its name, if it had one.
    pub name: Option<SessionName>,
    /// Whether its workspace went with it: a generated workspace does, even one an interrupted
    /// removal had deleted already; an external one never does.
    pub workspace_removed: bool,
    /// The quest whose step or check the session worked on, if any.
    pub quest_id: Option<QuestId>,
    /// The quest whose workspace the session worked in, if any.
    pub workspace_quest: Option<QuestId>,
    /// Whether the removal was forced, a forced intent it finished included.
    pub force: Force,
    /// What the removal could not finish although the session is gone: a `package_kept` warning
    /// when its package could not be released.
    pub warnings: Vec<Issue>,
}

/// Why a session was not removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveRefusal {
    /// Another process holds the session, such as the run that owns it; it was left as it was.
    Busy {
        /// The run its record names as its owner, when it names one.
        run: Option<RunId>,
    },
    /// Its workspace may hold work, so nothing was removed.
    Protected {
        /// Why, one sentence each.
        reasons: Vec<String>,
    },
    /// There is no such session.
    NotFound,
    /// Removing it failed; `removal_incomplete` when it failed after it changed something, which
    /// the same removal finishes.
    Failed(OpError),
    /// Its record is of an older form, and only `--force` removes the session or finishes its
    /// removal: `record_invalid` without `--force`, `removal_incomplete` for a forced removal that
    /// stopped part way.
    Unreadable(OpError),
}

/// Removes the session `id` (see the module documentation). An owned session is skipped unless
/// `force` is given, which first stops the run that owns it; `force` also skips the protection of
/// the workspace, and is recorded in the intent, so finishing an interrupted forced removal skips
/// it as well.
///
/// # Errors
///
/// A [`RemoveRefusal`]. A forced removal fails with `stop_timeout` when the run does not release
/// the session within 25 seconds of being asked to stop, or while its owner cannot be reached.
pub async fn remove_session(
    cx: &Context,
    id: &SessionId,
    force: Force,
) -> Result<Removed, RemoveRefusal> {
    remove_session_in(cx, id, force, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// Removes the session `id` as [`remove_session`] does, reaching the owners whose control sockets
/// fell back to a directory under `fallback_root`, as
/// [`RunOwner::start_in`](crate::run::RunOwner::start_in) puts them for tests.
///
/// # Errors
///
/// As for [`remove_session`].
pub async fn remove_session_in(
    cx: &Context,
    id: &SessionId,
    force: Force,
    fallback_root: &Path,
) -> Result<Removed, RemoveRefusal> {
    // Boxed, so the futures of the runs that remove their sessions stay small.
    Box::pin(remove_session_with(cx, id, force, fallback_root, None)).await
}

/// Removes the session `id` as [`remove_session`] does without `force`, while the caller holds
/// `held`, the lock of a quest whose decision the session follows: the protection check takes the
/// quest as one whose lock it got, since trying the lock again in this process would find it
/// busy.
///
/// # Errors
///
/// As for [`remove_session`].
pub(crate) async fn remove_session_holding(
    cx: &Context,
    id: &SessionId,
    held: &QuestLock,
) -> Result<Removed, RemoveRefusal> {
    remove_session_with(
        cx,
        id,
        Force::No,
        Path::new(SOCKET_FALLBACK_ROOT),
        Some(held),
    )
    .await
}

/// Whether `read` failed on a record that a forced removal removes.
fn removable(read: &Result<Option<SessionRecord>, SessionError>) -> bool {
    read.as_ref().is_err_and(removable_error)
}

/// Whether `error` is about a record that a forced removal removes.
fn removable_error(error: &SessionError) -> bool {
    matches!(error, SessionError::Invalid { problem, .. } if problem.is_removable())
}

/// Removes the session `id` as [`remove_session_in`] does, handing `held`, a quest lock the caller
/// holds, to the protection check.
async fn remove_session_with(
    cx: &Context,
    id: &SessionId,
    force: Force,
    fallback_root: &Path,
    held: Option<&QuestLock>,
) -> Result<Removed, RemoveRefusal> {
    let sessions = Sessions::open(cx.dirs()).map_err(failed)?;
    // A forced removal of a record that cannot be used creates a missing lock file, as a session
    // directory made by hand has none; a link or a file in the directory's place is there too.
    let lock = if force == Force::Yes && removable(&sessions.read(id)) {
        match sessions.lock_unusable_session(id).map_err(failed)? {
            LockAttempt::Acquired(lock) => lock,
            LockAttempt::Busy => return Err(RemoveRefusal::Busy { run: None }),
            LockAttempt::Gone => return Err(RemoveRefusal::NotFound),
        }
    } else {
        match lock_session(&sessions, id, force, fallback_root).await {
            Ok(Locked::Session(lock, _)) => lock,
            Ok(Locked::RemovedByItsRun(removed, _)) => return Ok(removed),
            // Without a lock file, a record that still cannot be used is not gone: only `--force`
            // removes it, and nothing is created without it.
            Err(RemoveRefusal::NotFound) => {
                let read = sessions.read(id);
                return Err(match read {
                    Err(error) if removable_error(&error) => {
                        RemoveRefusal::Unreadable(error.into())
                    }
                    _ => RemoveRefusal::NotFound,
                });
            }
            Err(refusal) => return Err(refusal),
        }
    };
    // Read under the session's lock, so only a session whose record still cannot be used now
    // takes the path that removes it by its ID. Only `session remove` calls this with `--force`.
    let read = sessions.read(id);
    if force == Force::Yes && removable(&read) {
        return Box::pin(remove_unreadable(cx, &sessions, lock)).await;
    }
    // Boxed, as each of the two removals would make every caller's future larger.
    Box::pin(remove_read(cx, &sessions, lock, read, force, held)).await
}

/// Removes the session whose `lock` the caller took, as [`remove_session_in`] does after the lock,
/// except that a record that cannot be used is refused, forced or not.
///
/// # Errors
///
/// A [`RemoveRefusal`]: `Busy` only for the last session of a VM disk whose home lock another
/// holder has.
pub(crate) async fn remove_locked(
    cx: &Context,
    sessions: &Sessions,
    lock: SessionLock,
    force: Force,
) -> Result<Removed, RemoveRefusal> {
    let read = sessions.read(lock.id());
    remove_read(cx, sessions, lock, read, force, None).await
}

/// Removes the session whose `lock` the caller took and whose record it `read` under that lock;
/// `held` is a quest lock the caller holds, which the protection check takes as got.
///
/// A session with a VM disk takes another order, so that a refusal for the disk changes nothing:
/// it checks every leftover run's record first, then decides under the store-wide lock, in the
/// hold that records its intent, whether a session that shares its home stays; when none does it
/// takes the home lock that guards the disk, refusing while another holder has it, and holds it
/// until the removal is done. Only then does it stop the leftover harnesses.
///
/// # Errors
///
/// A [`RemoveRefusal`]: `Unreadable` for a record that `--force` removes, and `Busy` for the last
/// session of a VM disk whose home lock another holder has.
async fn remove_read(
    cx: &Context,
    sessions: &Sessions,
    lock: SessionLock,
    read: Result<Option<SessionRecord>, SessionError>,
    force: Force,
    held: Option<&QuestLock>,
) -> Result<Removed, RemoveRefusal> {
    let session = *lock.id();
    let id = &session;
    let record = match read {
        Ok(Some(record)) => record,
        Ok(None) => return Err(RemoveRefusal::NotFound),
        Err(error) => {
            return Err(if removable_error(&error) {
                RemoveRefusal::Unreadable(error.into())
            } else {
                failed(error)
            });
        }
    };
    // A removal that started forced stays forced when a later one finishes it.
    let force = if forced_intent(&record) {
        Force::Yes
    } else {
        force
    };
    // Built before anything is recorded, so a record that is not the session's own refuses the
    // removal, forced or not, and leaves the session as it was.
    let worktree = record_worktree(cx, &record, &BTreeSet::new()).map_err(RemoveRefusal::Failed)?;
    if force == Force::No {
        let reasons = workspace_protection(cx, &record, held, &BTreeSet::new())
            .map_err(RemoveRefusal::Failed)?;
        if !reasons.is_empty() {
            return Err(RemoveRefusal::Protected { reasons });
        }
    }
    // Held until the removal is done, so no run takes the disk meanwhile.
    let (record, unchecked, _home) = if record.vm_disk().is_some() {
        Box::pin(begin_vm_removal(cx, sessions, &lock, record, force)).await?
    } else {
        // Its home goes with it, so a harness a dead owner left running there is stopped first.
        // When the last run's record cannot be read, only `--force` removes the home without
        // that check.
        let unchecked = match stop_leftover_harness(cx, &record).await {
            Ok(()) => None,
            Err(error) if force == Force::Yes => Some(unchecked(id, &error)),
            Err(error) => return Err(RemoveRefusal::Failed(error)),
        };
        // The check that read the record expired while the harness was stopped; a directory
        // swapped for a link meanwhile is refused before anything is written through it.
        sessions.check_session_dir(id).map_err(failed)?;
        let record = record_intent(cx, sessions, &lock, record, force).map_err(failed)?;
        failpoint::hit(cx, Failpoint::AfterRemovalIntent);
        (record, unchecked, None)
    };
    let (mut warnings, kept) = delete(cx, sessions, lock, &record, worktree)
        .await
        .map_err(|error| RemoveRefusal::Failed(incomplete(id, &error)))?;
    warnings.extend(unchecked);
    Ok(Removed {
        quest_id: quest_id(&record),
        session_id: record.id,
        name: record.name,
        workspace_removed: record.workspace.kind != WorkspaceKind::External && !kept,
        workspace_quest: record.workspace_quest,
        force,
        warnings,
    })
}

/// Records the intent to remove the session of `record`, which has a VM disk, as
/// [`remove_read`] says: pass 1 over its leftover runs, then in one hold of the store-wide lock
/// the decision on the disk's home lock, the directory's check, and the intent, then pass 2.
/// Returns the record with its intent, the `unchecked` warning of a forced removal or of a pass 2
/// that could not finish, and the home lock when the session may be the disk's last.
async fn begin_vm_removal(
    cx: &Context,
    sessions: &Sessions,
    lock: &SessionLock,
    record: SessionRecord,
    force: Force,
) -> Result<(SessionRecord, Option<Issue>, Option<HomeLock>), RemoveRefusal> {
    let id = record.id;
    let limit = cx.limits().leftovers_held;
    let checked = match check_leftovers(sessions, &record, limit) {
        Ok(()) => None,
        Err(error) if force == Force::Yes => Some(unchecked(&id, &error)),
        Err(error) => return Err(RemoveRefusal::Failed(error)),
    };
    let (record, home) = {
        let store = Store::open(cx.dirs()).map_err(failed)?;
        let locks = store.lock_dir().map_err(failed)?;
        let store_lock = lock_store(cx, &locks)
            .await
            .map_err(RemoveRefusal::Failed)?;
        let home = hold_vm_home(sessions, &store_lock, &record)?;
        sessions.check_session_dir(&id).map_err(failed)?;
        let record = record_intent(cx, sessions, lock, record, force).map_err(failed)?;
        (record, home)
    };
    failpoint::hit(cx, Failpoint::AfterRemovalIntent);
    // The intent is recorded, so pass 2 cannot refuse: an error ends the stops with the warning.
    let stopped = stop_leftovers(cx.dirs(), sessions, &record, (limit, LockErrors::Fail)).await;
    let unchecked = checked.or_else(|| stopped.err().map(|error| unchecked(&id, &error)));
    Ok((record, unchecked, home))
}

/// The home lock that guards the disk of the session of `record`, taken under the store-wide
/// lock: `None` when a session that shares its home and is not being removed stays and keeps the
/// disk, so the lock is not tried.
///
/// # Errors
///
/// `Busy` while another holder has the lock, and `Failed` when the records cannot be listed.
fn hold_vm_home(
    sessions: &Sessions,
    _store: &StoreLock<'_>,
    record: &SessionRecord,
) -> Result<Option<HomeLock>, RemoveRefusal> {
    let sharers = sessions.sharing(record, Resource::Home).map_err(failed)?;
    if sharers
        .iter()
        .any(|sharer| sharer.state != SessionState::Removing)
    {
        return Ok(None);
    }
    // The session may be the disk's last: a sharer being removed is going, and a record that
    // cannot be read may go too.
    match sessions.try_lock_home(record.home_id()).map_err(failed)? {
        Some(home) => Ok(Some(home)),
        None => Err(RemoveRefusal::Busy { run: None }),
    }
}

/// The warning that the removal of the session `id` did not check whether a harness still runs
/// in its home, because a leftover run's record could not be read.
fn unchecked(id: &SessionId, error: &OpError) -> Issue {
    Issue {
        code: IssueCode::RecordInvalid,
        message: format!(
            "session {id}: whether a harness still runs in its home was not checked: {error}"
        ),
        details: None,
    }
}

/// Why removing the workspace of the session of `record` would lose work, one sentence each;
/// empty when it may go. A worktree holds work by Git's rule, as
/// [`Worktree::work`](pandra_git::Worktree::work) finds it. A generated workspace that is not a
/// worktree is removed whatever it holds, an external one is never removed, and one that other
/// sessions share stays with them, so none of those is protected. A quest's worktree is protected
/// when the session is its last user but the quest's record: the record is gone, or the quest has
/// ended, so the sweep after the removal takes the record and the worktree. `held` is a quest lock
/// the caller holds: that quest has ended, as one whose lock is free has. The sessions `gone`
/// count as removed already, as for a prune that removes them first.
///
/// # Errors
///
/// `record_invalid` for a worktree that is not the session's or the quest's own.
pub(crate) fn workspace_protection(
    cx: &Context,
    record: &SessionRecord,
    held: Option<&QuestLock>,
    gone: &BTreeSet<SessionId>,
) -> Result<Vec<String>, OpError> {
    let worktree = match record.workspace_quest {
        Some(quest) => last_user_worktree(cx, record, &quest, held, gone)?,
        None => record_worktree(cx, record, gone)?,
    };
    Ok(worktree.map_or_else(Vec::new, |worktree| work_reasons(&worktree, cx.env_vars())))
}

/// The worktree of the session of `record`, when it has one that no other session but those
/// `gone` shares, nor may share as a record that cannot be read, and no quest's record keeps.
fn record_worktree(
    cx: &Context,
    record: &SessionRecord,
    gone: &BTreeSet<SessionId>,
) -> Result<Option<Worktree>, OpError> {
    let sessions = Sessions::open(cx.dirs())?;
    if quest_holds(&sessions, record) {
        return Ok(None);
    }
    unshared_worktree(cx, &sessions, record, gone)
}

/// The worktree of the session of `record` in the quest `quest`'s workspace, when the session is
/// its last user but the quest's record, which goes with the session: the record is gone, or the
/// quest has ended, as it has when `held` is its lock, which the caller holds.
fn last_user_worktree(
    cx: &Context,
    record: &SessionRecord,
    quest: &QuestId,
    held: Option<&QuestLock>,
    gone: &BTreeSet<SessionId>,
) -> Result<Option<Worktree>, OpError> {
    if !matches!(record.workspace.kind, WorkspaceKind::Worktree(_)) {
        return Ok(None);
    }
    let sessions = Sessions::open(cx.dirs())?;
    if held.is_some_and(|lock| lock.id() == quest) {
        return unshared_worktree(cx, &sessions, record, gone);
    }
    match sessions.try_lock_quest(quest)? {
        LockAttempt::Acquired(_) | LockAttempt::Gone => {
            unshared_worktree(cx, &sessions, record, gone)
        }
        // The quest runs, so its record stays after this removal.
        LockAttempt::Busy => Ok(None),
    }
}

/// The worktree of the session of `record`, when it has one that no other session but those
/// `gone` shares, nor may share as a record that cannot be read.
fn unshared_worktree(
    cx: &Context,
    sessions: &Sessions,
    record: &SessionRecord,
    gone: &BTreeSet<SessionId>,
) -> Result<Option<Worktree>, OpError> {
    let WorkspaceKind::Worktree(worktree) = &record.workspace.kind else {
        return Ok(None);
    };
    // A record that cannot be read may share it too.
    if sessions.may_share_once_gone(record, Resource::Workspace, gone)? != MayShare::Nobody {
        return Ok(None);
    }
    owned_worktree(cx.dirs().data_dir(), &record.workspace_owner(), worktree).map(Some)
}

/// Whether the record of the quest whose workspace the session of `record` works in still
/// exists, or cannot be read: the workspace then stays for the quest, which removes it with the
/// last of its users.
pub(super) fn quest_holds(sessions: &Sessions, record: &SessionRecord) -> bool {
    record
        .workspace_quest
        .is_some_and(|quest| !matches!(sessions.read_quest(&quest), Ok(None)))
}

/// Takes the workspace of the session of `record` out of its place under the store-wide `lock`,
/// and returns what deletes its files once the lock is released: `None` when nothing is to be
/// deleted, because the workspace is external, a worktree, which the removal took with `git`
/// before the lock, or an earlier removal took it. Its location is recomputed from the ID of the
/// session whose workspace it is, never read from the record.
///
/// # Errors
///
/// `io_error` when the workspace cannot be moved.
pub(crate) fn remove_workspace(
    cx: &Context,
    lock: &StoreLock<'_>,
    record: &SessionRecord,
) -> Result<Option<PendingDelete>, OpError> {
    match record.workspace.kind {
        WorkspaceKind::Generated => {
            Ok(Sessions::open(cx.dirs())?.take_workspace(lock, &record.workspace_owner())?)
        }
        WorkspaceKind::External | WorkspaceKind::Worktree(_) => Ok(None),
    }
}

/// Removes `worktree`, the one of the session of `record` when it has one, and its branch:
/// whatever it holds when the removal intent is forced, else only when it holds no work. A
/// worktree that an interrupted removal or creation left gone is finished.
///
/// # Errors
///
/// `workspace_protected` when the worktree holds work after all, and `io_error` when `git` is
/// missing or fails.
fn remove_worktree(
    cx: &Context,
    record: &SessionRecord,
    worktree: Option<Worktree>,
) -> Result<(), OpError> {
    let Some(worktree) = worktree else {
        return Ok(());
    };
    let removed = if forced_intent(record) {
        worktree.remove_forced(cx.env_vars())
    } else {
        worktree.remove(cx.env_vars())
    };
    Ok(removed?)
}

/// Whether `record` is a removal that started with `--force`, which a later removal finishes as
/// forced.
pub(crate) fn forced_intent(record: &SessionRecord) -> bool {
    record.state == SessionState::Removing
        && matches!(
            record.removal,
            Some(RemovalIntent {
                force: Force::Yes,
                ..
            })
        )
}

/// The session a removal locked, or the one the run it stopped removed itself.
pub(crate) enum Locked {
    /// The lock of the session, and the run that was stopped to take it, if one was.
    Session(SessionLock, Option<RunId>),
    /// The run that owned the session removed it as it ended, as a run removes a session it
    /// created that has no conversation; what it removed, from the record read before the stop and
    /// the workspace it left, and the run that was stopped.
    RemovedByItsRun(Removed, RunId),
}

/// Takes the lock of the session `id`: at once, or with `force` once the run that owns it has
/// stopped and released it, which is returned with the lock.
pub(crate) async fn lock_session(
    sessions: &Sessions,
    id: &SessionId,
    force: Force,
    fallback_root: &Path,
) -> Result<Locked, RemoveRefusal> {
    match sessions.try_lock_session(id).map_err(failed)? {
        LockAttempt::Acquired(lock) => return Ok(Locked::Session(lock, None)),
        LockAttempt::Gone => return Err(RemoveRefusal::NotFound),
        LockAttempt::Busy => {}
    }
    // Read without the lock, to name the run that holds it, and the name and workspace a removal
    // the run makes itself as it ends reports; a record that cannot be read names none. An
    // external workspace never goes.
    let record = sessions.read(id).ok().flatten();
    let owner = record.as_ref().and_then(|record| record.owner);
    let (run, quest_id, name, removable, workspace_quest) = match (force, owner, record) {
        (Force::Yes, Some(run), Some(record)) => (
            run,
            quest_id(&record),
            record.name,
            (record.workspace.kind != WorkspaceKind::External)
                .then(|| PathBuf::from(record.workspace.path)),
            record.workspace_quest,
        ),
        _ => return Err(RemoveRefusal::Busy { run: owner }),
    };
    let socket = owner_socket(sessions, &run, fallback_root).map_err(RemoveRefusal::Failed)?;
    match stop_and_wait(sessions, id, &run, &socket).await {
        Ok(lock) => Ok(Locked::Session(lock, Some(run))),
        // A workspace that other sessions share stays with them.
        Err(RemoveRefusal::NotFound) => Ok(Locked::RemovedByItsRun(
            Removed {
                session_id: *id,
                name,
                workspace_removed: removable.is_some_and(|path| !path.exists()),
                quest_id,
                workspace_quest,
                force,
                warnings: Vec::new(),
            },
            run,
        )),
        Err(refusal) => Err(refusal),
    }
}

/// The control socket of the owner of `run`, as the run's record names it.
///
/// # Errors
///
/// `run_not_found` when the run has no record, `path_invalid` when its record names no socket
/// where owners put theirs, and the errors of reading the record.
pub(crate) fn owner_socket(
    sessions: &Sessions,
    run: &RunId,
    fallback_root: &Path,
) -> Result<PathBuf, OpError> {
    let record = sessions.read_run(run)?.ok_or_else(|| {
        OpError::new(
            ErrorCode::RunNotFound,
            format!("run {run}, which owns the session, has no record"),
        )
    })?;
    // The record is input an agent can write, so only a path where owners put their sockets is
    // connected to.
    let socket = record
        .socket
        .as_deref()
        .map(Path::new)
        .filter(|socket| is_socket_path(sessions.data_dir(), fallback_root, socket))
        .ok_or_else(|| {
            OpError::new(
                ErrorCode::PathInvalid,
                format!("run {run} records no control socket where owners put theirs"),
            )
        })?;
    Ok(socket.to_path_buf())
}

/// Records in the session's record, under its `lock`, that it is being removed with `force`; an
/// intent already recorded keeps the time it started.
fn record_intent(
    cx: &Context,
    sessions: &Sessions,
    lock: &SessionLock,
    mut record: SessionRecord,
    force: Force,
) -> Result<SessionRecord, OpError> {
    let intent = RemovalIntent {
        started_at: record
            .removal
            .map_or_else(|| now(cx), |intent| intent.started_at),
        force,
    };
    if record.removal != Some(intent) {
        record.state = SessionState::Removing;
        record.removal = Some(intent);
        // Its lock was free, so whatever owner it names is gone.
        record.owner = None;
        sessions.update(lock, &record)?;
    }
    Ok(record)
}

/// Takes the session's resources away and deletes its record under the store-wide lock, then
/// deletes their files once the lock is released, and returns the warnings of a removal that
/// succeeded and whether the resources stayed for other sessions that share them.
async fn delete(
    cx: &Context,
    sessions: &Sessions,
    lock: SessionLock,
    record: &SessionRecord,
    worktree: Option<Worktree>,
) -> Result<(Vec<Issue>, bool), OpError> {
    let store = Store::open(cx.dirs())?;
    let locks = store.lock_dir()?;
    // A run may have created a session in the worktree since it was found unshared; under the
    // lock, once the record says `removing`, none can be created there any more.
    let worktree = if worktree.is_some() {
        let _store_lock = lock_store(cx, &locks).await?;
        record_worktree(cx, record, &BTreeSet::new())?
    } else {
        None
    };
    remove_worktree(cx, record, worktree)?;
    let store_lock = lock_store(cx, &locks).await?;
    let resources = take_session_resources(cx, &store_lock, record)?;
    let Resources {
        pending,
        workspace_kept: kept,
        warning,
    } = resources;
    let mut warnings: Vec<Issue> = warning.into_iter().collect();
    failpoint::hit(cx, Failpoint::AfterWorkspaceRemoved);
    // Again right before the record is deleted.
    sessions.check_session_dir(&record.id)?;
    let finished = sessions.finish_removal(&store_lock, lock, record, &store, &*package_users(cx));
    drop(store_lock);
    for taken in pending {
        // Best effort: the files are out of their place already, and what is left in tmp/ belongs
        // to nothing.
        let _ = taken.finish();
    }
    match finished?.release {
        Ok(pending) => finish(pending),
        Err(error) => warnings.push(package_kept(&record.agent.package_digest, error)),
    }
    Ok((warnings, kept))
}

/// The refusal for an error before anything was changed.
pub(super) fn failed(error: impl Into<OpError>) -> RemoveRefusal {
    RemoveRefusal::Failed(error.into())
}

/// The error of a removal of the session `id` that stopped with `error` after it changed
/// something; the same command finishes it.
fn incomplete(id: &SessionId, error: &OpError) -> OpError {
    OpError::new(
        ErrorCode::RemovalIncomplete,
        format!("removing session {id} stopped part way: {error}"),
    )
    .with_remediation(Remediation {
        command: CommandLine::new(["pandra", "session", "remove", id.to_string().as_str()]),
        needs_user: false,
        description: "finish removing the session".to_owned(),
    })
}

/// Stops the harness of the session's last run when it still runs: a Pandra that died left it,
/// and its home is about to be used again or removed. The home may be shared, so the last runs of
/// the sessions that share it are stopped too, but not those of a sharer whose lock another
/// process holds: its harness is that live run's own. A run whose harness was seen to exit left
/// nothing. Then removes each such run's private directory, which a run that ended removed
/// already and a crashed run left with its certificate bundle.
///
/// # Errors
///
/// `io_error` and `record_invalid` for the records.
pub(crate) async fn stop_leftover_harness(
    cx: &Context,
    record: &SessionRecord,
) -> Result<(), OpError> {
    let sessions = Sessions::open(cx.dirs())?;
    stop_leftovers(cx.dirs(), &sessions, record, (usize::MAX, LockErrors::Skip)).await
}

/// One pass's gather of the last runs whose harness may be left in the home of a session: the
/// session's own last run, then the last run of each session that shares its home and whose lock
/// is free, read from one scan of the session store in batches.
struct LastRuns<'a> {
    sessions: &'a Sessions,
    lock_errors: LockErrors,
    /// The session's own last run, until a batch gives it.
    own: Option<RunId>,
    id: SessionId,
    home: SessionId,
    scan: SessionScan<'a>,
    /// An error of a [`LockErrors::Fail`] gather met after a batch had runs, given by the next
    /// batch, so the runs gathered before it are still handled.
    failed: Option<SessionError>,
}

/// What the scan of a gather gave next.
enum Next {
    /// The last run of a sharer whose lock is free.
    Run(RunId),
    /// A record that gives no run.
    Nothing,
    /// The scan ended.
    End,
}

/// What a gather does with a sharer whose session lock cannot be tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockErrors {
    /// Leaves the sharer out, as a host session's removal and a resume always have.
    Skip,
    /// Fails the gather, as a VM removal's passes must, since the removal may take the disk.
    Fail,
}

impl<'a> LastRuns<'a> {
    fn new(
        sessions: &'a Sessions,
        record: &'a SessionRecord,
        lock_errors: LockErrors,
    ) -> Result<Self, SessionError> {
        Ok(Self {
            sessions,
            lock_errors,
            own: record.runs.last().map(|run| run.run_id),
            id: record.id,
            home: *record.home_id(),
            scan: sessions.scan()?,
            failed: None,
        })
    }

    /// The next at most `limit` runs, none twice, read on from where the last batch stopped; a
    /// `limit` of 0 counts as 1, so an empty batch means the scan ended. A record that cannot be
    /// read is skipped, and a sharer whose lock cannot be tried as `lock_errors` says. Under
    /// [`LockErrors::Fail`], an error after the batch has runs comes from the next call, so those
    /// runs are handled first; under [`LockErrors::Skip`] every error comes at once.
    fn batch(&mut self, limit: usize) -> Result<Vec<RunId>, SessionError> {
        if let Some(error) = self.failed.take() {
            return Err(error);
        }
        let limit = limit.max(1);
        let mut batch: Vec<RunId> = self.own.take().into_iter().collect();
        while batch.len() < limit {
            match self.next_run() {
                Ok(Next::Nothing) => {}
                Ok(Next::Run(run)) => {
                    if !batch.contains(&run) {
                        batch.push(run);
                    }
                }
                Ok(Next::End) => break,
                // Only a VM removal's passes, which fail on any error, handle what came first: a
                // host removal and a resume refuse before they stop anything, as they always have.
                Err(error) if batch.is_empty() || self.lock_errors == LockErrors::Skip => {
                    return Err(error);
                }
                Err(error) => {
                    self.failed = Some(error);
                    break;
                }
            }
        }
        Ok(batch)
    }

    /// The last run of the next record of the scan, when it shares the home and its lock is
    /// free.
    fn next_run(&mut self) -> Result<Next, SessionError> {
        let Some(listed) = self.scan.next() else {
            return Ok(Next::End);
        };
        let Listed::Record(sharer) = listed? else {
            return Ok(Next::Nothing);
        };
        // The home is named by the full ID.
        if sharer.id == self.id || *sharer.home_id() != self.home {
            return Ok(Next::Nothing);
        }
        let attempt = match self.sessions.try_lock_session(&sharer.id) {
            Ok(attempt) => attempt,
            Err(error) if self.lock_errors == LockErrors::Fail => return Err(error),
            Err(_) => return Ok(Next::Nothing),
        };
        Ok(match (attempt, sharer.runs.last()) {
            (LockAttempt::Acquired(_free), Some(last)) => Next::Run(last.run_id),
            _ => Next::Nothing,
        })
    }
}

/// Pass 1 of a VM removal: reads and checks the record of every run [`stop_leftovers`] would stop,
/// one at a time, in batches of at most `limit` runs; stops and deletes nothing.
///
/// # Errors
///
/// `io_error` and `record_invalid` for the records, at the first that cannot be read, and the error
/// of a sharer's session lock that cannot be tried.
fn check_leftovers(
    sessions: &Sessions,
    record: &SessionRecord,
    limit: usize,
) -> Result<(), OpError> {
    let mut runs = LastRuns::new(sessions, record, LockErrors::Fail)?;
    loop {
        let batch = runs.batch(limit)?;
        if batch.is_empty() {
            return Ok(());
        }
        for run in &batch {
            sessions.read_run(run)?;
        }
    }
}

/// Stops the harness each leftover run of the home of `record`'s session left, as
/// [`stop_leftover_harness`] says, gathering them in batches of at most `limit` runs and stopping
/// each batch before it gathers the next.
///
/// # Errors
///
/// `io_error` and `record_invalid` for the records, which end the stops, and with
/// [`LockErrors::Fail`] the error of a sharer's session lock that cannot be tried.
async fn stop_leftovers(
    dirs: &Dirs,
    sessions: &Sessions,
    record: &SessionRecord,
    (limit, lock_errors): (usize, LockErrors),
) -> Result<(), OpError> {
    let mut runs = LastRuns::new(sessions, record, lock_errors)?;
    loop {
        let batch = runs.batch(limit)?;
        if batch.is_empty() {
            return Ok(());
        }
        for run_id in &batch {
            if let Some(run) = sessions.read_run(run_id)? {
                stop_run_leftover(dirs, &run).await;
            }
        }
    }
}

/// Stops the harness that the run `run` left in the session `session` once the session's lock is
/// free, trying it every 100 ms for up to `wait`: a killed owner's descriptors close one by one,
/// so its lock may outlive its link by a moment. The run's record, which an agent can write, must
/// name `session`, so a link cannot aim the stop at another session's harness. A lock still busy
/// after `wait` is a live owner's, whose harness is its own.
pub async fn stop_reserved_leftover(
    dirs: &Dirs,
    session: &SessionId,
    run: &RunId,
    wait: Duration,
) -> Leftover {
    let Ok(sessions) = Sessions::open(dirs) else {
        return Leftover::Absent;
    };
    let deadline = time::Instant::now() + wait;
    let _lock = loop {
        match sessions.try_lock_session(session) {
            Ok(LockAttempt::Acquired(lock)) => break lock,
            Ok(LockAttempt::Busy) if time::Instant::now() < deadline => {
                time::sleep(STOP_POLL).await;
            }
            _ => return Leftover::Absent,
        }
    };
    match sessions.read_run(run) {
        Ok(Some(record))
            if record.active_session == Some(*session)
                || record.sessions_created.contains(session) =>
        {
            stop_run_leftover(dirs, &record).await
        }
        _ => Leftover::Absent,
    }
}

/// Stops the harness `run` left running when it has no exit code, as [`stop_leftover_harness`]
/// does for each run it gathers, and removes the run's launch directory.
pub(crate) async fn stop_run_leftover(dirs: &Dirs, run: &RunRecord) -> Leftover {
    let stopped = match (&run.launch, run.exit_code) {
        (Some(launch), None) => {
            pandra_backend::stop_leftover(
                launch.pid,
                &launch.started_at,
                crate::run::DriverLimits::PRODUCTION.term_grace,
            )
            .await
        }
        _ => Leftover::Absent,
    };
    // Best effort, as the run's own removal at its end.
    let _ = pandra_fs::remove_tree(&launch_dir(dirs.data_dir(), &run.id));
    stopped
}
