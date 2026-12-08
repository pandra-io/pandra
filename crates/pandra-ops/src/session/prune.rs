//! `pandra session prune`: removes every idle, unavailable, and removing session after one
//! confirmation.
//!
//! Each removal goes through [`remove_session`], which checks the owner's lock and the workspace
//! protection again, so a session that changed after the question is skipped or reported like any
//! other. Prune never forces: it skips what a running process owns and what may hold work.
//!
//! A quest's sessions go with the quest's decision, made under its lock from the end of its
//! output: a quest that runs keeps them as `session_busy`, one that waits for the user keeps them
//! unreported, and one prune cannot tell keeps them with a `quest_kept` warning. Prune decides
//! before the question and again under the lock when it removes, holding one quest's lock at a
//! time, and reads every quest's output under one budget.

use std::collections::{BTreeMap, BTreeSet};

use pandra_package::ShownCommand;
use pandra_protocol::{
    CommandLine, ErrorCode, Issue, IssueCode, QuestId, RemovedSession, SCHEMA_VERSION, SessionId,
    SessionPruneDocument, SessionState, SkippedSession,
};
use pandra_state::{
    Force, ListedQuest, LockAttempt, QuestLock, SessionError, SessionRecord, Sessions,
    WorkspaceKind, WorkspaceOwner, generated_workspace_dir, has_content,
};
use serde_json::json;

use super::commands::swept_with;
use super::list::{RemovableSession, list_session_parts, removable_warnings};
use super::quest_id;
use super::remove::{
    RemoveRefusal, Removed, forced_intent, remove_session, remove_session_holding,
    workspace_protection,
};
use super::unreadable::prune_unreadable;
use crate::guild::remove::prune_older_quest;
use crate::guild::{
    Tail, Untold, kept_for_work, protection, sweep_held_quest, tail_waits, unlisted,
};
use crate::limits::exact_size;
use crate::remedy::pandra_command;
use crate::store::unusable_store_records;
use crate::{
    Answer, ConfirmDefault, Confirmations, Context, Interaction, OpError, Question, Remediation,
};

mod older;

use older::{
    busy_older_quest, older_candidates, older_content, older_quest_candidates, older_quest_kept,
    prunable,
};

/// Removes the idle, unavailable, and removing sessions after a confirmation (`--yes` answers it),
/// and skips and reports the ones a running process owns and the worktrees that may hold work.
/// With nothing to remove it asks nothing. Declining removes nothing.
///
/// # Errors
///
/// As [`session_prune_outcome`].
pub async fn session_prune(cx: &Context) -> Result<SessionPruneDocument, OpError> {
    Ok(session_prune_outcome(cx).await?.document)
}

/// What [`session_prune_outcome`] did: its document, and what became of its question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneOutcome {
    /// What `session prune` prints and its JSON holds.
    pub document: SessionPruneDocument,
    /// Whether the question was asked and how it was answered.
    pub answer: PruneAnswer,
}

/// What became of a prune's question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PruneAnswer {
    /// Nothing was to be removed, so nothing was asked.
    Nothing,
    /// The question was declined, and nothing was removed.
    Declined,
    /// The removals went ahead, answered yes or by `--yes`.
    Accepted {
        /// How many quest records the removals took, which the document does not list.
        quests: usize,
    },
}

/// [`session_prune`], with what became of its question and how many quests it removed.
///
/// # Errors
///
/// `confirmation_required` when a confirmation is due and nobody can be asked, before anything is
/// removed. `removal_incomplete` when a removal failed: the others are still attempted, and
/// `details.removed` and `details.skipped` say what happened to them.
pub async fn session_prune_outcome(cx: &Context) -> Result<PruneOutcome, OpError> {
    let candidates = prune_candidates(cx)?;
    let asked = !candidates.is_empty();
    if asked && !confirmed(cx, &candidates)? {
        return Ok(PruneOutcome {
            document: candidates.into_document(),
            answer: PruneAnswer::Declined,
        });
    }
    let removals = remove_candidates(cx, candidates).await;
    if let Some(error) = removals.error {
        return Err(error);
    }
    Ok(PruneOutcome {
        document: removals.document,
        answer: if asked {
            PruneAnswer::Accepted {
                quests: removals.quests,
            }
        } else {
            PruneAnswer::Nothing
        },
    })
}

/// Why a prune skipped a session, as `session prune` says it: `a running process owns it`, `its
/// workspace may hold work`, or the code for any other reason.
pub fn skipped_reason(code: IssueCode) -> String {
    match code {
        IssueCode::SessionBusy => "a running process owns it".to_owned(),
        IssueCode::WorkspaceProtected => "its workspace may hold work".to_owned(),
        code => serde_json::to_value(code)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default(),
    }
}

/// What `pandra session prune` would remove, and what it skips.
#[derive(Debug)]
pub(crate) struct PruneCandidates {
    /// The sessions to remove.
    pub(crate) sessions: Vec<SessionRecord>,
    /// The sessions whose records are of an older form to remove, by their IDs alone.
    pub(crate) older: Vec<SessionId>,
    /// The quests to remove: they have ended, no session records them, and a worktree of theirs
    /// that no session works in holds no work.
    pub(crate) quests: Vec<QuestId>,
    /// The quests whose records are of an older form to remove, by their IDs alone.
    pub(crate) older_quests: Vec<QuestId>,
    /// How many of their workspaces hold files that go with them.
    pub(crate) with_content: usize,
    skipped: Vec<SkippedSession>,
    warnings: Vec<Issue>,
    /// The sessions whose records are damaged or of an older form, whose warnings, the last with
    /// the step that removes them all, are in `warnings` from `removable_at` on.
    removable: Vec<RemovableSession>,
    removable_at: usize,
    /// The `details.record` of each store record this Pandra cannot use, whose one warning is
    /// among `warnings`, so that the removals' `package_kept` warnings for it are left out.
    store_records: Vec<serde_json::Value>,
    /// What the checks under the quests' locks after the question may read of the ends of the
    /// quests' outputs: what is left of the prune's budget, with what was set aside for them.
    tail_budget: u64,
    /// Whether the quests whose last session goes are removed too: not when a quest's record
    /// cannot be read, as no quest is removed then.
    sweep: bool,
    /// Whether every session record could be used or is of an older form, so that the counts are
    /// known.
    pub(crate) known: bool,
}

impl PruneCandidates {
    /// Whether there is nothing to remove.
    pub(crate) fn is_empty(&self) -> bool {
        self.session_count() == 0 && self.quest_count() == 0
    }

    /// How many sessions go.
    pub(crate) fn session_count(&self) -> usize {
        self.sessions.len() + self.older.len()
    }

    /// How many quests go.
    fn quest_count(&self) -> usize {
        self.quests.len() + self.older_quests.len()
    }

    /// What goes, as the question says it: `2 sessions and 1 quest`, without a part whose count
    /// is 0, or `0 sessions`.
    pub(crate) fn what_goes(&self) -> String {
        let sessions = (self.session_count() > 0 || self.quest_count() == 0)
            .then(|| count(self.session_count(), "session"));
        let quests = (self.quest_count() > 0).then(|| count(self.quest_count(), "quest"));
        sessions
            .into_iter()
            .chain(quests)
            .collect::<Vec<_>>()
            .join(" and ")
    }

    /// The document of a prune that removed nothing.
    pub(crate) fn into_document(self) -> SessionPruneDocument {
        SessionPruneDocument {
            schema_version: SCHEMA_VERSION.to_owned(),
            removed: Vec::new(),
            skipped: self.skipped,
            warnings: self.warnings,
        }
    }
}

/// Lists the idle, unavailable, and removing sessions, and skips the ones a running process owns
/// and the worktrees that may hold work, with the warnings of the store records this Pandra cannot
/// use. Nothing is changed.
///
/// # Errors
///
/// The errors of listing the sessions.
pub(crate) fn prune_candidates(cx: &Context) -> Result<PruneCandidates, OpError> {
    let listing = list_session_parts(cx)?;
    let store = cx.sessions()?;
    let mut budget = cx.limits().prune_tail_bytes;
    let listed = store.list_quests()?;
    let (states, reserved) = quest_states(cx, &store, &listing.sessions, &listed, &mut budget);
    let tail_budget = budget + reserved;
    let (listed, unlisted) = match prunable(cx, listed) {
        Ok(listed) => (listed, None),
        Err(issue) => (Vec::new(), Some(issue)),
    };
    let (older_quests, older_kept) = older_quest_candidates(cx, &store, &listed);
    let (quests, kept_quests) = quest_candidates(cx, &listing.sessions, listed, &states);
    // The generated workspaces that readable sessions use, by the short ID that names them.
    let used: BTreeSet<String> = listing
        .sessions
        .iter()
        .filter(|record| record.workspace.kind != WorkspaceKind::External)
        .map(|record| record.workspace_owner().short())
        .collect();
    let mut older_workspaces = BTreeSet::new();
    let mut older_skipped = Vec::new();
    let older = older_candidates(
        cx,
        &store,
        &listing.removable,
        &mut older_workspaces,
        &mut older_skipped,
    );
    let Split {
        sessions,
        mut skipped,
        mut kept,
    } = split(cx, listing.sessions, &states, &older);
    skipped.extend(older_skipped);
    kept.extend(older_workspaces);
    let data = cx.dirs().data_dir();
    let older_content = older_content(cx, &older, &used, &kept);
    // A workspace that sessions share is counted once, and one a skipped session keeps not at all.
    let mut with_content: BTreeSet<String> = sessions
        .iter()
        .filter(|record| {
            record.workspace.kind == WorkspaceKind::Generated
                && !kept.contains(&record.workspace_owner().short())
                && has_content(&generated_workspace_dir(data, &record.workspace_owner()))
                    .unwrap_or(false)
        })
        .map(|record| record.workspace_owner().short())
        .collect();
    with_content.extend(older_content);
    with_content.extend(
        quests
            .iter()
            .filter(|quest| quest.with_content)
            .map(|quest| quest.id.short())
            .filter(|short| !kept.contains(short)),
    );
    let known =
        listing.warnings.is_empty() && listing.removable.iter().all(|session| session.older_form);
    let mut warnings = listing.warnings;
    let removable_at = warnings.len();
    warnings.extend(removable_warnings(cx, listing.removable.iter()));
    warnings.extend(states.into_values().filter_map(|state| match state {
        QuestState::Untold(issue) => Some(issue),
        _ => None,
    }));
    warnings.extend(kept_quests);
    warnings.extend(older_kept);
    let sweep = unlisted.is_none();
    warnings.extend(unlisted);
    // One warning per store record, rather than one per package a removal cannot release.
    let store_records = unusable_store_records(cx)?;
    let records = store_records
        .iter()
        .filter_map(|warning| warning.details.as_ref()?.get("record").cloned())
        .collect();
    warnings.extend(store_records);
    Ok(PruneCandidates {
        sessions,
        older,
        older_quests,
        quests: quests.into_iter().map(|quest| quest.id).collect(),
        with_content: with_content.len(),
        skipped,
        warnings,
        removable: listing.removable,
        removable_at,
        store_records: records,
        tail_budget,
        sweep,
        known,
    })
}

/// The readable sessions split into those prune removes and those it skips or leaves out.
struct Split {
    /// The sessions to remove, in the order the removals take them.
    sessions: Vec<SessionRecord>,
    /// The sessions skipped and reported.
    skipped: Vec<SkippedSession>,
    /// The workspaces a skipped or left-out session keeps, by the short ID that names their
    /// directory.
    kept: BTreeSet<String>,
}

/// Splits the readable sessions `records` as the removals will find them, following the quests'
/// `states`: those a running process owns are skipped, those of a quest that waits or that prune
/// cannot tell are left out, and those whose worktree holds work are skipped. Each is decided in
/// the order the removals take them, the sessions of no quest first, then the `older` records,
/// then the quests' sessions, with those before it counted as gone, so a worktree that holds work
/// keeps its last user, as the removal would.
fn split(
    cx: &Context,
    mut records: Vec<SessionRecord>,
    states: &BTreeMap<QuestId, QuestState>,
    older: &[SessionId],
) -> Split {
    records.sort_by_key(quest_of);
    let first_of_a_quest = records
        .iter()
        .position(|record| quest_of(record).is_some())
        .unwrap_or(records.len());
    let mut split = Split {
        sessions: Vec::new(),
        skipped: Vec::new(),
        kept: BTreeSet::new(),
    };
    let mut gone = BTreeSet::new();
    for (at, record) in records.into_iter().enumerate() {
        if at == first_of_a_quest {
            gone.extend(older.iter().copied());
        }
        let state = quest_of(&record).and_then(|quest| states.get(&quest));
        if matches!(record.state, SessionState::Creating | SessionState::Active)
            || matches!(state, Some(QuestState::Runs))
        {
            split.kept.insert(record.workspace_owner().short());
            split.skipped.push(skip(&record, IssueCode::SessionBusy));
        } else if matches!(state, Some(QuestState::Waits | QuestState::Untold(_))) {
            // Left out unreported; a quest prune cannot tell has its own warning.
            split.kept.insert(record.workspace_owner().short());
        } else if !forced_intent(&record)
            // An interrupted `session remove --force` is finished without checking protection.
            && workspace_protection(cx, &record, None, &gone)
                .is_ok_and(|reasons| !reasons.is_empty())
        {
            split.kept.insert(record.workspace_owner().short());
            split
                .skipped
                .push(skip(&record, IssueCode::WorkspaceProtected));
        } else {
            gone.insert(record.id);
            split.sessions.push(record);
        }
    }
    split
}

/// What prune decided of a quest, under its lock.
#[derive(Debug)]
enum QuestState {
    /// A process carries it out.
    Runs,
    /// It waits for the user.
    Waits,
    /// Whether it waits cannot be told, for the reason of the `quest_kept` warning.
    Untold(Issue),
    /// It has ended without waiting, or its record is gone.
    Ended,
}

/// The quest whose decision a session follows: the quest whose step or check it worked on, else
/// the quest whose workspace it worked in.
fn quest_of(record: &SessionRecord) -> Option<QuestId> {
    quest_id(record).or(record.workspace_quest)
}

/// What prune decides of each quest that `all` sessions follow and of each quest whose record
/// is `listed`, each under its lock, released before the next, charging the end of each one's
/// output to `budget`, and what it set aside of `budget`: for each quest found ended, as much
/// again as its read took, so the check under its lock after the question can read it again. A
/// quest whose second read does not fit is one prune cannot tell. Nothing is changed.
fn quest_states(
    cx: &Context,
    store: &Sessions,
    all: &[SessionRecord],
    listed: &[ListedQuest],
    budget: &mut u64,
) -> (BTreeMap<QuestId, QuestState>, u64) {
    let mut ids: BTreeSet<QuestId> = all.iter().filter_map(quest_of).collect();
    ids.extend(listed.iter().filter_map(|listed| match listed {
        ListedQuest::Record(record) => Some(record.id),
        _ => None,
    }));
    let mut reserved = 0;
    let states = ids
        .into_iter()
        .map(|id| {
            let state = match store.try_lock_quest(&id) {
                Ok(LockAttempt::Busy) => QuestState::Runs,
                Ok(LockAttempt::Gone) => QuestState::Ended,
                Ok(LockAttempt::Acquired(_lock)) => {
                    let before = *budget;
                    match decided(cx, store, id, budget) {
                        QuestState::Ended => {
                            let read = before - *budget;
                            match budget.checked_sub(read) {
                                Some(left) => {
                                    *budget = left;
                                    reserved += read;
                                    QuestState::Ended
                                }
                                None => QuestState::Untold(untold(cx, id, &spent(cx))),
                            }
                        }
                        state => state,
                    }
                }
                Err(error) => QuestState::Untold(untold(
                    cx,
                    id,
                    &format!(
                        "its lock cannot be tried: {}",
                        OpError::from(error).message()
                    ),
                )),
            };
            (id, state)
        })
        .collect();
    (states, reserved)
}

/// Why prune cannot tell a quest whose output its budget has no room left to read.
fn spent(cx: &Context) -> String {
    format!(
        "prune read as much of the quests' outputs as its bound of {} allows",
        exact_size(usize::try_from(cx.limits().prune_tail_bytes).unwrap_or(usize::MAX))
    )
}

/// What the end of the output of the quest `id`, whose lock the caller holds, tells, read under
/// `budget`.
fn decided(cx: &Context, store: &Sessions, id: QuestId, budget: &mut u64) -> QuestState {
    match tail_waits(store, &id, budget) {
        Tail::Waits => QuestState::Waits,
        Tail::Ended => QuestState::Ended,
        Tail::Unknown(why) => {
            let reason = match why {
                Untold::Spent => spent(cx),
                Untold::Unreadable(error) => format!(
                    "its output cannot be read: {}",
                    OpError::from(error).message()
                ),
                Untold::Undecided => {
                    "the last 64 KiB of its output do not tell, and prune reads no more".to_owned()
                }
            };
            QuestState::Untold(untold(cx, id, &reason))
        }
    }
}

/// The `quest_kept` warning of the quest `id`, of which prune cannot tell whether it waits for the
/// user because of `reason`, with the step that removes it.
fn untold(cx: &Context, id: QuestId, reason: &str) -> Issue {
    let shown = id.to_string();
    let command = pandra_command(cx, ["quest", "remove", shown.as_str()]);
    Issue {
        code: IssueCode::QuestKept,
        message: format!(
            "quest {id} keeps its record and sessions: whether it waits for the user cannot be told because {reason}. To remove it:\n  {}",
            ShownCommand(command.render()),
        ),
        details: Some(json!({ "quest_id": id })),
    }
}

/// A quest prune would remove.
struct QuestCandidate {
    id: QuestId,
    /// Whether its generated workspace holds files that go with it.
    with_content: bool,
}

/// The quests prune would remove, among the `listed` ones that `all` sessions leave: those that
/// `states` found ended, that no session records, and whose worktree, when no session works in
/// it, holds no work; and a `quest_kept` warning for each that is left out for its work. Nothing
/// is changed.
fn quest_candidates(
    cx: &Context,
    all: &[SessionRecord],
    listed: Vec<ListedQuest>,
    states: &BTreeMap<QuestId, QuestState>,
) -> (Vec<QuestCandidate>, Vec<Issue>) {
    let named: BTreeSet<QuestId> = all.iter().filter_map(quest_id).collect();
    // The quests whose workspace a session still works in, which keeps it.
    let in_use: BTreeSet<QuestId> = all
        .iter()
        .filter_map(|record| match record.workspace_owner() {
            WorkspaceOwner::Quest(id) => Some(id),
            WorkspaceOwner::Session(_) => None,
        })
        .collect();
    let mut quests = Vec::new();
    let mut kept = Vec::new();
    for listed in listed {
        let ListedQuest::Record(record) = listed else {
            continue;
        };
        if named.contains(&record.id) || !matches!(states.get(&record.id), Some(QuestState::Ended))
        {
            continue;
        }
        let owner = WorkspaceOwner::Quest(record.id);
        // A worktree that cannot be checked is left to the sweep, which reports it.
        let reasons = if in_use.contains(&record.id) {
            Vec::new()
        } else {
            protection(cx, &record).unwrap_or_default()
        };
        if !reasons.is_empty() {
            kept.push(kept_for_work(cx, &record, &reasons));
            continue;
        }
        quests.push(QuestCandidate {
            id: record.id,
            with_content: record.workspace.kind == WorkspaceKind::Generated
                && has_content(&generated_workspace_dir(cx.dirs().data_dir(), &owner))
                    .unwrap_or(false),
        });
    }
    (quests, kept)
}

/// Removes `candidates`' sessions, continuing after a removal that fails, and returns what
/// happened to each, with a `removal_incomplete` error when a removal failed, whose
/// `details.removed` and `details.skipped` say the same. The sessions of each quest, and the quest
/// itself, are removed under the quest's lock once its output, read again under it, says it has
/// ended; each lock is released before the next is taken.
pub(crate) async fn remove_candidates(cx: &Context, mut candidates: PruneCandidates) -> Removals {
    let chosen: BTreeSet<QuestId> = std::mem::take(&mut candidates.quests).into_iter().collect();
    let older_quests = std::mem::take(&mut candidates.older_quests);
    let mut budget = candidates.tail_budget;
    let candidates_sweep = candidates.sweep;
    // The sessions of each quest, and the quests chosen before the question with none.
    let mut by_quest: BTreeMap<QuestId, Vec<SessionRecord>> =
        chosen.iter().map(|&quest| (quest, Vec::new())).collect();
    let mut loose = Vec::new();
    for record in std::mem::take(&mut candidates.sessions) {
        match quest_of(&record) {
            Some(quest) => by_quest.entry(quest).or_default().push(record),
            None => loose.push(record),
        }
    }
    let older = std::mem::take(&mut candidates.older);
    let mut removal = Removal::new(candidates);
    for record in &loose {
        if let Err(cancelled) = removal.remove(cx, record, None).await {
            return removal.finish(cx, Some(cancelled));
        }
    }
    let store = match cx.sessions() {
        Ok(store) => store,
        Err(error) => return removal.finish(cx, Some(error.into())),
    };
    for id in older {
        if let Err(cancelled) = removal.remove_older(cx, &store, id).await {
            return removal.finish(cx, Some(cancelled));
        }
    }
    let sweep = candidates_sweep && removal.quests_listed(cx, &store);
    if sweep {
        for id in older_quests {
            if let Err(cancelled) = cx.cancel().check() {
                return removal.finish(cx, Some(cancelled.into()));
            }
            removal.remove_older_quest(cx, &store, id);
        }
    }
    for (quest, records) in by_quest {
        let lock = match store.try_lock_quest(&quest) {
            Ok(LockAttempt::Acquired(lock)) => lock,
            // The quest started meanwhile, so its sessions are skipped as a running process's.
            Ok(LockAttempt::Busy) => {
                for record in &records {
                    removal.skip(record, IssueCode::SessionBusy);
                }
                continue;
            }
            // Its record is gone, so nothing keeps its sessions and nothing is left to sweep.
            Ok(LockAttempt::Gone) => {
                for record in &records {
                    if let Err(cancelled) = removal.remove(cx, record, None).await {
                        return removal.finish(cx, Some(cancelled));
                    }
                }
                continue;
            }
            Err(error) => {
                let reason = format!(
                    "its lock cannot be tried: {}",
                    OpError::from(error).message()
                );
                removal.document.warnings.push(untold(cx, quest, &reason));
                continue;
            }
        };
        match decided(cx, &store, quest, &mut budget) {
            QuestState::Ended => {}
            QuestState::Untold(issue) => {
                removal.document.warnings.push(issue);
                continue;
            }
            QuestState::Waits | QuestState::Runs => continue,
        }
        let mut swept = BTreeMap::new();
        if chosen.contains(&quest) {
            swept.insert(quest, Force::No);
        }
        for record in &records {
            match removal.remove(cx, record, Some(&lock)).await {
                Ok(Some(done)) => swept_with(&mut swept, &done),
                Ok(None) => {}
                Err(cancelled) => return removal.finish(cx, Some(cancelled)),
            }
        }
        // Only this quest is locked; another that a session also named stays for a later prune.
        if sweep && let Some(&force) = swept.get(&quest) {
            // A warning about the quests together, such as an unreadable session record, comes
            // from each sweep and is kept once.
            let swept = sweep_held_quest(cx, lock, force).await;
            removal.quests += swept.removed.len();
            for warning in swept.warnings {
                if !removal.document.warnings.contains(&warning) {
                    removal.document.warnings.push(warning);
                }
            }
        }
    }
    removal.finish(cx, None)
}

/// What a prune's removals did: the document, how many quest records they removed, and the error
/// of the removals that failed, or of the cancel that stopped them.
pub(crate) struct Removals {
    pub(crate) document: SessionPruneDocument,
    pub(crate) quests: usize,
    pub(crate) error: Option<OpError>,
}

/// What a prune's removals did so far.
struct Removal {
    document: SessionPruneDocument,
    /// The store records the document already warns about.
    store_records: Vec<serde_json::Value>,
    /// How many quest records the sweeps removed.
    quests: usize,
    failures: Vec<String>,
    failed: Vec<serde_json::Value>,
    /// The sessions whose records are damaged or of an older form, whose warnings go back into
    /// the document at `removable_at` for those whose records still cannot be used.
    removable: Vec<RemovableSession>,
    removable_at: usize,
}

impl Removal {
    /// The removals of `candidates`, none made yet. The warnings of the sessions whose records
    /// are damaged or of an older form leave the document, for `finish` to put back those of the
    /// sessions it did not remove.
    fn new(mut candidates: PruneCandidates) -> Self {
        let removable = std::mem::take(&mut candidates.removable);
        let removable_at = candidates.removable_at;
        let store_records = std::mem::take(&mut candidates.store_records);
        let mut document = candidates.into_document();
        document
            .warnings
            .drain(removable_at..removable_at + removable.len());
        Self {
            document,
            store_records,
            quests: 0,
            failures: Vec::new(),
            failed: Vec::new(),
            removable,
            removable_at,
        }
    }

    /// Removes the session of `record`, handing the protection check `held`, the lock of the quest
    /// it follows when the caller holds it, and returns the removal when it removed it.
    ///
    /// # Errors
    ///
    /// `interrupted` when the prune was cancelled, before the session is touched.
    async fn remove(
        &mut self,
        cx: &Context,
        record: &SessionRecord,
        held: Option<&QuestLock>,
    ) -> Result<Option<Removed>, OpError> {
        cx.cancel().check()?;
        let removed = match held {
            Some(lock) => remove_session_holding(cx, &record.id, lock).await,
            None => remove_session(cx, &record.id, Force::No).await,
        };
        match removed {
            Ok(done) => {
                self.removed(&done);
                return Ok(Some(done));
            }
            // The session changed after it was listed; it is skipped like the ones checked above.
            Err(RemoveRefusal::Busy { .. }) => self.skip(record, IssueCode::SessionBusy),
            Err(RemoveRefusal::Protected { .. }) => {
                self.skip(record, IssueCode::WorkspaceProtected);
            }
            // Someone else removed it first.
            Err(RemoveRefusal::NotFound) => {}
            Err(RemoveRefusal::Failed(error) | RemoveRefusal::Unreadable(error)) => {
                self.fail(record.id, &error);
            }
        }
        Ok(None)
    }

    /// Whether every quest record can still be listed, which a sweep needs: a record that became
    /// unreadable while the question was open keeps the quests too, with its warning.
    fn quests_listed(&mut self, cx: &Context, store: &Sessions) -> bool {
        let issue = match store.list_quests().map(|listed| prunable(cx, listed)) {
            Ok(Ok(_)) => return true,
            Ok(Err(issue)) => issue,
            Err(error) => unlisted(&error.into()),
        };
        self.document.warnings.push(issue);
        false
    }

    /// Removes the quest `id`, whose record was of an older form when prune listed it, or keeps it
    /// with a `quest_kept` warning when it cannot be removed, which gives the forced step only
    /// when another process holds the quest's lock.
    fn remove_older_quest(&mut self, cx: &Context, store: &Sessions, id: QuestId) {
        let warning = match prune_older_quest(store, id) {
            Ok(Some(_)) => {
                self.quests += 1;
                return;
            }
            Ok(None) => return,
            // Taken while the question was open.
            Err(error) if error.code() == ErrorCode::QuestBusy => busy_older_quest(cx, id),
            Err(error) => {
                older_quest_kept(id, &format!("it cannot be removed: {}", error.message()))
            }
        };
        self.document.warnings.push(warning);
    }

    /// Removes the session `id`, whose record was of an older form, by its ID alone, under its
    /// lock taken again, since it may have been taken while the question was open.
    ///
    /// # Errors
    ///
    /// `interrupted` when the prune was cancelled, before the session is touched.
    async fn remove_older(
        &mut self,
        cx: &Context,
        store: &Sessions,
        id: SessionId,
    ) -> Result<(), OpError> {
        cx.cancel().check()?;
        let lock = match store.try_lock_session(&id) {
            Ok(LockAttempt::Acquired(lock)) => lock,
            Ok(LockAttempt::Busy) => {
                self.document
                    .skipped
                    .push(skipped_id(id, IssueCode::SessionBusy));
                return Ok(());
            }
            Ok(LockAttempt::Gone) => return Ok(()),
            Err(error) => {
                self.fail(id, &error.into());
                return Ok(());
            }
        };
        match prune_unreadable(cx, store, lock).await {
            Ok(Some(done)) => self.removed(&done),
            Ok(None) | Err(RemoveRefusal::NotFound) => {}
            Err(RemoveRefusal::Busy { .. }) => {
                self.document
                    .skipped
                    .push(skipped_id(id, IssueCode::SessionBusy));
            }
            Err(RemoveRefusal::Protected { .. }) => {
                self.document
                    .skipped
                    .push(skipped_id(id, IssueCode::WorkspaceProtected));
            }
            Err(RemoveRefusal::Failed(error) | RemoveRefusal::Unreadable(error)) => {
                self.fail(id, &error);
            }
        }
        Ok(())
    }

    /// Records the removal `done`, with its warnings but those about a store record the document
    /// already warns about.
    fn removed(&mut self, done: &Removed) {
        self.document.removed.push(RemovedSession {
            session_id: done.session_id,
            name: done.name.clone(),
            workspace_removed: done.workspace_removed,
        });
        let warned = |warning: &Issue| {
            warning.code == IssueCode::PackageKept
                && warning
                    .details
                    .as_ref()
                    .and_then(|details| details.get("record"))
                    .is_some_and(|record| self.store_records.contains(record))
        };
        let kept = done.warnings.iter().filter(|warning| !warned(warning));
        self.document.warnings.extend(kept.cloned());
    }

    /// Records that the removal of the session `id` failed with `error`.
    fn fail(&mut self, id: SessionId, error: &OpError) {
        self.failures.push(format!("{id}: {error}"));
        let error = error.to_error_object();
        self.failed
            .push(json!({"session_id": id, "code": error.code, "message": error.message}));
    }

    fn skip(&mut self, record: &SessionRecord, reason: IssueCode) {
        self.document.skipped.push(skip(record, reason));
    }

    /// What the removals did, with the error of the removals that failed, or `error` when one
    /// stopped the prune. The warnings of the sessions whose records were damaged or of an older
    /// form go back for those whose records still cannot be used, the last with the step that
    /// removes them.
    fn finish(self, cx: &Context, error: Option<OpError>) -> Removals {
        let Self {
            mut document,
            quests,
            failures,
            failed,
            removable,
            removable_at,
            ..
        } = self;
        let store = cx.sessions().ok();
        let left = removable.iter().filter(|session| {
            store.as_ref().is_none_or(|store| {
                matches!(
                    store.read(&session.id),
                    Err(SessionError::Invalid { problem, .. }) if problem.is_removable()
                )
            })
        });
        document
            .warnings
            .splice(removable_at..removable_at, removable_warnings(cx, left));
        if error.is_some() || failures.is_empty() {
            return Removals {
                document,
                quests,
                error,
            };
        }
        let error = OpError::new(
            ErrorCode::RemovalIncomplete,
            format!(
                "{} could not be removed: {}",
                count(failures.len(), "session"),
                failures.join("; ")
            ),
        )
        .with_issues(document.warnings.clone())
        .with_details(
            json!({ "removed": document.removed, "skipped": document.skipped, "failed": failed }),
        )
        .with_remediation(Remediation {
            command: CommandLine::new(["pandra", "session", "prune"]),
            needs_user: false,
            description: "finish the remaining removals".to_owned(),
        });
        Removals {
            document,
            quests,
            error: Some(error),
        }
    }
}

/// Whether to remove `candidates`: `--yes` answers it, else the person is asked how many sessions
/// and quests go and how many of their workspaces hold files that go with them.
fn confirmed(cx: &Context, candidates: &PruneCandidates) -> Result<bool, OpError> {
    let message = format!(
        "Remove {}? {} with content will be deleted with {}.",
        candidates.what_goes(),
        count(candidates.with_content, "workspace"),
        if candidates.session_count() + candidates.quest_count() == 1 {
            "it"
        } else {
            "them"
        },
    );
    confirm_removal(
        cx,
        message,
        "pruning removes sessions and needs a confirmation, and nobody can be asked",
        Remediation {
            command: CommandLine::new(["pandra", "session", "prune", "--yes"]),
            needs_user: true,
            description: "remove the idle and unavailable sessions without asking".to_owned(),
        },
    )
}

/// Whether to go on with a removal: `--yes` answers it, else the person is asked `message`, no
/// by default. With nobody to ask, it fails with `confirmation_required` saying `refusal`, whose
/// `remediation` answers it with `--yes`.
pub(crate) fn confirm_removal(
    cx: &Context,
    message: String,
    refusal: &str,
    remediation: Remediation,
) -> Result<bool, OpError> {
    if cx.confirmations() == Confirmations::AssumeYes {
        return Ok(true);
    }
    if cx.interaction() == Interaction::NonInteractive {
        return Err(
            OpError::new(ErrorCode::ConfirmationRequired, refusal).with_remediation(remediation)
        );
    }
    match cx.prompter().ask(&Question::Confirm {
        message,
        default: ConfirmDefault::No,
    })? {
        Answer::Yes => Ok(true),
        Answer::No => Ok(false),
        _ => Err(OpError::new(ErrorCode::Interrupted, "nothing was removed")),
    }
}

fn skip(record: &SessionRecord, reason: IssueCode) -> SkippedSession {
    skipped_id(record.id, reason)
}

fn skipped_id(session_id: SessionId, reason: IssueCode) -> SkippedSession {
    SkippedSession { session_id, reason }
}

/// "1 session" or "3 sessions".
pub(crate) fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}
