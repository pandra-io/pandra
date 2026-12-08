//! `pandra quest remove`: a quest goes with its sessions and the workspace it created, and a refused
//! quest stays as it was.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use pandra_fs::CancelToken;
use pandra_ops::testing::begin_root;
use pandra_ops::{
    Context, NewSession, PlannedWorkspace, QuestRemoveRequest, QuestRequest, RemoveOnExit, Run,
    RunOwner, SessionPackage, WorkspaceChoice, allocate_session_id, quest_rm_in, quest_run_in,
};
use pandra_protocol::testing::{quest_label, run_label_of};
use pandra_protocol::{
    ErrorCode, Event, InteractionMode, IssueCode, QuestId, QuestNotice, QuestOutcome,
    RunGuildLabel, RunQuestLabel, SessionId, Timestamp,
};
use pandra_state::testing::quest_record;
use pandra_state::{Force, LockAttempt, QuestRecord, Sessions, WorkspaceKind, WorkspaceRecord};
use pandra_test_support::{GitFixture, Scenario, TempDir};

use super::record::{quest_dir, sessions_of};
use super::removal::{branches, built, command_only, ended, fixture_with, own_directory};
use crate::common::guild::GuildFixture;

use super::{quest_fixture_playing, request};
use crate::common::Recorder;
use crate::common::quests::switch_from;
use crate::common::sessions::COMPLETED;

mod kept;

/// `quest remove` of `quests` with `force`, its owners' sockets under `sockets`.
async fn quest_rm(
    fixture: &GuildFixture,
    sockets: &Path,
    quests: &[String],
    force: Force,
) -> Result<pandra_protocol::QuestRemoveDocument, pandra_ops::OpError> {
    quest_rm_in(
        &fixture.context(),
        QuestRemoveRequest {
            quests: quests.to_vec(),
            force,
        },
        sockets,
    )
    .await
}

/// The code and details of each issue of `error`.
fn issues(error: &pandra_ops::OpError) -> Vec<(IssueCode, Option<serde_json::Value>)> {
    error
        .to_error_object()
        .issues
        .into_iter()
        .map(|issue| (issue.code, issue.details))
        .collect()
}

fn sessions(fixture: &GuildFixture) -> Sessions {
    fixture.open_sessions()
}

fn exists(fixture: &GuildFixture, session: &str) -> bool {
    sessions(fixture)
        .read(&session.parse().expect("an ID"))
        .expect("readable")
        .is_some()
}

/// A run of the test's own that owns the quest's session `session`, as `pandra resume` of it
/// would.
fn own(cx: &Context, owner: &RunOwner, quest: QuestId, session: &str) -> Run {
    let session: SessionId = session.parse().expect("an ID");
    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let label = sessions
        .read(&session)
        .expect("readable")
        .expect("a record")
        .guild
        .expect("a quest's session");
    let mut run = begin_root(
        cx,
        owner,
        InteractionMode::Headless,
        Some(RunGuildLabel {
            quest: Some(RunQuestLabel {
                quest: quest_label("built", quest, "plan"),
                turn: 2,
            }),
            ..run_label_of(label.guild)
        }),
    )
    .expect("begin");
    let LockAttempt::Acquired(lock) = sessions.try_lock_session(&session).expect("tried") else {
        panic!("session {session} is free");
    };
    run.activate_session(cx, &session, lock).expect("activated");
    run
}

#[tokio::test]
async fn an_ended_quest_goes_with_its_sessions_worktree_and_branch() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let quest_sessions = sessions_of(&fixture, id);
    let sockets = TempDir::new();

    let removed = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect("removed");

    assert_eq!(removed.removed.len(), 1);
    assert!(removed.removed[0].workspace_removed);
    assert!(removed.warnings.is_empty(), "{:?}", removed.warnings);
    assert!(
        quest_sessions
            .iter()
            .all(|session| !exists(&fixture, session))
    );
    assert!(!own_directory(&fixture, id).exists());
    assert!(!branches(&fixture).contains(&format!("pandra/{}", id.short())));
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn a_session_a_tui_run_created_keeps_the_workspace_with_a_warning() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let quest_sessions = sessions_of(&fixture, id);
    let sockets = TempDir::new();
    let switched = switch_from(
        &fixture.context(),
        sockets.path(),
        &quest_sessions[0].parse().expect("an ID"),
    )
    .await;

    let removed = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect("removed");

    assert!(!removed.removed[0].workspace_removed);
    assert_eq!(
        removed
            .warnings
            .iter()
            .map(|warning| (warning.code, warning.details.clone()))
            .collect::<Vec<_>>(),
        [(
            IssueCode::WorkspaceKept,
            Some(serde_json::json!({
                "quest_id": id,
                "path": own_directory(&fixture, id),
                "session_ids": [switched],
            }))
        )]
    );
    assert!(
        quest_sessions
            .iter()
            .all(|session| !exists(&fixture, session))
    );
    assert!(exists(&fixture, &switched.to_string()));
    assert!(own_directory(&fixture, id).is_dir());
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn a_session_a_run_owns_refuses_the_quest_unless_forced() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let quest_sessions = sessions_of(&fixture, id);
    let sockets = TempDir::new();
    let cx = fixture.context();
    let owner = RunOwner::start_in(&cx, sockets.path()).expect("own runs");
    let run = own(&cx, &owner, id, &quest_sessions[1]);

    let refused = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect_err("busy");
    assert_eq!(refused.code(), ErrorCode::SessionBusy, "{refused:?}");
    assert!(
        quest_sessions
            .iter()
            .all(|session| exists(&fixture, session))
    );
    assert!(quest_dir(&fixture, id).is_dir());

    let stopped = run.control().stop_token().clone();
    let quests = [id.to_string()];
    let (removed, ()) = tokio::join!(
        quest_rm(&fixture, sockets.path(), &quests, Force::Yes),
        async move {
            stopped.cancelled().await;
            run.finish(&cx, COMPLETED).expect("finished");
        }
    );
    removed.expect("forced");
    assert!(
        quest_sessions
            .iter()
            .all(|session| !exists(&fixture, session))
    );
    assert!(!quest_dir(&fixture, id).exists());
    assert!(!own_directory(&fixture, id).exists());
}

#[tokio::test]
async fn a_session_record_deleted_while_the_removal_holds_it_keeps_the_quest() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let quest_sessions = sessions_of(&fixture, id);
    let [older, newer]: [SessionId; 2] = [
        quest_sessions[0].parse().expect("an ID"),
        quest_sessions[1].parse().expect("an ID"),
    ];
    // The removal goes newest first, so dating one session earlier fixes the order.
    let store = sessions(&fixture);
    let LockAttempt::Acquired(lock) = store.try_lock_session(&older).expect("tried") else {
        panic!("session {older} is free");
    };
    let mut record = store.read(&older).expect("readable").expect("a record");
    record.created_at = Timestamp::from_system_time(SystemTime::UNIX_EPOCH);
    store.update(&lock, &record).expect("rewritten");
    drop(lock);
    let sockets = TempDir::new();
    let cx = fixture.context();
    let owner = RunOwner::start_in(&cx, sockets.path()).expect("own runs");
    // A run owns the older session, which the removal locks after the newer one.
    let run = own(&cx, &owner, id, &older.to_string());

    let stopped = run.control().stop_token().clone();
    let quests = [id.to_string()];
    let (refused, ()) = tokio::join!(
        quest_rm(&fixture, sockets.path(), &quests, Force::Yes),
        async {
            // The removal holds the newer session's lock while it waits for the run to stop.
            stopped.cancelled().await;
            fs::remove_file(
                fixture
                    .data()
                    .join(format!("sessions/{newer}/session.json")),
            )
            .expect("delete the record");
            run.finish(&cx, COMPLETED).expect("finished");
        }
    );

    let refused = refused.expect_err("a session went");
    assert_eq!(refused.code(), ErrorCode::SessionNotFound, "{refused:?}");
    assert_eq!(
        refused.to_error_object().message,
        format!("1 quest not removed: {id}: its session {newer} was removed meanwhile")
    );
    assert_eq!(
        issues(&refused),
        [(
            IssueCode::SessionNotFound,
            Some(serde_json::json!({ "quest_id": id }))
        )]
    );
    assert!(exists(&fixture, &older.to_string()));
    assert!(quest_dir(&fixture, id).is_dir());
}

#[tokio::test]
async fn a_user_that_appears_after_the_listing_keeps_the_workspace() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let quest_sessions = sessions_of(&fixture, id);
    let sockets = TempDir::new();
    let cx = fixture.context();
    let owner = RunOwner::start_in(&cx, sockets.path()).expect("own runs");
    let run = own(&cx, &owner, id, &quest_sessions[0]);
    let like = sessions(&fixture)
        .read(&quest_sessions[0].parse().expect("an ID"))
        .expect("readable")
        .expect("a record");

    let stopped = run.control().stop_token().clone();
    let quests = [id.to_string()];
    let (removed, joined) = tokio::join!(
        quest_rm(&fixture, sockets.path(), &quests, Force::Yes),
        async {
            // The removal listed the sessions and asked the run that owns one to stop.
            stopped.cancelled().await;
            let mut other =
                begin_root(&cx, &owner, InteractionMode::Headless, None).expect("begin");
            let joined = other
                .create_session(
                    &cx,
                    NewSession {
                        id: allocate_session_id().expect("an ID"),
                        name: None,
                        agent: like.agent.clone(),
                        target: None,
                        harness: like.harness,
                        workspace: PlannedWorkspace::Quest(id),
                        package: SessionPackage::Stored,
                        lineage: None,
                        instructions_mode: None,
                        added_instructions: Vec::new(),
                        environment: None,
                        shares_with: None,
                        preload: None,
                        vm: None,
                    },
                )
                .await
                .expect("a session in the quest's workspace");
            other.finish(&cx, COMPLETED).expect("finished");
            run.finish(&cx, COMPLETED).expect("finished");
            joined
        }
    );

    let removed = removed.expect("removed");
    assert!(!removed.removed[0].workspace_removed);
    assert_eq!(
        removed
            .warnings
            .iter()
            .map(|warning| warning.code)
            .collect::<Vec<_>>(),
        [IssueCode::WorkspaceKept]
    );
    assert!(exists(&fixture, &joined.to_string()));
    assert!(own_directory(&fixture, id).is_dir());
    assert!(!quest_dir(&fixture, id).exists());
}

/// The ID of the quest whose events `events` holds, once its first step has started.
async fn running(events: &Recorder) -> QuestId {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        assert!(std::time::Instant::now() < deadline, "the quest started");
        let seen = events.events();
        let found = seen.iter().find_map(|event| match event {
            Event::Quest(QuestNotice::Identified(started)) => Some(started.id),
            _ => None,
        });
        if let Some(id) = found
            && seen.iter().any(|event| matches!(event, Event::Step { .. }))
        {
            return id;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_quest_that_removes_itself_when_stopped_is_removed() {
    let fixture = quest_fixture_playing(&Scenario::slow_until_interrupt()).await;
    super::commands::with_bash(&fixture);
    fixture.write_guild(&fixture.write_quest("built", &built("true")));
    fixture.lock().await;
    let sockets = TempDir::new();
    let events = Arc::new(Recorder::default());
    let cx = fixture
        .context()
        .with_events(Arc::<Recorder>::clone(&events));
    // With `--rm`, the stopped quest removes its sessions and record itself.
    let quest = quest_run_in(
        &cx,
        QuestRequest {
            workspace: WorkspaceChoice::Generated,
            remove: RemoveOnExit::Remove,
            ..request("built")
        },
        sockets.path(),
    );
    let remove = async {
        let id = running(&events).await;
        (
            id,
            quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::Yes).await,
        )
    };

    let (_, (id, removed)) = tokio::join!(quest, remove);

    let removed = removed.expect("removed");
    assert_eq!(removed.removed.len(), 1);
    assert_eq!(removed.removed[0].quest_id, id);
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn a_quest_named_twice_is_removed_once() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let sockets = TempDir::new();

    let removed = quest_rm(
        &fixture,
        sockets.path(),
        &[id.to_string(), id.to_string()[..8].to_owned()],
        Force::No,
    )
    .await
    .expect("removed");

    assert_eq!(removed.removed.len(), 1);
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn a_running_quest_is_refused_unless_forced() {
    let fixture = quest_fixture_playing(&Scenario::slow_until_interrupt()).await;
    super::commands::with_bash(&fixture);
    fixture.write_guild(&fixture.write_quest("built", &built("true")));
    fixture.lock().await;
    let sockets = TempDir::new();
    let events = Arc::new(Recorder::default());
    let cx = fixture
        .context()
        .with_events(Arc::<Recorder>::clone(&events));
    let quest = async {
        let mut outcome = quest_run_in(
            &cx,
            QuestRequest {
                workspace: WorkspaceChoice::Generated,
                remove: RemoveOnExit::Keep,
                ..request("built")
            },
            sockets.path(),
        )
        .await;
        outcome.hold = None;
        outcome
    };
    let remove = async {
        let id = running(&events).await;
        let refused = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
            .await
            .expect_err("busy");
        let forced = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::Yes).await;
        (id, refused, forced)
    };

    let (outcome, (id, refused, forced)) = tokio::join!(quest, remove);

    assert_eq!(refused.code(), ErrorCode::QuestBusy, "{refused:?}");
    let refused = refused.to_error_object();
    assert_eq!(
        refused
            .issues
            .iter()
            .map(|issue| (issue.code, issue.details.clone()))
            .collect::<Vec<_>>(),
        [(
            IssueCode::QuestBusy,
            Some(serde_json::json!({ "quest_id": id }))
        )]
    );
    let config = fixture.config_file();
    assert_eq!(
        refused
            .remediation
            .iter()
            .map(|step| step.command.clone().unwrap_or_default())
            .collect::<Vec<_>>(),
        [format!(
            "pandra --config-file {} quest remove --force {id}",
            config.display()
        )]
    );
    forced.expect("forced");
    assert_eq!(outcome.result.outcome, QuestOutcome::Interrupted);
    assert_eq!(sessions_of(&fixture, id), Vec::<String>::new());
    assert!(!quest_dir(&fixture, id).exists());
    assert!(!own_directory(&fixture, id).exists());
}

#[tokio::test]
async fn an_interrupt_while_a_running_quest_stops_leaves_it_as_it_was() {
    let fixture = fixture_with(&command_only("true")).await;
    let sockets = TempDir::new();
    let cx = fixture.context();
    let owner = RunOwner::start_in(&cx, sockets.path()).expect("own runs");
    // The test holds the quest's lock as its owner would, and a run of its own takes the stop.
    let run = begin_root(&cx, &owner, InteractionMode::Headless, None).expect("begin");
    let id = QuestId::from_random_bytes([7; 16]);
    let created = sessions(&fixture)
        .create_quest(
            &QuestRecord {
                name: "built".parse().expect("a quest name"),
                guild: fixture.guild_file(),
                guild_identity: fixture.guild_file(),
                socket: owner.socket_path().display().to_string(),
                control: *run.id(),
                workspace: WorkspaceRecord {
                    path: own_directory(&fixture, id).display().to_string(),
                    kind: WorkspaceKind::Generated,
                },
                ..quest_record(id)
            },
            "",
        )
        .expect("the quest's record");
    let cancel = CancelToken::new();
    let removing = fixture.context().with_cancel(cancel.clone());
    let stopped = run.control().stop_token().clone();

    let (refused, ()) = tokio::join!(
        quest_rm_in(
            &removing,
            QuestRemoveRequest {
                quests: vec![id.to_string()],
                force: Force::Yes,
            },
            sockets.path(),
        ),
        async {
            // The removal asked the quest to stop and waits for it to end.
            stopped.cancelled().await;
            cancel.cancel();
        }
    );

    let refused = refused.expect_err("interrupted");
    assert_eq!(refused.code(), ErrorCode::Interrupted, "{refused:?}");
    // The interrupt itself, not a report of a quest not removed.
    assert_eq!(refused.to_error_object().message, "cancelled");
    assert!(quest_dir(&fixture, id).is_dir());
    drop(created);
    run.finish(&cx, COMPLETED).expect("finished");
}

#[tokio::test]
async fn an_unreadable_session_record_refuses_a_running_quest_before_offering_force() {
    let fixture = quest_fixture_playing(&Scenario::slow_until_interrupt()).await;
    super::commands::with_bash(&fixture);
    fixture.write_guild(&fixture.write_quest("built", &built("true")));
    fixture.lock().await;
    let sockets = TempDir::new();
    let events = Arc::new(Recorder::default());
    let cx = fixture
        .context()
        .with_events(Arc::<Recorder>::clone(&events));
    let quest = async {
        let mut outcome = quest_run_in(
            &cx,
            QuestRequest {
                workspace: WorkspaceChoice::Generated,
                remove: RemoveOnExit::Keep,
                ..request("built")
            },
            sockets.path(),
        )
        .await;
        outcome.hold = None;
        outcome
    };
    let remove = async {
        let id = running(&events).await;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let session = loop {
            if let Some(session) = sessions_of(&fixture, id).pop() {
                break session;
            }
            assert!(std::time::Instant::now() < deadline, "the step's session");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        let record = fixture
            .data()
            .join(format!("sessions/{session}/session.json"));
        let original = fs::read(&record).expect("the record");
        fs::write(&record, "not JSON").expect("break the record");
        let refused = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
            .await
            .expect_err("refused");
        let forced = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::Yes)
            .await
            .expect_err("refused");
        let still = sessions(&fixture).try_lock_quest(&id).expect("the lock");
        let still_running = matches!(still, LockAttempt::Busy);
        drop(still);
        fs::write(&record, original).expect("restore the record");
        quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::Yes)
            .await
            .expect("forced");
        (refused, forced, still_running)
    };

    let (_, (refused, forced, still_running)) = tokio::join!(quest, remove);

    assert_eq!(refused.code(), ErrorCode::RecordInvalid, "{refused:?}");
    assert_eq!(forced.code(), ErrorCode::RecordInvalid, "{forced:?}");
    assert!(still_running, "neither call stopped the quest");
}

#[tokio::test]
async fn a_quest_in_the_current_directory_leaves_the_directory() {
    let fixture = fixture_with(&command_only("echo made > made.txt")).await;
    let id = ended(&fixture, WorkspaceChoice::Directory(".".into()))
        .await
        .id();
    let sockets = TempDir::new();

    let removed = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect("removed");

    assert!(!removed.removed[0].workspace_removed);
    assert!(fixture.app().join("made.txt").is_file());
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn a_branch_checked_out_elsewhere_leaves_a_removal_to_finish() {
    let fixture = fixture_with(&command_only("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let repo = GitFixture::open(&fixture.app());
    let other = fixture.root.path().join("other");
    let branch = format!("pandra/{}", id.short());
    repo.git(&[
        "worktree",
        "add",
        "--force",
        other.to_str().expect("UTF-8"),
        &branch,
    ]);
    let sockets = TempDir::new();

    let stopped = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect_err("the branch cannot be deleted");

    assert_eq!(stopped.code(), ErrorCode::RemovalIncomplete, "{stopped:?}");
    assert!(!own_directory(&fixture, id).exists());
    assert!(
        quest_dir(&fixture, id).is_dir(),
        "the record stays to finish it"
    );
    repo.git(&[
        "worktree",
        "remove",
        "--force",
        other.to_str().expect("UTF-8"),
    ]);
    quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect("finished");
    assert!(!quest_dir(&fixture, id).exists());
    assert!(!branches(&fixture).contains(&branch));
}

#[tokio::test]
async fn a_quest_that_removes_itself_says_which_sessions_keep_its_workspace() {
    // The command waits until the test has switched conversations and stopped the quest.
    let script = ": > ../ready-$$\nwhile [ ! -e ../go ]; do sleep 0.05; done\n";
    let fixture = fixture_with(&built(script)).await;
    let path =
        pandra_fs::EnvVars::from_vars(std::env::var_os("PATH").map(|path| ("PATH".into(), path)));
    let sleep = pandra_fs::find_program("sleep", &path).expect("sleep on PATH");
    std::os::unix::fs::symlink(sleep, fixture.root.path().join("bin/sleep")).expect("link sleep");
    let sockets = TempDir::new();
    let workspaces = fixture.data().join("workspaces");
    let cx = fixture.context();
    let events = Arc::new(Recorder::default());
    let quest_cx = cx.clone().with_events(Arc::<Recorder>::clone(&events));

    let (_, (id, switched, removed)) = tokio::join!(
        quest_run_in(
            &quest_cx,
            QuestRequest {
                workspace: WorkspaceChoice::Worktree,
                remove: RemoveOnExit::Remove,
                ..request("built")
            },
            sockets.path(),
        ),
        async {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !fs::read_dir(&workspaces).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|entry| entry.file_name().to_string_lossy().starts_with("ready-"))
            }) {
                assert!(std::time::Instant::now() < deadline, "the command started");
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let id = running(&events).await;
            let first = sessions_of(&fixture, id)[0].parse().expect("an ID");
            let switched = switch_from(&cx, sockets.path(), &first).await;
            let removed = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::Yes).await;
            (id, switched, removed)
        }
    );

    let removed = removed.expect("removed");
    assert!(!removed.removed[0].workspace_removed);
    assert_eq!(
        removed
            .warnings
            .iter()
            .map(|warning| (warning.code, warning.details.clone()))
            .collect::<Vec<_>>(),
        [(
            IssueCode::WorkspaceKept,
            Some(serde_json::json!({
                "quest_id": id,
                "path": own_directory(&fixture, id),
                "session_ids": [switched],
            }))
        )]
    );
}

#[tokio::test]
async fn a_removal_that_fails_after_the_sessions_went_is_one_to_finish() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let quest_sessions = sessions_of(&fixture, id);
    let git = fixture.root.path().join("bin/git");
    let linked = fs::read_link(&git).expect("git is a link");
    fs::remove_file(&git).expect("no git");
    let sockets = TempDir::new();

    let stopped = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::Yes)
        .await
        .expect_err("git is missing");

    assert_eq!(stopped.code(), ErrorCode::RemovalIncomplete, "{stopped:?}");
    assert!(
        quest_sessions
            .iter()
            .all(|session| !exists(&fixture, session))
    );
    assert!(
        quest_dir(&fixture, id).is_dir(),
        "the record stays to finish it"
    );
    std::os::unix::fs::symlink(linked, &git).expect("git again");
    quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect("finished");
    assert!(!own_directory(&fixture, id).exists());
    assert!(!quest_dir(&fixture, id).exists());
}

/// A session's removal that stopped part way is for the next `quest remove` to finish, so the error
/// gives no step of the session's own.
#[tokio::test]
async fn a_session_removal_that_stopped_part_way_is_left_to_quest_rm() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let quest_sessions = sessions_of(&fixture, id);
    // A file where a home should be cannot be moved onto the directory claimed for it, whoever
    // runs the test.
    let homes = fixture.data().join("environments/homes");
    for session in &quest_sessions {
        let home = homes.join(session);
        fs::remove_dir_all(&home).expect("remove the home");
        fs::write(&home, "not a home").expect("a file for the home");
    }
    let sockets = TempDir::new();

    let stopped = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect_err("a home cannot be taken");

    assert_eq!(stopped.code(), ErrorCode::RemovalIncomplete, "{stopped:?}");
    assert_eq!(stopped.to_error_object().remediation, [], "{stopped:?}");
    for session in &quest_sessions {
        fs::remove_file(homes.join(session)).expect("remove the file");
    }
    quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect("finished");
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn a_removal_that_changed_nothing_keeps_gits_own_error() {
    let fixture = fixture_with(&command_only("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    // The worktree and its branch are gone already, and `git` with them.
    let repo = GitFixture::open(&fixture.app());
    let worktree = own_directory(&fixture, id);
    repo.git(&[
        "worktree",
        "remove",
        "--force",
        "--force",
        worktree.to_str().expect("UTF-8"),
    ]);
    repo.git(&["branch", "-D", &format!("pandra/{}", id.short())]);
    fs::remove_file(fixture.root.path().join("bin/git")).expect("no git");
    let sockets = TempDir::new();

    let refused = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::Yes)
        .await
        .expect_err("git is missing");

    assert_eq!(refused.code(), ErrorCode::GitNotFound, "{refused:?}");
    assert!(quest_dir(&fixture, id).is_dir());
}
