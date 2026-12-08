//! `quest inspect`: one quest's record, state, and step, read without changing anything, and its
//! history read as `quest wait` reads it.

use std::fs;

use pandra_fs::remove_tree;
use pandra_ops::{
    ContextOptions, GuildOptions, QuestInspectRequest, guild_list, quest_inspect, quest_wait,
};
use pandra_protocol::{CommandLine, ErrorCode, QuestEvent, QuestOutcome, RecordedQuestEvent};
use pandra_test_support::{Reply, TempDir};
use serde_json::json;

use super::history::{CHECKED, checked_fixture, wait};
use super::{checks_fixture, commands, list, quest, quest_fixture, request};

fn inspect(quest: &str) -> QuestInspectRequest {
    QuestInspectRequest {
        quest: quest.to_owned(),
        history: true,
    }
}

#[tokio::test]
async fn inspect_shows_an_ended_quest_s_record_and_end() {
    let fixture = quest_fixture().await;
    let id = list::id(0x42);
    let record = list::ours(&fixture, id, 3);
    drop(list::create(&fixture, &record, &list::two_attempts(id)));

    let document = quest_inspect(
        &fixture.context(),
        QuestInspectRequest {
            history: false,
            ..inspect(&id.short())
        },
    )
    .await
    .expect("the quest");

    assert_eq!(document.quest.quest_id, id);
    assert_eq!(document.quest.name, "change");
    assert_eq!(document.quest.guild, record.guild);
    assert_eq!(document.quest.started_at, record.started_at);
    assert_eq!(document.workspace, "/nonexistent/app");
    assert_eq!(document.quest.step.as_deref(), Some("release-note"));
    assert!(!document.quest.running);
    assert_eq!(document.quest.outcome, Some(QuestOutcome::Interrupted));
    assert_eq!(document.history, None);
}

#[tokio::test]
async fn inspect_and_wait_give_the_same_history() {
    let fixture = checked_fixture().await;
    let mut ran = quest(&fixture.context(), request("change")).await;
    let id = ran
        .outcome
        .result
        .quest_id
        .expect("the quest's ID")
        .to_string();
    drop(ran.outcome.hold.take());

    let waited = quest_wait(&fixture.context(), wait(&id))
        .await
        .expect("the quest")
        .document;
    let inspected = quest_inspect(&fixture.context(), inspect(&id))
        .await
        .expect("the quest");

    assert!(
        waited
            .history
            .as_ref()
            .is_some_and(|turns| turns.len() == 4)
    );
    assert_eq!(inspected.history, waited.history);
}

#[tokio::test]
async fn inspect_shows_a_running_quest() {
    let fixture = quest_fixture().await;
    let id = list::id(0x43);
    let line = |event: QuestEvent| {
        serde_json::to_string(&RecordedQuestEvent {
            event,
            recorded_at: "2026-11-28T06:12:04Z".parse().expect("a time"),
        })
        .expect("JSON")
    };
    let lines = [
        line(QuestEvent::Quest {
            name: "change".to_owned(),
            id,
            attempt: 1,
            workspace: "/nowhere/app".to_owned(),
        }),
        line(QuestEvent::Step {
            step: "review".to_owned(),
            check_of: Some("implement".to_owned()),
            member: Some("writer".to_owned()),
            run: None,
            turn: 1,
        }),
    ];
    let _hold = list::create(&fixture, &list::ours(&fixture, id, 1), &lines);

    let document = quest_inspect(&fixture.context(), inspect(&id.to_string()))
        .await
        .expect("the quest");

    assert!(document.quest.running);
    assert_eq!(document.quest.step.as_deref(), Some("implement"));
    assert_eq!(
        (
            document.quest.outcome,
            document.quest.exit_code,
            &document.usage,
            &document.answer,
            &document.error
        ),
        (None, None, &None, &None, &None)
    );
}

#[tokio::test]
async fn inspect_gives_the_end_quest_wait_gives() {
    let failing = CHECKED.replacen(
        "member = \"writer\"\n",
        "member = \"writer\"\nmax-retries = 0\n",
        1,
    );
    let refusing = || {
        Reply::Structured(json!({
            "approved": false,
            "findings": [{"priority": 1, "message": "Rename x."}],
            "notes": "",
        }))
    };
    let rows = [
        ("completed", checked_fixture().await, None, Some("Fixed.")),
        (
            "failed",
            checks_fixture(&[("Style: Draft.", refusing())], "change", &failing, &[]).await,
            Some(ErrorCode::QuestChecksFailed),
            None,
        ),
    ];
    for (label, fixture, code, text) in rows {
        let mut ran = quest(&fixture.context(), request("change")).await;
        let id = ran
            .outcome
            .result
            .quest_id
            .expect("the quest's ID")
            .to_string();
        drop(ran.outcome.hold.take());

        let waited = quest_wait(&fixture.context(), wait(&id))
            .await
            .expect("the quest")
            .document;
        let inspected = quest_inspect(&fixture.context(), inspect(&id))
            .await
            .expect("the quest");

        assert_eq!(
            (
                inspected.quest.outcome,
                inspected.quest.exit_code,
                &inspected.usage,
                &inspected.answer,
                &inspected.error,
            ),
            (
                waited.outcome,
                waited.exit_code,
                &waited.usage,
                &waited.answer,
                &waited.error,
            ),
            "{label}"
        );
        assert!(inspected.usage.is_some(), "{label}");
        assert_eq!(
            inspected.error.as_ref().map(|error| error.code),
            code,
            "{label}"
        );
        let answered = inspected.answer.and_then(|answer| answer.text);
        assert_eq!(answered.as_deref(), text, "{label}");
    }
}

#[tokio::test]
async fn inspect_on_fresh_state_creates_nothing() {
    let fixture = quest_fixture().await;
    let data = fixture.data();
    assert!(!data.exists(), "a fresh fixture has no data directory");

    let error = quest_inspect(&fixture.context(), inspect("abcd"))
        .await
        .expect_err("no quest");

    assert_eq!(error.code(), ErrorCode::QuestIdNotFound);
    assert!(!data.exists(), "{}", data.display());
}

#[tokio::test]
async fn a_quest_s_name_gets_the_step_that_shows_its_definition() {
    let fixture = quest_fixture().await;
    fixture.lock().await;
    let broken = quest_fixture().await;
    fs::write(broken.app().join("pandra-guild.lock"), "not = [toml").expect("write the lockfile");
    let elsewhere = TempDir::new();
    let ceiling = elsewhere.path().to_str().expect("UTF-8");
    let nowhere = elsewhere.path().join("data");
    let missing = nowhere.to_str().expect("UTF-8");
    let named = "is the name of a quest of";
    let plain = "no quest has the ID or prefix change";
    let step = [CommandLine::new([
        "pandra".to_owned(),
        "--config-file".to_owned(),
        fixture.config_file().display().to_string(),
        "guild".to_owned(),
        "list".to_owned(),
        "--json".to_owned(),
    ])
    .render()];
    // Each row: what it shows, the context, the argument, what the message holds, and the steps.
    let rows = [
        (
            "a quest's name",
            fixture.context(),
            "change",
            named,
            &step[..],
        ),
        (
            "no quest's name",
            fixture.context(),
            "nosuch",
            "no quest has the ID or prefix nosuch",
            &[],
        ),
        (
            "no guild file",
            fixture.context_in(
                elsewhere.path(),
                ContextOptions::default(),
                &[("GIT_CEILING_DIRECTORIES", ceiling)],
            ),
            "change",
            plain,
            &[],
        ),
        ("a broken lockfile", broken.context(), "change", named, &[]),
        (
            "no data directory",
            fixture.context_with(ContextOptions::default(), &[("XDG_DATA_HOME", missing)]),
            "change",
            named,
            &step[..],
        ),
    ];
    for (label, cx, argument, message, steps) in rows {
        let error = quest_inspect(&cx, inspect(argument))
            .await
            .expect_err("no quest");

        assert_eq!(error.code(), ErrorCode::QuestIdNotFound, "{label}");
        let object = error.to_error_object();
        assert!(
            object.message.contains(message),
            "{label}: {}",
            object.message
        );
        assert_eq!(commands(&object), steps, "{label}");
    }
    assert!(!nowhere.exists(), "{}", nowhere.display());
}

#[tokio::test]
async fn the_step_for_a_quest_s_name_runs_where_it_is_given() {
    let fixture = quest_fixture().await;
    fixture.lock().await;
    // A store that cannot be opened for writing: its `tmp` is a file.
    let tmp = fixture.data().join("tmp");
    remove_tree(&tmp).expect("remove the store's tmp");
    fs::write(&tmp, "").expect("write a file in its place");

    let error = quest_inspect(&fixture.context(), inspect("change"))
        .await
        .expect_err("no quest");

    assert_eq!(commands(&error.to_error_object()).len(), 1);
    guild_list(&fixture.context(), &GuildOptions::default())
        .await
        .expect("the step's command runs");
}

#[tokio::test]
async fn a_step_event_that_names_no_step_is_record_invalid() {
    let fixture = quest_fixture().await;
    let id = list::id(0x44);
    let line = serde_json::to_string(&RecordedQuestEvent {
        event: QuestEvent::Step {
            step: "Not a step".to_owned(),
            check_of: None,
            member: None,
            run: Some("true".to_owned()),
            turn: 1,
        },
        recorded_at: "2026-11-28T06:12:04Z".parse().expect("a time"),
    })
    .expect("JSON");
    drop(list::create(
        &fixture,
        &list::ours(&fixture, id, 1),
        &[line],
    ));

    let error = quest_inspect(&fixture.context(), inspect(&id.to_string()))
        .await
        .expect_err("an invalid output");

    assert_eq!(error.code(), ErrorCode::RecordInvalid);
}
