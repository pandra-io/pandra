//! The resources a removed session leaves behind: its workspace and harness home go with it, or
//! with the last of the sessions that share them, and stay while a record that cannot be read may
//! be one of those.

use std::path::{Path, PathBuf};

use pandra_fs::StoreLock;
use pandra_protocol::{Issue, IssueCode};
use pandra_state::{
    DiskId, Environments, MayShare, PendingDelete, Resource, SessionRecord, Sessions, StoredPart,
    VmStore,
};
use serde_json::json;

use super::prune::count;
use super::remove::{quest_holds, remove_workspace};
use crate::{Context, OpError};

/// What taking a session's resources did.
pub(super) struct Resources {
    /// What deletes the files of the resources taken, after the store-wide lock is released.
    pub(super) pending: Vec<PendingDelete>,
    /// Whether the workspace stays, for the sessions that share it or, when a record cannot be
    /// read, for the session it may be.
    pub(super) workspace_kept: bool,
    /// The warning that a resource stays because a record cannot be read.
    pub(super) warning: Option<Issue>,
}

/// Takes the resources of the session of `record` out of their place under the store-wide
/// `lock`, its workspace and its harness home, each unless another session may still use it: one
/// shares it, or a record cannot be read; the lock keeps a session that shares them from being
/// created or removed meanwhile. A resource that an interrupted removal took already counts as
/// taken.
pub(super) fn take_session_resources(
    cx: &Context,
    lock: &StoreLock<'_>,
    record: &SessionRecord,
) -> Result<Resources, OpError> {
    let sessions = Sessions::open(cx.dirs())?;
    let environments = Environments::open(cx.dirs())?;
    let mut pending = Vec::new();
    let mut unreadable = Vec::new();
    // A quest's workspace stays while the quest's record does: the quest removes it.
    let (workspace_sharing, home_sharing) = if quest_holds(&sessions, record) {
        (
            MayShare::Sessions,
            sessions.may_share(record, Resource::Home)?,
        )
    } else {
        sessions.workspace_and_home_sharing(lock, record)?
    };
    let workspace_kept = workspace_sharing != MayShare::Nobody;
    let workspace = match workspace_sharing {
        MayShare::Nobody => {
            pending.extend(remove_workspace(cx, lock, record)?);
            None
        }
        MayShare::Sessions => None,
        MayShare::Unreadable(paths) => {
            unreadable = paths;
            Some(record.workspace.path.as_str())
        }
    };
    // A VM disk goes with the home: the sessions that use it are those that share the home.
    let disk = record.vm_disk();
    let home = match home_sharing {
        MayShare::Nobody => {
            pending.extend(environments.take_home(lock, record.home_id())?);
            if let Some(disk) = disk {
                let store = VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION);
                pending.extend(store.take(lock, &StoredPart::Disk(disk.clone()))?);
            }
            None
        }
        MayShare::Sessions => None,
        MayShare::Unreadable(paths) => {
            unreadable = paths;
            Some(environments.home_dir(record.home_id()))
        }
    };
    let disk = home.as_ref().and(disk);
    Ok(Resources {
        pending,
        workspace_kept,
        warning: kept_for_unreadable(&unreadable, home.as_deref(), workspace, disk),
    })
}

/// The warning that a removed session's harness home at `home`, workspace at `workspace`, and VM
/// disk `disk`, those given, stay because the records at `paths` cannot be read, so another
/// session may still use them; `None` when none stays for that reason.
fn kept_for_unreadable(
    paths: &[PathBuf],
    home: Option<&Path>,
    workspace: Option<&str>,
    disk: Option<&DiskId>,
) -> Option<Issue> {
    let kept: Vec<&str> = [
        home.map(|_| "harness home"),
        workspace.map(|_| "workspace"),
        disk.map(|_| "VM disk"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let what = match kept.as_slice() {
        [] => return None,
        [one] => format!("the {one} stays"),
        [first, second] => format!("the {first} and {second} stay"),
        [rest @ .., last] => format!("the {}, and {last} stay", rest.join(", ")),
    };
    let (them, directories) = if kept.len() == 1 {
        ("it", "the directory")
    } else {
        ("them", "the directories")
    };
    let mut details = json!({ "records": paths, "home": home, "workspace": workspace });
    if let Some(disk) = disk {
        details["vm_disk"] = json!(disk);
    }
    Some(Issue {
        code: IssueCode::RecordInvalid,
        message: format!(
            "{what}: {} cannot be read and may use {them}; `pandra session list` lists it, and {directories} can be removed once no session uses {them}",
            count(paths.len(), "session record"),
        ),
        details: Some(details),
    })
}
