//! `pandra quest remove`: removes each quest with its sessions and the workspace it created.
//!
//! Every lock comes first, the quest's and those of every session that records it, so a quest is
//! refused before anything of it changes, also while a resume races the removal. The sessions go
//! newest first, each as `session remove` removes it, then the quest's record with its workspace,
//! whose users are read again under the store lock.
//!
//! A quest whose record cannot be used, unless a newer Pandra wrote it, is removed with `--force`
//! by its ID alone: its directory and its lock go, and its sessions and workspace stay for the
//! sessions' own removal.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use pandra_package::Escaped;
use pandra_protocol::{
    ErrorCode, Issue, IssueCode, QuestId, QuestRemoveDocument, RemovedQuest, SCHEMA_VERSION,
    SessionId,
};
use pandra_state::{
    Force, LockAttempt, QuestLock, QuestRecord, RecordProblem, SOCKET_FALLBACK_ROOT, SessionError,
    SessionLock, SessionRecord, Sessions,
};
use serde_json::json;

use super::quest::{
    QuestRemoved, left_behind, protection_unless_shared, remove_quest_workspace, users_among,
};
use super::quests::{Selected, select_target, stop_quest};
use crate::remedy::pandra_command;
use crate::session::{
    Locked, RemoveRefusal, count, list_sessions, lock_session, quest_id, remove_locked,
};
use crate::{Context, OpError, Remediation};

/// What `pandra quest remove` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestRemoveRequest {
    /// The quests, each a full ID or a unique prefix of at least four characters.
    pub quests: Vec<String>,
    /// Whether to stop a running quest and the runs that own its sessions, and to override
    /// worktree protection.
    pub force: Force,
}

/// Removes each quest `request` names, with its sessions and the workspace it created.
///
/// # Errors
///
/// As for [`quest_rm_in`].
pub async fn quest_rm(
    cx: &Context,
    request: QuestRemoveRequest,
) -> Result<QuestRemoveDocument, OpError> {
    quest_rm_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// Removes the quests as [`quest_rm`] does, reaching the owners whose control sockets fell back to
/// a directory under `fallback_root`.
///
/// # Errors
///
/// `quest_id_not_found` or `quest_ambiguous` for a QUEST that selects no one quest, before
/// anything is removed; `interrupted` when cancelled. When some
/// quest stays, the code of the first failure (`quest_busy`, `session_busy`,
/// `workspace_protected`, `record_invalid`, also for a full ID whose record cannot be used and
/// that `--force` does not remove, or `removal_incomplete` for a removal that stopped part way),
/// with one issue per quest that stays, `details.removed` with the quests removed, and the step of
/// `pandra quest remove --force` for those that `--force` would remove.
pub async fn quest_rm_in(
    cx: &Context,
    request: QuestRemoveRequest,
    fallback_root: &Path,
) -> Result<QuestRemoveDocument, OpError> {
    let sessions = cx.sessions()?;
    let mut selected = request
        .quests
        .iter()
        .map(|quest| select_target(&sessions, quest))
        .collect::<Result<Vec<_>, _>>()?;
    // Two arguments may name one quest, which is removed once.
    let mut seen = BTreeSet::new();
    selected.retain(|quest| seen.insert(quest.id()));
    let mut removed = Vec::new();
    let mut warnings = Vec::new();
    let mut failures = Vec::new();
    let mut seen = HashSet::new();
    for quest in selected {
        cx.cancel().check()?;
        let id = quest.id();
        let result = match quest {
            Selected::Record(record) => {
                remove_quest(cx, &sessions, &record, request.force, fallback_root).await
            }
            Selected::Unusable { id, path, problem } => {
                remove_unusable(
                    cx,
                    &sessions,
                    id,
                    path,
                    problem,
                    request.force,
                    fallback_root,
                )
                .await
            }
        };
        match result {
            Ok((quest, left)) => {
                removed.push(quest);
                warnings.extend(left);
            }
            Err(refusal) if refusal.error.code() == ErrorCode::Interrupted => {
                return Err(refusal.error);
            }
            // Each quest's refusal names the same unusable records; each is kept once, as it
            // arrives, so the failures hold every record once whatever the number of quests.
            Err(Refusal {
                error,
                force_removes,
            }) => {
                let error = error.retain_issues(|issue| seen.insert(issue.message.clone()));
                failures.push((
                    id,
                    Refusal {
                        error,
                        force_removes,
                    },
                ));
            }
        }
    }
    if failures.is_empty() {
        return Ok(QuestRemoveDocument {
            schema_version: SCHEMA_VERSION.to_owned(),
            removed,
            warnings,
        });
    }
    Err(not_removed(cx, &failures, warnings, &removed))
}

/// Why a quest stays: the error, and whether `--force` would remove it, which a session that
/// another process holds without a run, or an unreadable record, keeps it from.
#[derive(Debug)]
struct Refusal {
    error: OpError,
    force_removes: bool,
}

impl From<OpError> for Refusal {
    fn from(error: OpError) -> Self {
        Self {
            error,
            force_removes: false,
        }
    }
}

impl Refusal {
    /// A refusal that `--force` overrides.
    fn forced(error: OpError) -> Self {
        Self {
            error,
            force_removes: true,
        }
    }
}

/// The error of the quests in `failures`, which stay, after `removed` went.
fn not_removed(
    cx: &Context,
    failures: &[(QuestId, Refusal)],
    warnings: Vec<Issue>,
    removed: &[RemovedQuest],
) -> OpError {
    // One failure says why inline; several are named, each reason once as its issue, and a
    // failure with no issue keeps its reason after its name.
    let left: Vec<String> = failures
        .iter()
        .map(|(id, refusal)| {
            if failures.len() > 1 && issue_code(refusal.error.code()).is_some() {
                id.to_string()
            } else {
                format!("{id}: {}", refusal.error.message())
            }
        })
        .collect();
    let issues = failures
        .iter()
        .filter_map(|(id, refusal)| {
            Some(Issue {
                code: issue_code(refusal.error.code())?,
                message: format!("quest {id}: {}", refusal.error.message()),
                details: Some(json!({ "quest_id": id })),
            })
        })
        // What a refusal found about each record, such as every session record that cannot be
        // used, with its step.
        .chain(
            failures
                .iter()
                .flat_map(|(_, refusal)| refusal.error.issues().iter().cloned()),
        )
        .chain(warnings);
    let error = OpError::new(
        failures[0].1.error.code(),
        format!(
            "{} not removed: {}",
            count(failures.len(), "quest"),
            left.join(", ")
        ),
    )
    .with_issues(issues.collect::<Vec<_>>())
    .with_details(json!({ "removed": removed }));
    // `--force` gets past no unreadable session record, so the step that removes its session is
    // the one to give.
    let mut error = error;
    for (_, refusal) in failures {
        for step in refusal.error.remediation() {
            if refusal.error.code() == ErrorCode::RecordInvalid
                && !error.remediation().contains(step)
            {
                error = error.with_remediation(step.clone());
            }
        }
    }
    let forced: Vec<String> = failures
        .iter()
        .filter(|(_, refusal)| refusal.force_removes)
        .map(|(id, _)| id.to_string())
        .collect();
    if forced.is_empty() {
        return error;
    }
    error.with_remediation(Remediation {
        command: pandra_command(
            cx,
            ["quest", "remove", "--force"]
                .into_iter()
                .map(str::to_owned)
                .chain(forced),
        ),
        needs_user: true,
        description: "remove the quests anyway".to_owned(),
    })
}

/// The issue code of a quest that stays for `code`, when an issue code names the reason.
fn issue_code(code: ErrorCode) -> Option<IssueCode> {
    match code {
        ErrorCode::QuestBusy => Some(IssueCode::QuestBusy),
        ErrorCode::SessionBusy => Some(IssueCode::SessionBusy),
        ErrorCode::WorkspaceProtected => Some(IssueCode::WorkspaceProtected),
        ErrorCode::RecordInvalid => Some(IssueCode::RecordInvalid),
        ErrorCode::SessionNotFound => Some(IssueCode::SessionNotFound),
        _ => None,
    }
}

/// Removes the quest `record`: takes its lock and those of its sessions, checks its worktree, then
/// removes its sessions, newest first, its record, and its workspace when no other session works
/// in it; the quest removed, and the warnings of what stays: a workspace a session keeps, a
/// package a session's removal could not release.
async fn remove_quest(
    cx: &Context,
    sessions: &Sessions,
    record: &QuestRecord,
    force: Force,
    fallback_root: &Path,
) -> Result<(RemovedQuest, Vec<Issue>), Refusal> {
    let Some(quest_lock) = lock_quest(cx, sessions, record, force, fallback_root).await? else {
        return Ok(removed_by_its_process(cx, sessions, record).await);
    };
    remove_held(cx, sessions, quest_lock, record, force, fallback_root).await
}

/// Removes the quest `record` as [`remove_quest`] does, under its lock `quest_lock`, which the
/// caller took.
async fn remove_held(
    cx: &Context,
    sessions: &Sessions,
    quest_lock: QuestLock,
    record: &QuestRecord,
    force: Force,
    fallback_root: &Path,
) -> Result<(RemovedQuest, Vec<Issue>), Refusal> {
    let listing = readable_listing(cx)?;
    let mut own = quest_sessions(&listing, record.id);
    // Newest first, as the quest's `--rm` removes them.
    own.sort_by_key(|session| Reverse(session.created_at));
    let (locks, mut changed) = lock_sessions(sessions, &own, force, fallback_root).await?;
    if force == Force::No {
        let ids: Vec<SessionId> = own.iter().map(|session| session.id).collect();
        let users = users_among(&listing, &record.id);
        let reasons = protection_unless_shared(cx, record, &users, &ids)?;
        if !reasons.is_empty() {
            return Err(Refusal::forced(protected(record, &reasons)));
        }
    }
    // A failure after something was removed is for the same command to finish.
    let failed = |changed: bool, refusal: Refusal| {
        if changed {
            Refusal::from(incomplete(record, refusal.error))
        } else {
            refusal
        }
    };
    let mut warnings = Vec::new();
    for lock in locks {
        let id = *lock.id();
        match remove_locked(cx, sessions, lock, force).await {
            Ok(done) => warnings.extend(done.warnings),
            Err(refusal) => return Err(failed(changed, refusal_error(&id, refusal))),
        }
        changed = true;
    }
    match remove_quest_workspace(cx, sessions, quest_lock, record, force).await {
        Ok(QuestRemoved::Removed {
            workspace_removed,
            kept_by,
        }) => {
            warnings.extend((!kept_by.is_empty()).then(|| workspace_kept(record, &kept_by)));
            Ok((
                RemovedQuest {
                    workspace_removed,
                    ..removed_quest(record)
                },
                warnings,
            ))
        }
        Ok(QuestRemoved::Protected { reasons, .. }) => Err(failed(
            changed,
            Refusal::forced(protected(record, &reasons)),
        )),
        Err(error) => Err(failed(changed, error.into())),
    }
}

/// Removes the quest `id`, whose record at `path` cannot be used because of `problem`. Any record
/// but one that a newer Pandra wrote is removed, with `force`, by the quest's ID alone: its
/// directory, or the link or file in its place, and its lock, never its sessions or its workspace.
/// The quest's lock comes first, whatever the force, since without the record its process cannot
/// be asked to stop, and the record read under it decides: one readable by now is removed as a
/// readable quest. Only `force` creates a lock file that is missing, as a quest directory made by
/// hand has none; without it such a quest is refused with the step that removes it.
async fn remove_unusable(
    cx: &Context,
    sessions: &Sessions,
    id: QuestId,
    path: PathBuf,
    problem: RecordProblem,
    force: Force,
    fallback_root: &Path,
) -> Result<(RemovedQuest, Vec<Issue>), Refusal> {
    if !problem.is_removable() {
        return Err(OpError::from(SessionError::Invalid { path, problem }).into());
    }
    let gone = || {
        OpError::new(
            ErrorCode::QuestIdNotFound,
            format!("quest {id} was removed meanwhile"),
        )
    };
    let attempt = match force {
        Force::Yes => sessions.lock_unusable_quest(&id),
        Force::No => sessions.try_lock_quest(&id),
    };
    let quest_lock = match attempt.map_err(OpError::from)? {
        LockAttempt::Acquired(lock) => lock,
        LockAttempt::Busy => return Err(busy(id).into()),
        LockAttempt::Gone => {
            return Err(match sessions.read_quest(&id) {
                Err(SessionError::Invalid { path, problem }) if problem.is_removable() => {
                    Refusal::forced(SessionError::Invalid { path, problem }.into())
                }
                _ => gone().into(),
            });
        }
    };
    match sessions.read_quest(&id) {
        Ok(Some(record)) => {
            remove_held(cx, sessions, quest_lock, &record, force, fallback_root).await
        }
        Ok(None) => Err(gone().into()),
        Err(SessionError::Invalid { path, problem }) if problem.is_removable() => {
            if force == Force::No {
                return Err(Refusal::forced(
                    SessionError::Invalid { path, problem }.into(),
                ));
            }
            sessions.remove_quest(quest_lock).map_err(OpError::from)?;
            let removed = RemovedQuest {
                quest_id: id,
                name: None,
                workspace_removed: false,
            };
            Ok((removed, Vec::new()))
        }
        Err(error) => Err(OpError::from(error).into()),
    }
}

/// The `quest_busy` error of the quest `id`, whose record cannot be used, while another process
/// holds its lock.
fn busy(id: QuestId) -> OpError {
    OpError::new(
        ErrorCode::QuestBusy,
        "another process runs it, and without its record it cannot be asked to stop",
    )
    .with_details(json!({ "quest_id": id }))
}

/// Removes the quest `id`, whose record was of an older form when prune listed it, as
/// `quest remove --force` removes such a quest: under its lock, by its ID alone, and only when the
/// record read under the lock is still of an older form. It stops no member and removes no
/// session or workspace. `None` when the quest is gone, or its record reads or is damaged by now,
/// which prune leaves to its own rules.
///
/// # Errors
///
/// `quest_busy` while another process holds the quest's lock, and the error of a record or a
/// removal that fails.
pub(crate) fn prune_older_quest(
    sessions: &Sessions,
    id: QuestId,
) -> Result<Option<RemovedQuest>, OpError> {
    let lock = match sessions.try_lock_quest(&id)? {
        LockAttempt::Acquired(lock) => lock,
        LockAttempt::Busy => return Err(busy(id)),
        LockAttempt::Gone => return Ok(None),
    };
    match sessions.read_quest(&id) {
        Err(SessionError::Invalid { problem, .. }) if problem.is_older_form() => {
            sessions.remove_quest(lock)?;
            Ok(Some(RemovedQuest {
                quest_id: id,
                name: None,
                workspace_removed: false,
            }))
        }
        Ok(_) | Err(SessionError::Invalid { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The quest `record` that its own process removed as it ended, as a quest with `--rm` does,
/// leaving the workspace it created to the sessions that still work in it. The quest is removed
/// whatever this finds, so what cannot be read is a warning.
async fn removed_by_its_process(
    cx: &Context,
    sessions: &Sessions,
    record: &QuestRecord,
) -> (RemovedQuest, Vec<Issue>) {
    let mut removed = removed_quest(record);
    let warnings = match left_behind(cx, sessions, record).await {
        Ok((gone, kept_by)) => {
            removed.workspace_removed = gone;
            (!kept_by.is_empty())
                .then(|| workspace_kept(record, &kept_by))
                .into_iter()
                .collect()
        }
        // `workspace_kept` names sessions that keep the workspace; this names none.
        Err(error) => vec![Issue {
            code: IssueCode::RecordInvalid,
            message: format!(
                "quest {} is removed, and whether a session keeps its workspace {} cannot be read: {error}",
                record.id,
                Escaped(&record.workspace.path)
            ),
            details: Some(json!({ "quest_id": record.id, "path": record.workspace.path })),
        }],
    };
    (removed, warnings)
}

/// The removed quest `record`, its workspace not yet counted as removed.
fn removed_quest(record: &QuestRecord) -> RemovedQuest {
    RemovedQuest {
        quest_id: record.id,
        name: Some(record.name.to_string()),
        workspace_removed: false,
    }
}

/// The error of the quest `record` whose worktree holds work for `reasons`.
fn protected(record: &QuestRecord, reasons: &[String]) -> OpError {
    OpError::new(
        ErrorCode::WorkspaceProtected,
        format!(
            "its worktree {} holds work: {}",
            Escaped(&record.workspace.path),
            reasons.join("; ")
        ),
    )
}

/// The sessions of `listing` whose record carries the quest `id`.
pub(super) fn quest_sessions(listing: &[SessionRecord], id: QuestId) -> Vec<&SessionRecord> {
    listing
        .iter()
        .filter(|session| quest_id(session) == Some(id))
        .collect()
}

/// The session records, every one of them readable: one that cannot be read may be one of the
/// quest's or work in its workspace.
fn readable_listing(cx: &Context) -> Result<Vec<SessionRecord>, OpError> {
    let listing = list_sessions(cx)?;
    if listing.warnings.is_empty() {
        return Ok(listing.sessions);
    }
    // Each record's warning names its file and, for a record of an older form, the step that
    // removes its session.
    Err(OpError::new(
        ErrorCode::RecordInvalid,
        "a session record cannot be read, so it may be one of the quest's or work in its workspace",
    )
    .with_issues(listing.warnings))
}

/// The lock of the quest `record`: at once, or with `force` once the quest, asked to stop as
/// `quest stop` asks it, has ended; `None` when the stopped quest's own process removed it.
async fn lock_quest(
    cx: &Context,
    sessions: &Sessions,
    record: &QuestRecord,
    force: Force,
    fallback_root: &Path,
) -> Result<Option<QuestLock>, Refusal> {
    match sessions.try_lock_quest(&record.id).map_err(OpError::from)? {
        LockAttempt::Acquired(lock) => return Ok(Some(lock)),
        LockAttempt::Gone => {
            return Err(OpError::new(
                ErrorCode::QuestIdNotFound,
                format!("quest {} was removed meanwhile", record.id),
            )
            .into());
        }
        LockAttempt::Busy => {}
    }
    // A record that cannot be read refuses the quest before `--force` is offered or the quest is
    // stopped, as after the stop.
    readable_listing(cx)?;
    if force == Force::No {
        return Err(Refusal::forced(
            OpError::new(
                ErrorCode::QuestBusy,
                "it is running; `--force` stops it first",
            )
            .with_details(json!({ "quest_id": record.id })),
        ));
    }
    stop_quest(cx, sessions, record, fallback_root).await?;
    match sessions.try_lock_quest(&record.id).map_err(OpError::from)? {
        LockAttempt::Acquired(lock) => Ok(Some(lock)),
        LockAttempt::Gone => Ok(None),
        LockAttempt::Busy => Err(OpError::new(
            ErrorCode::QuestBusy,
            "it is still running after it was stopped",
        )
        .with_details(json!({ "quest_id": record.id }))
        .into()),
    }
}

/// The locks of `own`, the quest's sessions, and whether a session went meanwhile; with `force`,
/// a run that owns one is stopped first. A session its run removed as it ended needs no lock, and
/// a session gone meanwhile is skipped.
async fn lock_sessions(
    sessions: &Sessions,
    own: &[&SessionRecord],
    force: Force,
    fallback_root: &Path,
) -> Result<(Vec<SessionLock>, bool), Refusal> {
    let mut locks = Vec::new();
    let mut changed = false;
    for session in own {
        match lock_session(sessions, &session.id, force, fallback_root).await {
            Ok(Locked::Session(lock, _)) => locks.push(lock),
            Ok(Locked::RemovedByItsRun(..)) => changed = true,
            Err(RemoveRefusal::NotFound) => {}
            // The locks taken so far are dropped with `locks`.
            Err(refusal) => return Err(refusal_error(&session.id, refusal)),
        }
    }
    Ok((locks, changed))
}

/// Why the session `id` that `refusal` keeps keeps the quest; `--force` overrides a run that owns
/// it and a worktree's work, not another process that holds it without a run.
fn refusal_error(id: &SessionId, refusal: RemoveRefusal) -> Refusal {
    match refusal {
        RemoveRefusal::Busy { run: Some(run) } => Refusal::forced(OpError::new(
            ErrorCode::SessionBusy,
            format!("a run owns its session {id} ({run}); `--force` stops the run first"),
        )),
        RemoveRefusal::Busy { run: None } => OpError::new(
            ErrorCode::SessionBusy,
            format!("another process uses its session {id}"),
        )
        .into(),
        RemoveRefusal::Protected { reasons } => Refusal::forced(OpError::new(
            ErrorCode::WorkspaceProtected,
            format!(
                "the worktree of its session {id} holds work: {}",
                reasons.join("; ")
            ),
        )),
        RemoveRefusal::NotFound => OpError::new(
            ErrorCode::SessionNotFound,
            format!("its session {id} was removed meanwhile"),
        )
        .into(),
        RemoveRefusal::Failed(error) | RemoveRefusal::Unreadable(error) => error.into(),
    }
}

/// `error` of the removal of the quest `record` that stopped after it changed something, as
/// `removal_incomplete`; the same command finishes it, since the record stays until its workspace
/// has gone. An error that says so already stays as it is.
fn incomplete(record: &QuestRecord, error: OpError) -> OpError {
    if error.code() == ErrorCode::RemovalIncomplete {
        return error;
    }
    OpError::new(
        ErrorCode::RemovalIncomplete,
        format!("removing quest {} stopped part way: {error}", record.id),
    )
}

/// The warning that the workspace of the quest `record` stays for the sessions `kept_by`.
fn workspace_kept(record: &QuestRecord, kept_by: &[SessionId]) -> Issue {
    let names: Vec<String> = kept_by.iter().map(ToString::to_string).collect();
    Issue {
        code: IssueCode::WorkspaceKept,
        message: format!(
            "quest {} is removed, and its workspace {} stays for {} {}, which still work{} in it",
            record.id,
            Escaped(&record.workspace.path),
            if kept_by.len() == 1 {
                "session"
            } else {
                "sessions"
            },
            names.join(", "),
            if kept_by.len() == 1 { "s" } else { "" },
        ),
        details: Some(json!({
            "quest_id": record.id,
            "path": record.workspace.path,
            "session_ids": kept_by,
        })),
    }
}
