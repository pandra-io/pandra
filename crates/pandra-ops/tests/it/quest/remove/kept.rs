//! `pandra quest remove` of an ended quest that stays: why it stays, said inline for one quest and by
//! name with an issue each for several, and nothing of a refused quest removed.

use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pandra_ops::{QuestRemoveRequest, WorkspaceChoice, quest_rm_in};
use pandra_protocol::{ErrorCode, Event, IssueCode, LockKind, QuestId};
use pandra_state::{Force, LockAttempt, Store};
use pandra_test_support::{TempDir, one_step};

use super::{exists, issues, quest_rm, sessions};
use crate::common::guild::GuildFixture;
use crate::common::quests::switch_from;
use crate::common::{Recorder, steps};
use crate::quest::record::{quest_dir, recorded, sessions_of};
use crate::quest::removal::{
    COMMIT, branches, built, command_only, ended, fixture_with, fixture_with_quests, own_directory,
};
use crate::quest::request;

#[tokio::test]
async fn a_session_another_process_locks_refuses_the_quest() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let quest_sessions = sessions_of(&fixture, id);
    let sockets = TempDir::new();
    let held = sessions(&fixture)
        .try_lock_session(&quest_sessions[0].parse().expect("an ID"))
        .expect("tried");

    let refused = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect_err("busy");

    assert!(matches!(held, LockAttempt::Acquired(_)));
    assert_eq!(refused.code(), ErrorCode::SessionBusy, "{refused:?}");
    // One quest that stays says why inline, and has its issue too.
    assert_eq!(
        refused.to_error_object().message,
        format!(
            "1 quest not removed: {id}: another process uses its session {}",
            quest_sessions[0]
        )
    );
    assert_eq!(
        issues(&refused),
        [(
            IssueCode::SessionBusy,
            Some(serde_json::json!({ "quest_id": id }))
        )]
    );
    // `--force` stops only a run, so it offers no step.
    assert_eq!(refused.to_error_object().remediation, []);
    assert!(
        quest_sessions
            .iter()
            .all(|session| exists(&fixture, session))
    );
}

/// The arguments of `session remove` in the step a record's issue is expected to end with, for the ID
/// of the session whose record is unusable.
type Step = fn(&str) -> Option<String>;

/// Makes the text of a session record unusable.
type Unusable<'a> = &'a dyn Fn(String) -> String;

/// A session record that cannot be used may be one of the quest's, so the quest stays; every
/// record but one that a newer Pandra wrote gets the step that removes its session.
#[tokio::test]
async fn an_unreadable_session_record_refuses_the_quest() {
    let older_form = |text: String| {
        let mut record: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        record
            .as_object_mut()
            .expect("an object")
            .remove("added_instructions")
            .expect("the field");
        record.to_string()
    };
    let damaged = |_: String| "not JSON".to_owned();
    let newer = |text: String| {
        let mut record: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        record["version"] = 2.into();
        record.to_string()
    };
    let no_step: Step = |_| None;
    let removal: Step = |session| Some(format!("--force {session}"));
    let rows: [(&str, Unusable<'_>, Step); 3] = [
        ("damaged", &damaged, removal),
        ("older form", &older_form, removal),
        ("newer", &newer, no_step),
    ];
    for (row, unusable, expected_step) in rows {
        let fixture = fixture_with(&built("true")).await;
        let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
        let quest_sessions = sessions_of(&fixture, id);
        let file = fixture
            .data()
            .join(format!("sessions/{}/session.json", quest_sessions[0]));
        let text = fs::read_to_string(&file).expect("read the record");
        fs::write(&file, unusable(text)).expect("break the record");
        let sockets = TempDir::new();

        let refused = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::Yes)
            .await
            .expect_err("refused");

        assert_eq!(
            refused.code(),
            ErrorCode::RecordInvalid,
            "{row}: {refused:?}"
        );
        let found = issues(&refused);
        assert_eq!(
            found.iter().map(|(code, _)| *code).collect::<Vec<_>>(),
            [IssueCode::RecordInvalid, IssueCode::RecordInvalid],
            "{row}"
        );
        assert_eq!(
            found[0].1,
            Some(serde_json::json!({ "quest_id": id })),
            "{row}"
        );
        let record = found[1].1.as_ref().expect("the record's details");
        assert_eq!(record["path"], serde_json::json!(file), "{row}");
        let step = record["remediation"][0]["command"]
            .as_str()
            .and_then(|command| command.split_once(" session remove "))
            .map(|(_, arguments)| arguments.to_owned());
        assert_eq!(step, expected_step(&quest_sessions[0]), "{row}");
        let object = refused.to_error_object();
        assert_eq!(steps(&object), [], "{row}: the step is the record's");
        assert!(exists(&fixture, &quest_sessions[1]), "{row}");
        assert!(quest_dir(&fixture, id).is_dir(), "{row}");
    }
}

/// A session record that comes to be of an older form while the quest waits for the store lock
/// keeps the quest, and the error gives the step that removes its session.
#[tokio::test]
async fn a_record_of_an_older_form_found_under_the_store_lock_gives_its_step() {
    let fixture = fixture_with_quests(&[
        ("built", &command_only("true")),
        ("wrote", &one_step("plan", "writer")),
    ])
    .await;
    // The quest has no session, so its first wait for the store lock is its workspace's removal.
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    assert_eq!(sessions_of(&fixture, id), Vec::<String>::new());
    let mut wrote = recorded(&fixture, request("wrote")).await;
    drop(wrote.outcome.hold.take());
    let session = sessions_of(&fixture, wrote.id())[0].clone();
    let file = fixture
        .data()
        .join(format!("sessions/{session}/session.json"));
    let store = Store::open(fixture.context().dirs()).expect("open the store");
    let locks = store.lock_dir().expect("the lock directory");
    let store_lock = locks.store(|| {}).await.expect("the store lock");
    let events = Arc::new(Recorder::default());
    let cx = fixture
        .context()
        .with_events(Arc::<Recorder>::clone(&events));
    let sockets = TempDir::new();

    let (refused, ()) = tokio::join!(
        quest_rm_in(
            &cx,
            QuestRemoveRequest {
                quests: vec![id.to_string()],
                force: Force::No,
            },
            sockets.path(),
        ),
        async {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !events.events().iter().any(|event| {
                matches!(
                    event,
                    Event::LockWait {
                        lock: LockKind::Store
                    }
                )
            }) {
                assert!(
                    Instant::now() < deadline,
                    "the removal waits for the store lock"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let mut record: serde_json::Value =
                serde_json::from_slice(&fs::read(&file).expect("read the record")).expect("JSON");
            record
                .as_object_mut()
                .expect("an object")
                .remove("added_instructions")
                .expect("the field");
            fs::write(&file, record.to_string()).expect("write the record");
            drop(store_lock);
        }
    );

    let refused = refused.expect_err("refused");
    assert_eq!(refused.code(), ErrorCode::RecordInvalid, "{refused:?}");
    assert_eq!(
        steps(&refused.to_error_object()),
        [(
            Some(format!("pandra session remove --force {session}")),
            true
        )]
    );
    assert!(quest_dir(&fixture, id).is_dir());
}

/// Two quests refused by one session record that cannot be used name that record once.
#[tokio::test]
async fn quests_refused_by_one_record_name_it_once() {
    let fixture = fixture_with(&built("true")).await;
    let first = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let second = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let file = fixture.data().join(format!(
        "sessions/{}/session.json",
        sessions_of(&fixture, first)[0]
    ));
    fs::write(&file, "not JSON").expect("break the record");
    let sockets = TempDir::new();

    let refused = quest_rm(
        &fixture,
        sockets.path(),
        &[first.to_string(), second.to_string()],
        Force::Yes,
    )
    .await
    .expect_err("refused");

    let of_the_record: Vec<_> = issues(&refused)
        .into_iter()
        .filter(|(_, details)| {
            details
                .as_ref()
                .is_some_and(|details| details["path"] == serde_json::json!(file))
        })
        .collect();
    assert_eq!(of_the_record.len(), 1, "{:?}", issues(&refused));
}

#[tokio::test]
async fn a_worktree_with_work_refuses_the_quest_unless_forced() {
    let fixture = fixture_with(&built(COMMIT)).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let quest_sessions = sessions_of(&fixture, id);
    let sockets = TempDir::new();

    let refused = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect_err("protected");
    assert_eq!(refused.code(), ErrorCode::WorkspaceProtected, "{refused:?}");
    assert!(
        quest_sessions
            .iter()
            .all(|session| exists(&fixture, session))
    );
    assert!(own_directory(&fixture, id).is_dir());

    quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::Yes)
        .await
        .expect("forced");
    assert!(!own_directory(&fixture, id).exists());
    assert!(!branches(&fixture).contains(&format!("pandra/{}", id.short())));
}

/// A fixture whose guild has `built`, which commits in its workspace, and `wrote`, one step of a
/// member, and the ID of `built` ended in a worktree that holds its commit.
async fn worktree_with_work() -> (GuildFixture, QuestId) {
    let fixture = fixture_with_quests(&[
        ("built", &built(COMMIT)),
        ("wrote", &one_step("plan", "writer")),
    ])
    .await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    (fixture, id)
}

#[tokio::test]
async fn a_session_of_another_workspace_keeps_a_worktrees_protection() {
    let (fixture, id) = worktree_with_work().await;
    // Another quest's session works in a workspace of its own.
    let mut wrote = recorded(&fixture, request("wrote")).await;
    drop(wrote.outcome.hold.take());
    let other = wrote.id();
    assert_eq!(sessions_of(&fixture, other).len(), 1);
    let sockets = TempDir::new();

    let refused = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect_err("protected");

    assert_eq!(refused.code(), ErrorCode::WorkspaceProtected, "{refused:?}");
    assert!(
        sessions_of(&fixture, id)
            .iter()
            .all(|session| exists(&fixture, session))
    );
    assert!(quest_dir(&fixture, id).is_dir());
    assert!(quest_dir(&fixture, other).is_dir());
}

#[tokio::test]
async fn a_session_working_in_a_quests_worktree_lifts_its_protection() {
    let (fixture, id) = worktree_with_work().await;
    let sockets = TempDir::new();
    let switched = switch_from(
        &fixture.context(),
        sockets.path(),
        &sessions_of(&fixture, id)[0].parse().expect("an ID"),
    )
    .await;

    let removed = quest_rm(&fixture, sockets.path(), &[id.to_string()], Force::No)
        .await
        .expect("a session keeps the worktree");

    assert!(!removed.removed[0].workspace_removed);
    assert_eq!(
        removed
            .warnings
            .iter()
            .map(|warning| warning.code)
            .collect::<Vec<_>>(),
        [IssueCode::WorkspaceKept]
    );
    assert!(exists(&fixture, &switched.to_string()));
    assert!(own_directory(&fixture, id).is_dir());
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn an_unknown_quest_refuses_every_quest_before_anything_is_removed() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let sockets = TempDir::new();

    let refused = quest_rm(
        &fixture,
        sockets.path(),
        &[id.to_string(), "0".repeat(32)],
        Force::No,
    )
    .await
    .expect_err("unknown");

    assert_eq!(refused.code(), ErrorCode::QuestIdNotFound, "{refused:?}");
    assert!(quest_dir(&fixture, id).is_dir());
}

#[tokio::test]
async fn a_protected_quest_stays_while_the_others_go() {
    let fixture = fixture_with(&command_only(COMMIT)).await;
    let protected = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let free = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let sockets = TempDir::new();

    let refused = quest_rm(
        &fixture,
        sockets.path(),
        &[protected.to_string(), free.to_string()],
        Force::No,
    )
    .await
    .expect_err("one is protected");

    assert_eq!(refused.code(), ErrorCode::WorkspaceProtected, "{refused:?}");
    let refused = refused.to_error_object();
    assert_eq!(
        refused.details.expect("details")["removed"][0]["quest_id"],
        serde_json::json!(free)
    );
    let steps: Vec<String> = refused
        .remediation
        .iter()
        .map(|step| step.command.clone().unwrap_or_default())
        .collect();
    assert_eq!(steps.len(), 1);
    assert!(
        steps[0].ends_with(&format!("quest remove --force {protected}")),
        "{steps:?}"
    );
    assert!(quest_dir(&fixture, protected).is_dir());
    assert!(!quest_dir(&fixture, free).exists());
}

#[tokio::test]
async fn quests_that_stay_are_named_with_an_issue_each() {
    let fixture = fixture_with_quests(&[
        ("built", &built(COMMIT)),
        ("wrote", &one_step("plan", "writer")),
    ])
    .await;
    let protected = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let mut wrote = recorded(&fixture, request("wrote")).await;
    drop(wrote.outcome.hold.take());
    let busy = wrote.id();
    let held = sessions(&fixture)
        .try_lock_session(&sessions_of(&fixture, busy)[0].parse().expect("an ID"))
        .expect("tried");
    let sockets = TempDir::new();

    let refused = quest_rm(
        &fixture,
        sockets.path(),
        &[protected.to_string(), busy.to_string()],
        Force::No,
    )
    .await
    .expect_err("both stay");

    assert!(matches!(held, LockAttempt::Acquired(_)));
    assert_eq!(refused.code(), ErrorCode::WorkspaceProtected, "{refused:?}");
    assert_eq!(
        refused.to_error_object().message,
        format!("2 quests not removed: {protected}, {busy}")
    );
    assert_eq!(
        issues(&refused),
        [
            (
                IssueCode::WorkspaceProtected,
                Some(serde_json::json!({ "quest_id": protected }))
            ),
            (
                IssueCode::SessionBusy,
                Some(serde_json::json!({ "quest_id": busy }))
            ),
        ]
    );
    assert!(quest_dir(&fixture, protected).is_dir());
    assert!(quest_dir(&fixture, busy).is_dir());
}
