//! A quest whose record cannot be used: a full ID reaches its record in every quest command, and
//! only a record of an older form gets the step that removes the quest.

use std::fs;
use std::ops::ControlFlow;

use pandra_ops::{
    ListOutput, OpError, QuestListRequest, QuestLogForm, QuestLogLines, QuestLogsRequest,
    QuestRemoveRequest, QuestRequest, QuestStopRequest, QuestWaitRequest, WorkspaceChoice,
    quest_list, quest_logs, quest_rm_in, quest_stop_in, quest_wait,
};
use pandra_protocol::{CommandLine, ErrorCode, QuestId, QuestRemoveDocument, RemovedQuest};
use pandra_state::{Force, LockAttempt, Sessions};
use pandra_test_support::{GitFixture, TempDir};
use serde_json::{Value, json};
use tokio::net::UnixListener;

use super::commands::with_bash;
use super::record::{quest_dir, recorded, sessions_of};
use super::removal::{branches, built, command_only, ended, fixture_with, own_directory};
use super::resume::resumed;
use super::{quest_fixture, request};
use crate::common::guild::GuildFixture;
use crate::remove_unreadable::snapshot;

/// Makes the quest `id`'s record one of an older form: its `definition`, which `quest resume`
/// added, removed.
fn older_form(fixture: &GuildFixture, id: QuestId) {
    edit_record(fixture, id, |fields| {
        fields
            .as_object_mut()
            .expect("an object")
            .remove("definition");
    });
}

/// Rewrites the quest `id`'s record with `edit`.
fn edit_record(fixture: &GuildFixture, id: QuestId, edit: impl FnOnce(&mut Value)) {
    let path = quest_dir(fixture, id).join("quest.json");
    let mut fields: Value =
        serde_json::from_slice(&fs::read(&path).expect("the record")).expect("JSON");
    edit(&mut fields);
    fs::write(&path, fields.to_string()).expect("the record");
}

/// The step that removes the quest `id` whatever its record, with the fixture's configuration.
fn forced_step(fixture: &GuildFixture, id: QuestId) -> CommandLine {
    CommandLine::new([
        "pandra".to_owned(),
        "--config-file".to_owned(),
        fixture.config_file().display().to_string(),
        "quest".to_owned(),
        "remove".to_owned(),
        "--force".to_owned(),
        id.to_string(),
    ])
}

/// `quest wait` of `quest`, which must fail.
async fn wait_error(fixture: &GuildFixture, quest: String) -> OpError {
    quest_wait(
        &fixture.context(),
        QuestWaitRequest {
            quest,
            timeout: None,
            history: false,
        },
    )
    .await
    .expect_err("the quest cannot be waited for")
}

#[tokio::test]
async fn a_full_id_of_an_unusable_record_fails_every_quest_command() {
    let fixture = fixture_with(&command_only("true")).await;
    let older = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let newer = ended(&fixture, WorkspaceChoice::Generated).await.id();
    older_form(&fixture, older);
    edit_record(&fixture, newer, |fields| fields["version"] = 2.into());
    let cx = fixture.context();
    let sockets = TempDir::new();
    let path = quest_dir(&fixture, older).join("quest.json");
    let step = forced_step(&fixture, older);

    let errors = [
        ("quest wait", wait_error(&fixture, older.to_string()).await),
        (
            "quest stop",
            quest_stop_in(
                &cx,
                QuestStopRequest {
                    quests: vec![older.to_string()],
                },
                sockets.path(),
            )
            .await
            .expect_err("the quest cannot be stopped"),
        ),
        (
            "quest logs",
            quest_logs(
                &cx,
                &QuestLogsRequest {
                    quest: older.to_string(),
                    follow: false,
                    form: QuestLogForm::Lines(QuestLogLines::WithoutCommands),
                },
                &mut |_| ControlFlow::Continue(()),
            )
            .await
            .expect_err("the quest's output cannot be shown"),
        ),
    ];
    for (name, error) in &errors {
        assert_eq!(error.code(), ErrorCode::RecordInvalid, "{name}: {error:?}");
        assert!(
            error
                .to_error_object()
                .message
                .contains(&path.display().to_string()),
            "{name}: {error:?}"
        );
        assert!(error.offers(&step), "{name}: {error:?}");
    }
    let ran = resumed(&cx, older).await;
    let refusal = ran.error().expect("quest resume is refused");
    assert_eq!(refusal.code, ErrorCode::RecordInvalid, "{refusal:?}");
    assert!(
        refusal.message.contains(&path.display().to_string()),
        "{refusal:?}"
    );
    assert!(
        refusal
            .remediation
            .iter()
            .any(|offered| offered.command.as_deref() == Some(step.render().as_str())),
        "{refusal:?}"
    );

    let newer_error = wait_error(&fixture, newer.to_string()).await;
    assert_eq!(
        newer_error.code(),
        ErrorCode::RecordInvalid,
        "{newer_error:?}"
    );
    assert!(
        !newer_error.offers(&forced_step(&fixture, newer)),
        "{newer_error:?}"
    );

    let sessions = Sessions::open(cx.dirs()).expect("open the sessions");
    let LockAttempt::Acquired(lock) = sessions.try_lock_quest(&older).expect("try") else {
        panic!("the quest has ended, so its lock is free");
    };
    let held = wait_error(&fixture, older.to_string()).await;
    assert_eq!(held.code(), ErrorCode::RecordInvalid, "{held:?}");
    assert!(!held.offers(&step), "{held:?}");
    drop(lock);

    let short = wait_error(&fixture, older.short()).await;
    assert_eq!(short.code(), ErrorCode::QuestIdNotFound, "{short:?}");
}

/// `quest remove` of `quests` with `force`, its owners' sockets in a directory of its own.
async fn quest_rm(
    fixture: &GuildFixture,
    quests: &[String],
    force: Force,
) -> Result<QuestRemoveDocument, OpError> {
    let sockets = TempDir::new();
    quest_rm_in(
        &fixture.context(),
        QuestRemoveRequest {
            quests: quests.to_vec(),
            force,
        },
        sockets.path(),
    )
    .await
}

/// The lock file of the quest `id`.
fn lock_file(fixture: &GuildFixture, id: QuestId) -> std::path::PathBuf {
    fixture
        .data()
        .join("locks")
        .join(format!("quest-{id}.lock"))
}

/// The quest `name` of `fixture` run in `workspace`, which has ended once this returns.
async fn ended_quest(fixture: &GuildFixture, name: &str, workspace: WorkspaceChoice) -> QuestId {
    let mut ran = recorded(
        fixture,
        QuestRequest {
            workspace,
            ..request(name)
        },
    )
    .await;
    drop(ran.outcome.hold.take());
    ran.id()
}

/// The quest `id`'s lock, which the test holds as another process would.
fn hold(fixture: &GuildFixture, id: QuestId) -> pandra_state::QuestLock {
    let sessions = Sessions::open(fixture.context().dirs()).expect("open the sessions");
    let LockAttempt::Acquired(lock) = sessions.try_lock_quest(&id).expect("try") else {
        panic!("the quest has ended, so its lock is free");
    };
    lock
}

#[tokio::test]
async fn force_removes_only_the_quests_own_directory() {
    let fixture = quest_fixture().await;
    with_bash(&fixture);
    fixture.write_guild(&fixture.write_quests(&[
        ("built", &built("true")),
        ("made", &command_only("echo made > made.txt")),
        ("kept", &command_only("true")),
    ]));
    fixture.lock().await;
    GitFixture::open(&fixture.app()).commit_all("the guild");
    let worktree = ended_quest(&fixture, "built", WorkspaceChoice::Worktree).await;
    let made = ended_quest(&fixture, "made", WorkspaceChoice::Generated).await;
    let kept = ended_quest(&fixture, "kept", WorkspaceChoice::Generated).await;
    older_form(&fixture, worktree);
    older_form(&fixture, made);
    let worktree_sessions = sessions_of(&fixture, worktree);
    assert_eq!(
        worktree_sessions.len(),
        2,
        "a session for each step of writer"
    );
    let kept_before = (
        snapshot(&quest_dir(&fixture, kept)),
        snapshot(&own_directory(&fixture, kept)),
    );

    let document = quest_rm(
        &fixture,
        &[worktree.to_string(), made.to_string()],
        Force::Yes,
    )
    .await
    .expect("removed");

    assert_eq!(
        document.removed,
        [
            RemovedQuest {
                quest_id: worktree,
                name: None,
                workspace_removed: false,
            },
            RemovedQuest {
                quest_id: made,
                name: None,
                workspace_removed: false,
            },
        ]
    );
    assert_eq!(document.warnings, []);
    for id in [worktree, made] {
        assert!(!quest_dir(&fixture, id).exists(), "{id}");
        assert!(!lock_file(&fixture, id).exists(), "{id}");
    }
    assert_eq!(sessions_of(&fixture, worktree), worktree_sessions);
    let sessions = Sessions::open(fixture.context().dirs()).expect("open the sessions");
    for session in &worktree_sessions {
        let id = session.parse().expect("an ID");
        assert!(sessions.read(&id).expect("readable").is_some(), "{session}");
    }
    assert!(own_directory(&fixture, worktree).is_dir());
    assert!(
        branches(&fixture).contains(&format!("pandra/{}", worktree.short())),
        "{:?}",
        branches(&fixture)
    );
    assert_eq!(
        fs::read_to_string(own_directory(&fixture, made).join("made.txt")).expect("kept"),
        "made\n"
    );
    assert_eq!(
        (
            snapshot(&quest_dir(&fixture, kept)),
            snapshot(&own_directory(&fixture, kept)),
        ),
        kept_before
    );
    let listed = quest_list(
        &fixture.context(),
        QuestListRequest {
            all: true,
            all_guilds: true,
            output: ListOutput::default(),
        },
    )
    .expect("listed");
    assert_eq!(listed.warnings, []);
}

/// Damages the quest whose directory is at the path it is given.
type Damage<'a> = &'a dyn Fn(&std::path::Path);

#[tokio::test]
async fn a_damaged_quest_is_removed_by_force() {
    let fixture = fixture_with(&command_only("true")).await;
    let outside = TempDir::new();
    fs::write(outside.path().join("kept.txt"), "kept").expect("a file outside");
    let file_in_place = |dir: &std::path::Path| {
        fs::remove_dir_all(dir).expect("remove the directory");
        fs::write(dir, "planted").expect("a file in its place");
    };
    let rows: [(&str, Damage<'_>, bool); 4] = [
        (
            "not JSON",
            &|dir| fs::write(dir.join("quest.json"), "{").expect("damage"),
            true,
        ),
        ("a file in the directory's place", &file_in_place, true),
        (
            "a file in the directory's place, without a lock file",
            &file_in_place,
            false,
        ),
        (
            "a link in the directory's place",
            &|dir| {
                fs::remove_dir_all(dir).expect("remove the directory");
                std::os::unix::fs::symlink(outside.path(), dir).expect("a link in its place");
            },
            true,
        ),
    ];
    for (label, damage, with_lock) in rows {
        let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
        damage(&quest_dir(&fixture, id));
        if !with_lock {
            fs::remove_file(lock_file(&fixture, id)).expect("remove the lock file");
        }

        let error = quest_rm(&fixture, &[id.to_string()], Force::No)
            .await
            .expect_err(label);

        assert_eq!(error.code(), ErrorCode::RecordInvalid, "{label}: {error:?}");
        assert!(
            error.offers(&forced_step(&fixture, id)),
            "{label}: {error:?}"
        );
        assert_eq!(
            lock_file(&fixture, id).exists(),
            with_lock,
            "{label}: a refusal creates no lock file"
        );

        let document = quest_rm(&fixture, &[id.to_string()], Force::Yes)
            .await
            .unwrap_or_else(|error| panic!("{label}: {error:?}"));

        assert_eq!(
            document.removed,
            [RemovedQuest {
                quest_id: id,
                name: None,
                workspace_removed: false,
            }],
            "{label}"
        );
        assert!(
            fs::symlink_metadata(quest_dir(&fixture, id)).is_err(),
            "{label}"
        );
        assert!(!lock_file(&fixture, id).exists(), "{label}");
        assert_eq!(
            fs::read_to_string(outside.path().join("kept.txt"))
                .ok()
                .as_deref(),
            Some("kept"),
            "{label}: what a link points to stays"
        );
    }
}

#[tokio::test]
async fn other_unusable_quest_records_stay() {
    let fixture = fixture_with(&command_only("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    edit_record(&fixture, id, |fields| fields["version"] = 2.into());
    let before = snapshot(&fixture.data());

    for (name, force, held) in [
        ("forced", Force::Yes, false),
        ("not forced", Force::No, false),
        ("forced and held", Force::Yes, true),
    ] {
        let lock = held.then(|| hold(&fixture, id));
        let error = quest_rm(&fixture, &[id.to_string()], force)
            .await
            .expect_err(name);
        drop(lock);

        assert_eq!(error.code(), ErrorCode::RecordInvalid, "{name}: {error:?}");
        assert!(
            !error.offers(&forced_step(&fixture, id)),
            "{name}: {error:?}"
        );
        assert_eq!(snapshot(&fixture.data()), before, "{name}");
    }
}

#[tokio::test]
async fn a_quest_of_an_older_form_needs_force() {
    let fixture = fixture_with(&command_only("true")).await;
    let older = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let readable = ended(&fixture, WorkspaceChoice::Generated).await.id();
    older_form(&fixture, older);
    let older_before = snapshot(&quest_dir(&fixture, older));
    let readable_before = snapshot(&quest_dir(&fixture, readable));

    let short = quest_rm(&fixture, &[older.short(), readable.to_string()], Force::No)
        .await
        .expect_err("a short ID selects only readable records");
    assert_eq!(short.code(), ErrorCode::QuestIdNotFound, "{short:?}");
    assert_eq!(snapshot(&quest_dir(&fixture, older)), older_before);
    assert_eq!(snapshot(&quest_dir(&fixture, readable)), readable_before);

    let error = quest_rm(
        &fixture,
        &[older.to_string(), readable.to_string()],
        Force::No,
    )
    .await
    .expect_err("the older form needs --force");

    assert_eq!(error.code(), ErrorCode::RecordInvalid, "{error:?}");
    let record = quest_dir(&fixture, older).join("quest.json");
    assert!(
        error
            .to_error_object()
            .message
            .contains(&record.display().to_string()),
        "{error:?}"
    );
    assert!(error.offers(&forced_step(&fixture, older)), "{error:?}");
    assert_eq!(
        error.to_error_object().details.expect("details")["removed"],
        json!([{ "quest_id": readable, "name": "built", "workspace_removed": true }])
    );
    assert_eq!(snapshot(&quest_dir(&fixture, older)), older_before);
    assert!(!quest_dir(&fixture, readable).exists());
}

#[tokio::test]
async fn a_held_quest_of_an_older_form_is_busy() {
    let fixture = fixture_with(&command_only("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    older_form(&fixture, id);
    let before = snapshot(&quest_dir(&fixture, id));
    let _lock = hold(&fixture, id);

    for force in [Force::Yes, Force::No] {
        let error = quest_rm(&fixture, &[id.to_string()], force)
            .await
            .expect_err("another process holds the quest");

        assert_eq!(error.code(), ErrorCode::QuestBusy, "{force:?}: {error:?}");
        assert_eq!(error.to_error_object().remediation, [], "{force:?}");
        assert_eq!(snapshot(&quest_dir(&fixture, id)), before, "{force:?}");
    }
}

#[tokio::test]
async fn the_record_read_under_the_quests_lock_decides() {
    let fixture = fixture_with(&command_only("true")).await;
    let changed = ended(&fixture, WorkspaceChoice::Generated).await.id();
    older_form(&fixture, changed);
    // A quest whose lock the test holds as its owner would, listening on the socket its record
    // names, so the removal asks it to stop after every QUEST was selected.
    let mut running = recorded(&fixture, request("built")).await;
    let running_id = running.id();
    let hold = running.outcome.hold.take().expect("the quest's lock");
    let record: Value = serde_json::from_slice(
        &fs::read(quest_dir(&fixture, running_id).join("quest.json")).expect("the record"),
    )
    .expect("JSON");
    let socket = std::path::PathBuf::from(record["socket"].as_str().expect("a socket"));
    let fallback_root = socket
        .parent()
        .and_then(std::path::Path::parent)
        .expect("the socket's directory")
        .to_path_buf();
    let listener = UnixListener::bind(&socket).expect("a listener");
    let before = snapshot(&quest_dir(&fixture, changed));
    let cx = fixture.context();

    let (removal, ()) = tokio::join!(
        quest_rm_in(
            &cx,
            QuestRemoveRequest {
                quests: vec![running_id.to_string(), changed.to_string()],
                force: Force::Yes,
            },
            &fallback_root,
        ),
        async {
            let (connection, _) = listener.accept().await.expect("asked to stop");
            // Another Pandra rewrites the record selected as of an older form into one of a
            // newer version, which `--force` never removes, then the owner ends.
            edit_record(&fixture, changed, |fields| fields["version"] = 2.into());
            drop(hold);
            drop(connection);
        },
    );

    let error = removal.expect_err("the newer version stays");
    assert_eq!(error.code(), ErrorCode::RecordInvalid, "{error:?}");
    assert!(!error.offers(&forced_step(&fixture, changed)), "{error:?}");
    assert_eq!(
        error.to_error_object().details.expect("details")["removed"],
        json!([{ "quest_id": running_id, "name": "built", "workspace_removed": true }])
    );
    assert_ne!(
        snapshot(&quest_dir(&fixture, changed)),
        before,
        "the record was rewritten"
    );
    assert!(quest_dir(&fixture, changed).join("quest.json").is_file());
}

/// Puts the bytes `record` back in the place of a quest's record when asked, as another Pandra
/// that repairs it while the person reads the question; then answers yes.
#[derive(Debug)]
struct RepairsAQuest {
    path: std::path::PathBuf,
    record: Vec<u8>,
}

impl pandra_ops::Prompter for RepairsAQuest {
    fn ask(&self, _: &pandra_ops::Question) -> Result<pandra_ops::Answer, pandra_ops::PromptError> {
        fs::write(&self.path, &self.record).expect("repair the record");
        Ok(pandra_ops::Answer::Yes)
    }
}

/// The `quest_kept` warnings of `document`, each as its message and the command of its step.
fn kept_steps(document: &pandra_protocol::SessionPruneDocument) -> Vec<(String, Option<String>)> {
    document
        .warnings
        .iter()
        .filter(|warning| warning.code == pandra_protocol::IssueCode::QuestKept)
        .map(|warning| {
            let step = warning
                .details
                .as_ref()
                .and_then(|details| details["remediation"][0]["command"].as_str())
                .map(str::to_owned);
            (warning.message.clone(), step)
        })
        .collect()
}

#[tokio::test]
async fn session_prune_removes_quest_records_of_an_older_form() {
    // An older quest `A`, an older quest `B` that another process holds, and an ended quest `C`.
    {
        let fixture = fixture_with(&command_only("true")).await;
        let a = ended(&fixture, WorkspaceChoice::Generated).await.id();
        let b = ended(&fixture, WorkspaceChoice::Generated).await.id();
        let c = ended(&fixture, WorkspaceChoice::Generated).await.id();
        older_form(&fixture, a);
        older_form(&fixture, b);
        let _held = hold(&fixture, b);

        let document = pandra_ops::session::session_prune(&fixture.yes())
            .await
            .expect("pruned");

        assert!(fs::symlink_metadata(quest_dir(&fixture, a)).is_err());
        assert!(!lock_file(&fixture, a).exists());
        assert!(!quest_dir(&fixture, c).exists());
        assert!(quest_dir(&fixture, b).join("quest.json").is_file());
        let kept = kept_steps(&document);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(kept[0].0.contains(&b.to_string()), "{kept:?}");
        assert_eq!(kept[0].1, Some(forced_step(&fixture, b).render()));
    }
    // A damaged quest record keeps every quest, the older one included.
    {
        let fixture = fixture_with(&command_only("true")).await;
        let a = ended(&fixture, WorkspaceChoice::Generated).await.id();
        let c = ended(&fixture, WorkspaceChoice::Generated).await.id();
        let d = ended(&fixture, WorkspaceChoice::Generated).await.id();
        older_form(&fixture, a);
        let damaged = quest_dir(&fixture, d).join("quest.json");
        fs::write(&damaged, "not json").expect("damage the record");
        let before = snapshot(&fixture.data().join("quests"));

        let document = pandra_ops::session::session_prune(&fixture.yes())
            .await
            .expect("pruned");

        assert_eq!(snapshot(&fixture.data().join("quests")), before);
        assert!(quest_dir(&fixture, c).is_dir());
        let kept = kept_steps(&document);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(kept[0].0.contains("cannot be listed"), "{kept:?}");
        assert!(
            kept[0].0.contains(&damaged.display().to_string()),
            "{kept:?}"
        );
        assert_eq!(kept[0].1, Some(forced_step(&fixture, d).render()));
    }
    // An older quest that another Pandra repairs while the question is open stays.
    {
        let fixture = fixture_with(&command_only("true")).await;
        let a = ended(&fixture, WorkspaceChoice::Generated).await.id();
        let path = quest_dir(&fixture, a).join("quest.json");
        let record = fs::read(&path).expect("the record");
        older_form(&fixture, a);
        let options = pandra_ops::ContextOptions {
            interaction: pandra_ops::Interaction::Terminal,
            confirmations: pandra_ops::Confirmations::Ask,
            ..pandra_ops::ContextOptions::default()
        };
        let cx = fixture
            .context_with(options, &[])
            .with_prompter(std::sync::Arc::new(RepairsAQuest {
                path: path.clone(),
                record: record.clone(),
            }));

        let outcome = pandra_ops::session::session_prune_outcome(&cx)
            .await
            .expect("pruned");

        assert_eq!(
            outcome.answer,
            pandra_ops::session::PruneAnswer::Accepted { quests: 0 }
        );
        assert_eq!(fs::read(&path).expect("the record stays"), record);
    }
    // An older quest that another process holds, alone, without a terminal or `--yes`.
    {
        let fixture = fixture_with(&command_only("true")).await;
        let b = ended(&fixture, WorkspaceChoice::Generated).await.id();
        older_form(&fixture, b);
        let _held = hold(&fixture, b);
        let options = pandra_ops::ContextOptions {
            interaction: pandra_ops::Interaction::NonInteractive,
            confirmations: pandra_ops::Confirmations::Ask,
            ..pandra_ops::ContextOptions::default()
        };

        let document = pandra_ops::session::session_prune(&fixture.context_with(options, &[]))
            .await
            .expect("nothing to ask");

        assert!(quest_dir(&fixture, b).join("quest.json").is_file());
        let kept = kept_steps(&document);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(kept[0].0.contains(&b.to_string()), "{kept:?}");
        assert_eq!(kept[0].1, Some(forced_step(&fixture, b).render()));
    }
}

/// A directory at an older quest's lock path, which `quest remove --force` cannot take either.
#[tokio::test]
async fn an_older_quest_whose_lock_cannot_be_tried_gets_no_step() {
    let fixture = fixture_with(&command_only("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    older_form(&fixture, id);
    fs::remove_file(lock_file(&fixture, id)).expect("remove the lock file");
    fs::create_dir(lock_file(&fixture, id)).expect("a directory in its place");

    let document = pandra_ops::session::session_prune(&fixture.yes())
        .await
        .expect("pruned");

    assert!(quest_dir(&fixture, id).join("quest.json").is_file());
    let kept = kept_steps(&document);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0].0.contains(&id.to_string()), "{kept:?}");
    assert_eq!(kept[0].1, None);
}
