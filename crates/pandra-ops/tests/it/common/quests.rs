//! A quest record with the workspace a quest creates for itself before its first step, for the
//! tests of runs in a quest's workspace.

use std::path::{Path, PathBuf};

use pandra_ops::testing::begin_root;
use pandra_ops::{
    Context, NewSession, PlannedWorkspace, RunOwner, SessionPackage, allocate_session_id,
};
use pandra_protocol::{InteractionMode, QuestId, RunId, SessionId};
use pandra_state::testing::quest_record;
use pandra_state::{
    CreatedQuest, LockAttempt, NativeConversation, QuestRecord, Sessions, WorkspaceKind,
    WorkspaceOwner, WorkspaceRecord, WorktreeRecord,
};
use pandra_test_support::GitFixture;

use super::sessions::COMPLETED;

/// Creates the quest `byte`, which ends when its lock is dropped, and its workspace: a generated
/// directory, or with `repo` a worktree of it on `pandra/<short quest ID>` at its `HEAD`; the
/// workspace's path is returned too.
pub(crate) fn quest_in_workspace(
    sessions: &Sessions,
    byte: u8,
    repo: Option<&GitFixture>,
) -> (QuestId, CreatedQuest, PathBuf) {
    let id = QuestId::from_random_bytes([byte; 16]);
    let path = sessions.workspaces_dir().join(&id.to_string()[..12]);
    let kind = match repo {
        None => {
            sessions
                .create_generated(&WorkspaceOwner::Quest(id))
                .expect("create the quest's workspace");
            WorkspaceKind::Generated
        }
        Some(repo) => {
            let branch = format!("pandra/{}", &id.to_string()[..12]);
            let target = path.to_str().expect("a UTF-8 path");
            repo.git(&["worktree", "add", "-b", &branch, target, "HEAD"]);
            WorkspaceKind::Worktree(WorktreeRecord {
                common_dir: repo.path().join(".git").display().to_string(),
                branch,
                start_commit: repo.git(&["rev-parse", "HEAD"]).trim().to_owned(),
            })
        }
    };
    let created = sessions
        .create_quest(
            &QuestRecord {
                control: RunId::from_random_bytes([byte; 16]),
                workspace: WorkspaceRecord {
                    path: path.to_str().expect("a UTF-8 path").to_owned(),
                    kind,
                },
                ..quest_record(id)
            },
            "",
        )
        .expect("create the quest");
    (id, created, path)
}

/// Creates a session as a TUI run that resumed the idle session `session` creates on a
/// conversation switch: it shares that session's harness home and workspace, and records no guild
/// label. The run's control socket falls back to a directory under `sockets`.
pub(crate) async fn switch_from(cx: &Context, sockets: &Path, session: &SessionId) -> SessionId {
    let owner = RunOwner::start_in(cx, sockets).expect("own runs");
    let mut run = begin_root(cx, &owner, InteractionMode::Tui, None).expect("begin");
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let LockAttempt::Acquired(lock) = sessions.try_lock_session(session).expect("tried") else {
        panic!("session {session} is free");
    };
    run.activate_session(cx, session, lock).expect("activated");
    let resumed = run.session(session).clone();
    let new = NewSession {
        id: allocate_session_id().expect("an ID"),
        name: None,
        agent: resumed.agent,
        target: None,
        harness: resumed.harness,
        workspace: PlannedWorkspace::Generated,
        package: SessionPackage::Stored,
        lineage: None,
        instructions_mode: None,
        added_instructions: Vec::new(),
        environment: None,
        shares_with: Some(*session),
        preload: None,
        vm: None,
    };
    let id = run.create_session(cx, new).await.expect("created");
    run.update_session(cx, &id, |record| {
        record.conversation = Some(NativeConversation {
            id: id.as_uuid(),
            path: None,
        });
        record.resumable = true;
    })
    .expect("a conversation");
    run.finish(cx, COMPLETED).expect("finished");
    id
}
