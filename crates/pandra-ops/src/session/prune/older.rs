//! The sessions and quests whose records are of an older form, which `session prune` removes by
//! their IDs alone, and the warnings of those it keeps.

use std::collections::BTreeSet;

use pandra_protocol::{Issue, IssueCode, QuestId, SessionId, SkippedSession};
use pandra_state::{
    ListedQuest, LockAttempt, SessionError, Sessions, WorkspaceOwner, generated_workspace_dir,
    has_content,
};
use serde_json::json;

use super::skipped_id;
use crate::guild::{readable, unlisted};
use crate::remedy::pandra_command;
use crate::session::list::RemovableSession;
use crate::session::unreadable::has_git_file;
use crate::{Context, OpError, Remediation};

/// The sessions among `removable` whose records are of an older form and that prune removes. A
/// workspace that has a `.git` file, which without the record cannot be checked for work, and a
/// lock that another process holds skip the session into `skipped`, its workspace into `kept`.
/// Each lock is released at once; the removal takes it again.
pub(super) fn older_candidates(
    cx: &Context,
    store: &Sessions,
    removable: &[RemovableSession],
    kept: &mut BTreeSet<String>,
    skipped: &mut Vec<SkippedSession>,
) -> Vec<SessionId> {
    let data = cx.dirs().data_dir();
    let mut older = Vec::new();
    for session in removable.iter().filter(|session| session.older_form) {
        let id = session.id;
        let workspace = generated_workspace_dir(data, &WorkspaceOwner::Session(id));
        if matches!(pandra_fs::check_own_dir(data, &workspace), Ok(true))
            // A `.git` that cannot be inspected keeps the session too: its work cannot be checked.
            && !matches!(has_git_file(&workspace), Ok(false))
        {
            kept.insert(id.short());
            skipped.push(skipped_id(id, IssueCode::WorkspaceProtected));
            continue;
        }
        match store.try_lock_session(&id) {
            Ok(LockAttempt::Acquired(_)) => older.push(id),
            Ok(LockAttempt::Busy) => {
                kept.insert(id.short());
                skipped.push(skipped_id(id, IssueCode::SessionBusy));
            }
            // Gone, or its lock cannot be tried: its warning stays.
            Ok(LockAttempt::Gone) | Err(_) => {}
        }
    }
    older
}

/// The short IDs of the workspaces of the `older` sessions that hold files, counted when no
/// readable session uses them (`used`) and no skipped session keeps them (`kept`).
pub(super) fn older_content(
    cx: &Context,
    older: &[SessionId],
    used: &BTreeSet<String>,
    kept: &BTreeSet<String>,
) -> BTreeSet<String> {
    let data = cx.dirs().data_dir();
    older
        .iter()
        .filter(|id| {
            let short = id.short();
            !used.contains(&short)
                && !kept.contains(&short)
                && has_content(&generated_workspace_dir(
                    data,
                    &WorkspaceOwner::Session(**id),
                ))
                .unwrap_or(false)
        })
        .map(SessionId::short)
        .collect()
}

/// `listed`, or the `quest_kept` warning that keeps every quest: as [`readable`] gives it, or for
/// a quest's record that is damaged or that a newer Pandra wrote, which could be an ended quest's.
/// That warning names the record's file and, unless a newer Pandra wrote it, gives the step that
/// removes the quest. A record of an older form keeps nothing: prune removes it.
pub(super) fn prunable(cx: &Context, listed: Vec<ListedQuest>) -> Result<Vec<ListedQuest>, Issue> {
    let listed = readable(listed)?;
    let other = listed.iter().find_map(|listed| match listed {
        ListedQuest::Invalid { id, path, problem } if !problem.is_older_form() => {
            Some((id, path, problem))
        }
        _ => None,
    });
    let Some((id, path, problem)) = other else {
        return Ok(listed);
    };
    let mut issue = unlisted(
        &SessionError::Invalid {
            path: path.clone(),
            problem: problem.clone(),
        }
        .into(),
    );
    if problem.is_removable() {
        issue.details = Some(json!({ "remediation": [remove_quest_step(cx, *id).step()] }));
    }
    Err(issue)
}

/// The step that removes the quest `id`, whose record cannot be used.
pub(super) fn remove_quest_step(cx: &Context, id: QuestId) -> Remediation {
    let shown = id.to_string();
    Remediation {
        command: pandra_command(cx, ["quest", "remove", "--force", shown.as_str()]),
        needs_user: true,
        description: "remove the quest".to_owned(),
    }
}

/// The `quest_kept` warning of the quest `id`, whose record is of an older form and which prune
/// keeps because `reason`, a failure that `quest remove --force` meets too, so it gives no step.
pub(super) fn older_quest_kept(id: QuestId, reason: &str) -> Issue {
    Issue {
        code: IssueCode::QuestKept,
        message: format!("quest {id} keeps its record of an older form because {reason}"),
        details: Some(json!({ "quest_id": id })),
    }
}

/// The `quest_kept` warning of the quest `id`, whose record is of an older form and whose lock
/// another process holds, with the step that removes it once that process is done.
pub(super) fn busy_older_quest(cx: &Context, id: QuestId) -> Issue {
    let mut issue = older_quest_kept(id, "another process holds its lock");
    issue.details = Some(json!({
        "quest_id": id,
        "remediation": [remove_quest_step(cx, id).step()],
    }));
    issue
}

/// The quests among `listed` whose records are of an older form and whose locks are free, which
/// prune removes, and a `quest_kept` warning for each it keeps, with the forced step only for one
/// whose lock another process holds. Each lock is released at once;
/// the removal takes it again.
pub(super) fn older_quest_candidates(
    cx: &Context,
    store: &Sessions,
    listed: &[ListedQuest],
) -> (Vec<QuestId>, Vec<Issue>) {
    let mut older = Vec::new();
    let mut kept = Vec::new();
    for listed in listed {
        let ListedQuest::Invalid { id, problem, .. } = listed else {
            continue;
        };
        if !problem.is_older_form() {
            continue;
        }
        match store.try_lock_quest(id) {
            Ok(LockAttempt::Acquired(_)) => older.push(*id),
            Ok(LockAttempt::Busy) => kept.push(busy_older_quest(cx, *id)),
            Ok(LockAttempt::Gone) => {}
            Err(error) => kept.push(older_quest_kept(
                *id,
                &format!(
                    "its lock cannot be tried: {}",
                    OpError::from(error).message()
                ),
            )),
        }
    }
    (older, kept)
}
