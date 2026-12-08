//! `quest list`: which quests a listing holds, in what order, what it reads of each, and what it
//! warns about, from records, locks, and output files written as a quest's owner writes them.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use pandra_ops::{ContextOptions, ListOutput, QuestListRequest, quest_list};
use pandra_protocol::{
    CommandLine, ErrorCode, ErrorObject, FinalAnswer, IssueCode, Origin, QuestEvent, QuestId,
    QuestListDocument, QuestOutcome, QuestResult, RecordedQuestEvent, Tagged, Timestamp, Usage,
};
use pandra_state::testing::quest_record;
use pandra_state::{QuestLock, QuestRecord};
use pandra_test_support::skip_as_root;
use serde_json::{Value, json};

use crate::common::guild::GuildFixture;

use super::{commands, quest_fixture};

const RUNNING: QuestListRequest = QuestListRequest {
    all: false,
    all_guilds: false,
    output: ListOutput {
        quiet: false,
        json: false,
    },
};

const ALL: QuestListRequest = QuestListRequest {
    all: true,
    all_guilds: false,
    output: ListOutput {
        quiet: false,
        json: false,
    },
};

pub(super) fn id(byte: u8) -> QuestId {
    QuestId::from_random_bytes([byte; 16])
}

/// The identity of the fixture's guild file, which lies in no linked worktree: its path.
fn identity(fixture: &GuildFixture) -> String {
    fs::canonicalize(fixture.app())
        .expect("canonical")
        .join("pandra-guild.toml")
        .to_str()
        .expect("UTF-8")
        .to_owned()
}

/// The record of the quest `id`, carried out from `guild` with the identity `identity`, which got
/// its ID `minute` minutes after the epoch.
fn record(id: QuestId, guild: &str, identity: &str, minute: u64) -> QuestRecord {
    QuestRecord {
        guild: guild.to_owned(),
        guild_identity: identity.to_owned(),
        started_at: Timestamp::from_system_time(
            SystemTime::UNIX_EPOCH + Duration::from_secs(60 * minute),
        ),
        ..quest_record(id)
    }
}

/// The fixture's quest `id`, which got its ID `minute` minutes after the epoch.
pub(super) fn ours(fixture: &GuildFixture, id: QuestId, minute: u64) -> QuestRecord {
    let identity = identity(fixture);
    record(id, &identity, &identity, minute)
}

/// Creates the quest `record` with `lines` as its output; it runs while the lock returned is held
/// and has ended once it is dropped.
pub(super) fn create(fixture: &GuildFixture, record: &QuestRecord, lines: &[String]) -> QuestLock {
    let mut created = fixture
        .open_sessions()
        .create_quest(record, "")
        .expect("create");
    for line in lines {
        writeln!(created.events, "{line}").expect("write the line");
    }
    created.lock
}

/// `event` as its quest keeps it, at a fixed time.
fn line(event: &QuestEvent) -> String {
    serde_json::to_string(&RecordedQuestEvent {
        event: event.clone(),
        recorded_at: "2026-11-19T06:10:03Z".parse().expect("a time"),
    })
    .expect("JSON")
}

/// The `step` event of a command step, or of a check of the step `check_of`.
fn step(name: &str, check_of: Option<&str>) -> String {
    line(&QuestEvent::Step {
        step: name.to_owned(),
        check_of: check_of.map(str::to_owned),
        member: None,
        run: Some("sleep 1".to_owned()),
        turn: 1,
    })
}

fn result(outcome: QuestOutcome, exit_code: i32) -> String {
    line(&QuestEvent::Result(QuestResult {
        quest_id: None,
        outcome,
        exit_code,
        usage: Usage {
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: None,
            cost_usd: None,
        },
    }))
}

/// The output of the quest `id` that failed its first attempt on `implement`'s checks, and whose
/// second attempt's owner died on `release-note`.
pub(super) fn two_attempts(id: QuestId) -> Vec<String> {
    let attempt = |attempt| {
        line(&QuestEvent::Quest {
            name: "change".to_owned(),
            id,
            attempt,
            workspace: "/nowhere/app".to_owned(),
        })
    };
    let failed = QuestEvent::Error(Tagged {
        step: None,
        event: ErrorObject {
            code: ErrorCode::QuestChecksFailed,
            origin: Origin::Pandra,
            message: "the checks of step implement still ask for changes".to_owned(),
            issues: Vec::new(),
            details: None,
            remediation: Vec::new(),
        },
    });
    vec![
        attempt(1),
        step("implement", None),
        line(&failed),
        result(QuestOutcome::Failed, 1),
        attempt(2),
        step("release-note", None),
    ]
}

/// The output of the quest `id` whose first attempt's owner died after it wrote the quest's
/// answer and before its `result`, and whose second attempt's owner died on `implement`.
pub(super) fn answered_then_resumed(id: QuestId) -> Vec<String> {
    let attempt = |attempt| {
        line(&QuestEvent::Quest {
            name: "change".to_owned(),
            id,
            attempt,
            workspace: "/nowhere/app".to_owned(),
        })
    };
    let answer = QuestEvent::Answer(Tagged {
        step: None,
        event: FinalAnswer {
            text: Some("Done.".to_owned()),
            data: None,
        },
    });
    vec![
        attempt(1),
        step("release-note", None),
        line(&answer),
        attempt(2),
        step("implement", None),
    ]
}

/// The `quest` event of the quest `id`'s first attempt.
fn first_attempt(id: QuestId) -> String {
    line(&QuestEvent::Quest {
        name: "change".to_owned(),
        id,
        attempt: 1,
        workspace: "/nowhere/app".to_owned(),
    })
}

/// The output of the quest `id` whose step `plan` asked the user, as the quest keeps it: the
/// turn, its answer, the `ask_user` event, the quest's answer `QUESTION`, and an `input_required`
/// result with 42 input tokens.
pub(super) fn waiting(id: QuestId) -> Vec<String> {
    let answer = |step: Option<&str>| {
        line(&QuestEvent::Answer(Tagged {
            step: step.map(str::to_owned),
            event: FinalAnswer {
                text: Some("QUESTION".to_owned()),
                data: None,
            },
        }))
    };
    vec![
        first_attempt(id),
        step("plan", None),
        answer(Some("plan")),
        line(&QuestEvent::AskUser {
            step: "plan".to_owned(),
        }),
        answer(None),
        line(&QuestEvent::Result(QuestResult {
            quest_id: Some(id),
            outcome: QuestOutcome::InputRequired,
            exit_code: 0,
            usage: Usage {
                input_tokens: Some(42),
                output_tokens: None,
                cached_input_tokens: None,
                cost_usd: None,
            },
        })),
    ]
}

/// What a resume of the waiting quest `id` writes when it is interrupted after its take-over and
/// before the answer's turn: its `quest` event of the same attempt, its error, and its result.
pub(super) fn stopped_take_over(id: QuestId) -> Vec<String> {
    let interrupted = QuestEvent::Error(Tagged {
        step: None,
        event: ErrorObject {
            code: ErrorCode::Interrupted,
            origin: Origin::Pandra,
            message: "interrupted".to_owned(),
            issues: Vec::new(),
            details: None,
            remediation: Vec::new(),
        },
    });
    vec![
        first_attempt(id),
        line(&interrupted),
        result(QuestOutcome::Interrupted, 130),
    ]
}

/// What the answer's turn of the waiting quest `id` writes before its owner is killed: its
/// `quest` event and the waiting step's `step` event.
pub(super) fn killed_answer(id: QuestId) -> Vec<String> {
    vec![first_attempt(id), step("plan", None)]
}

/// A file of the quest `id`'s directory.
pub(super) fn quest_file(fixture: &GuildFixture, id: QuestId, name: &str) -> PathBuf {
    fixture
        .data()
        .join("quests")
        .join(id.to_string())
        .join(name)
}

fn list(fixture: &GuildFixture, request: QuestListRequest) -> QuestListDocument {
    quest_list(&fixture.context(), request).expect("listed")
}

fn ids(document: &QuestListDocument) -> Vec<QuestId> {
    document.quests.iter().map(|quest| quest.quest_id).collect()
}

/// Each listed quest's step and status.
type Status = (
    QuestId,
    Option<String>,
    bool,
    Option<QuestOutcome>,
    Option<i32>,
);

fn statuses(document: &QuestListDocument) -> Vec<Status> {
    document
        .quests
        .iter()
        .map(|quest| {
            (
                quest.quest_id,
                quest.step.clone(),
                quest.running,
                quest.outcome,
                quest.exit_code,
            )
        })
        .collect()
}

/// The warnings' codes and the files they name, by file.
fn warned(document: &QuestListDocument) -> Vec<(IssueCode, Option<String>)> {
    let warned = document
        .warnings
        .iter()
        .map(|issue| {
            let path = issue
                .details
                .as_ref()
                .map(|details| details["path"].as_str().expect("a path").to_owned());
            (issue.code, path)
        })
        .collect();
    by_file(warned)
}

fn named(code: IssueCode, path: &Path) -> (IssueCode, Option<String>) {
    (code, Some(path.to_str().expect("UTF-8").to_owned()))
}

/// `warnings` by the file each names, as [`warned`] gives them.
fn by_file(mut warnings: Vec<(IssueCode, Option<String>)>) -> Vec<(IssueCode, Option<String>)> {
    warnings.sort_by_key(|(_, path)| path.clone());
    warnings
}

#[tokio::test]
async fn lists_the_running_quests_of_the_repository_newest_first() {
    let fixture = quest_fixture().await;
    let identity = identity(&fixture);
    // Started in an order that is neither the IDs' nor its reverse.
    let _newest = create(&fixture, &ours(&fixture, id(2), 3), &[]);
    let _oldest = create(&fixture, &ours(&fixture, id(1), 1), &[]);
    // Carried out in a worktree since removed: its path is only compared.
    let removed = record(id(3), "/removed/worktree/pandra-guild.toml", &identity, 2);
    let _between = create(&fixture, &removed, &[]);
    // Another repository's guild file once lay at this guild's path.
    let other = record(id(4), &identity, "/elsewhere/pandra-guild.toml", 0);
    let _other = create(&fixture, &other, &[]);
    drop(create(&fixture, &ours(&fixture, id(5), 5), &[]));

    let running = list(&fixture, RUNNING);
    let every_guild = list(
        &fixture,
        QuestListRequest {
            all: false,
            all_guilds: true,
            output: ListOutput {
                quiet: false,
                json: false,
            },
        },
    );

    assert_eq!(ids(&running), [id(2), id(3), id(1)]);
    assert_eq!(
        running.quests[1].guild,
        "/removed/worktree/pandra-guild.toml"
    );
    assert_eq!(ids(&every_guild), [id(2), id(3), id(1), id(4)]);
    assert_eq!(running.warnings, []);
}

/// The profile a quest ran with comes from its record, which the guild file cannot change.
#[tokio::test]
async fn a_quest_shows_its_recorded_profile() {
    let fixture = quest_fixture().await;
    let _profiled = create(
        &fixture,
        &QuestRecord {
            profile: Some("cross-review".parse().expect("a profile name")),
            ..ours(&fixture, id(2), 2)
        },
        &[],
    );
    let _plain = create(&fixture, &ours(&fixture, id(1), 1), &[]);

    let listed = list(&fixture, RUNNING);

    let profiles: Vec<(QuestId, Option<&str>)> = listed
        .quests
        .iter()
        .map(|quest| (quest.quest_id, quest.profile.as_deref()))
        .collect();
    assert_eq!(profiles, [(id(2), Some("cross-review")), (id(1), None)]);
}

#[tokio::test]
async fn a_quest_shows_the_step_it_is_on() {
    let fixture = quest_fixture().await;
    let _command = create(
        &fixture,
        &ours(&fixture, id(3), 3),
        &[
            step("implement", None),
            step("wait", None),
            result(QuestOutcome::Completed, 0),
        ],
    );
    let _check = create(
        &fixture,
        &ours(&fixture, id(2), 2),
        &[step("style", Some("implement"))],
    );
    let _starting = create(&fixture, &ours(&fixture, id(1), 1), &[]);

    let listed = list(&fixture, RUNNING);

    assert_eq!(
        statuses(&listed),
        [
            (id(3), Some("wait".to_owned()), true, None, None),
            (id(2), Some("implement".to_owned()), true, None, None),
            (id(1), None, true, None, None),
        ]
    );
}

#[tokio::test]
async fn an_ended_quest_reads_its_outcome_and_one_without_a_result_is_interrupted() {
    let fixture = quest_fixture().await;
    drop(create(
        &fixture,
        &ours(&fixture, id(3), 3),
        &[step("implement", None), result(QuestOutcome::Failed, 1)],
    ));
    drop(create(
        &fixture,
        &ours(&fixture, id(2), 2),
        &[step("implement", None)],
    ));
    drop(create(
        &fixture,
        &ours(&fixture, id(1), 1),
        &["not an event".to_owned()],
    ));
    let all = list(&fixture, ALL);
    let running = list(&fixture, RUNNING);

    assert_eq!(
        statuses(&all),
        [
            (
                id(3),
                Some("implement".to_owned()),
                false,
                Some(QuestOutcome::Failed),
                Some(1)
            ),
            (
                id(2),
                Some("implement".to_owned()),
                false,
                Some(QuestOutcome::Interrupted),
                None
            ),
        ]
    );
    assert_eq!(statuses(&running), []);
    assert_eq!(
        running.warnings,
        [],
        "an ended quest's output is not warned about"
    );
}

#[tokio::test]
async fn a_quest_that_waits_for_the_user_is_listed_without_all() {
    let fixture = quest_fixture().await;
    drop(create(&fixture, &ours(&fixture, id(1), 1), &waiting(id(1))));
    drop(create(
        &fixture,
        &ours(&fixture, id(2), 2),
        &[waiting(id(2)), vec![first_attempt(id(2))]].concat(),
    ));
    drop(create(
        &fixture,
        &ours(&fixture, id(3), 3),
        &[step("plan", None), result(QuestOutcome::Completed, 0)],
    ));
    drop(create(
        &fixture,
        &ours(&fixture, id(4), 4),
        &[waiting(id(4)), killed_answer(id(4))].concat(),
    ));
    // Interrupted with an answer longer than the end of the output that is read first, so only
    // the whole output tells.
    let long = line(&QuestEvent::Answer(Tagged {
        step: Some("plan".to_owned()),
        event: FinalAnswer {
            text: Some("y".repeat(70 * 1024)),
            data: None,
        },
    }));
    drop(create(
        &fixture,
        &ours(&fixture, id(5), 5),
        &[first_attempt(id(5)), step("plan", None), long],
    ));

    // A resume of a waiting quest that stopped with an error longer than the end of the output
    // read first, so only the whole output tells that it waits.
    let mut stopped = stopped_take_over(id(6));
    stopped[1] = line(&QuestEvent::Error(Tagged {
        step: None,
        event: ErrorObject {
            code: ErrorCode::Interrupted,
            origin: Origin::Pandra,
            message: "e".repeat(70 * 1024),
            issues: Vec::new(),
            details: None,
            remediation: Vec::new(),
        },
    }));
    drop(create(
        &fixture,
        &ours(&fixture, id(6), 6),
        &[waiting(id(6)), stopped].concat(),
    ));
    // A quest whose end waits but whose whole output cannot be read: the listing holds it, so it
    // warns about it.
    drop(create(
        &fixture,
        &ours(&fixture, id(7), 0),
        &[vec!["not an event".to_owned()], waiting(id(7))].concat(),
    ));

    let running = list(&fixture, RUNNING);
    let all = list(&fixture, ALL);

    let waits = |quest| {
        (
            quest,
            Some("plan".to_owned()),
            false,
            Some(QuestOutcome::InputRequired),
            Some(0),
        )
    };
    assert_eq!(
        statuses(&running),
        [waits(id(6)), waits(id(2)), waits(id(1))]
    );
    assert_eq!(
        warned(&running),
        [named(
            IssueCode::RecordInvalid,
            &quest_file(&fixture, id(7), "events.jsonl")
        )]
    );
    assert_eq!(ids(&all), [id(6), id(5), id(4), id(3), id(2), id(1)]);
}

#[tokio::test]
async fn a_quest_reads_as_its_latest_attempt() {
    let fixture = quest_fixture().await;
    drop(create(
        &fixture,
        &ours(&fixture, id(1), 1),
        &two_attempts(id(1)),
    ));

    assert_eq!(
        statuses(&list(&fixture, ALL)),
        [(
            id(1),
            Some("release-note".to_owned()),
            false,
            Some(QuestOutcome::Interrupted),
            None
        )]
    );
}

#[tokio::test]
async fn an_invalid_guild_file_does_not_stop_the_listing() {
    let fixture = quest_fixture().await;
    fs::write(fixture.app().join("pandra-guild.toml"), "not = [toml").expect("break it");
    let _running = create(&fixture, &ours(&fixture, id(1), 1), &[]);

    assert_eq!(ids(&list(&fixture, RUNNING)), [id(1)]);
}

#[tokio::test]
async fn no_guild_file_is_guild_not_found_with_a_step_that_lists_every_guild() {
    let fixture = quest_fixture().await;
    drop(create(&fixture, &ours(&fixture, id(1), 1), &[]));
    let nowhere = fixture.root.path().join("home");
    let cx = fixture.context_in(&nowhere, ContextOptions::default(), &[]);

    let error = quest_list(&cx, ALL).expect_err("no guild file");
    let every = quest_list(
        &cx,
        QuestListRequest {
            all: true,
            all_guilds: true,
            output: ListOutput {
                quiet: false,
                json: false,
            },
        },
    )
    .expect("every guild");

    let error = error.to_error_object();
    assert_eq!(error.code, ErrorCode::GuildNotFound);
    let config = fixture.config_file();
    assert_eq!(
        commands(&error),
        [format!(
            "pandra --config-file {} quest list -a --all-guilds",
            config.to_str().expect("UTF-8")
        )]
    );
    assert_eq!(ids(&every), [id(1)]);
}

#[tokio::test]
async fn an_unusable_quest_is_a_record_invalid_warning() {
    let fixture = quest_fixture().await;
    let healthy = id(1);
    drop(create(&fixture, &ours(&fixture, healthy, 1), &[]));
    // A record of the earlier form, without the guild file's identity.
    drop(create(&fixture, &ours(&fixture, id(2), 2), &[]));
    let earlier = quest_file(&fixture, id(2), "quest.json");
    let mut text: Value = serde_json::from_slice(&fs::read(&earlier).expect("read")).expect("JSON");
    text.as_object_mut()
        .expect("an object")
        .remove("guild_identity");
    fs::write(&earlier, text.to_string()).expect("write");
    drop(create(&fixture, &ours(&fixture, id(3), 3), &[]));
    let unparsed = quest_file(&fixture, id(3), "quest.json");
    fs::write(&unparsed, "{").expect("write");
    let outputs = [
        (id(4), "not an event".to_owned()),
        (id(5), json!({"type": "unknown"}).to_string()),
        (id(6), step(&"s".repeat(1000), None)),
    ];
    for (quest, line) in &outputs {
        drop(create(
            &fixture,
            &ours(&fixture, *quest, 4),
            std::slice::from_ref(line),
        ));
    }

    let listed = list(&fixture, ALL);

    assert_eq!(ids(&listed), [healthy]);
    let events = |quest| quest_file(&fixture, quest, "events.jsonl");
    let expected = vec![
        named(IssueCode::RecordInvalid, &earlier),
        named(IssueCode::RecordInvalid, &unparsed),
        named(IssueCode::RecordInvalid, &events(id(4))),
        named(IssueCode::RecordInvalid, &events(id(5))),
        named(IssueCode::RecordInvalid, &events(id(6))),
    ];
    assert_eq!(warned(&listed), by_file(expected));
}

#[tokio::test]
async fn only_an_older_form_gets_the_quest_step() {
    let fixture = quest_fixture().await;
    let older = id(1);
    let newer = id(2);
    for (quest, minute) in [(older, 1), (newer, 2)] {
        drop(create(&fixture, &ours(&fixture, quest, minute), &[]));
    }
    let edit = |quest, edit: &dyn Fn(&mut Value)| {
        let path = quest_file(&fixture, quest, "quest.json");
        let mut fields: Value =
            serde_json::from_slice(&fs::read(&path).expect("read")).expect("JSON");
        edit(&mut fields);
        fs::write(&path, fields.to_string()).expect("write");
    };
    edit(older, &|fields| {
        fields
            .as_object_mut()
            .expect("an object")
            .remove("definition");
    });
    edit(newer, &|fields| fields["version"] = 2.into());

    let listed = list(
        &fixture,
        QuestListRequest {
            all_guilds: true,
            ..ALL
        },
    );

    let message = |quest| {
        let path = quest_file(&fixture, quest, "quest.json");
        let path = path.to_str().expect("UTF-8");
        listed
            .warnings
            .iter()
            .find(|issue| {
                issue.code == IssueCode::RecordInvalid
                    && issue
                        .details
                        .as_ref()
                        .is_some_and(|details| details["path"] == path)
            })
            .map(|issue| issue.message.clone())
            .expect("a warning for the quest")
    };
    assert_eq!(listed.warnings.len(), 2, "{:?}", listed.warnings);
    let older_message = message(older);
    assert!(
        older_message.ends_with(&format!(
            ". To remove the quest once no process runs it any more:\n  {}",
            // Rendered for a shell, as a temporary directory with a space needs quoting.
            CommandLine::new([
                "pandra".to_owned(),
                "--config-file".to_owned(),
                fixture.config_file().display().to_string(),
                "quest".to_owned(),
                "remove".to_owned(),
                "--force".to_owned(),
                older.to_string(),
            ])
            .render()
        )),
        "{older_message}"
    );
    let newer_message = message(newer);
    assert!(!newer_message.contains("To remove"), "{newer_message}");
}

#[tokio::test]
async fn an_unreadable_record_or_output_is_an_io_error_warning() {
    if skip_as_root() {
        return;
    }
    let fixture = quest_fixture().await;
    drop(create(&fixture, &ours(&fixture, id(1), 1), &[]));
    drop(create(&fixture, &ours(&fixture, id(2), 2), &[]));
    drop(create(&fixture, &ours(&fixture, id(3), 3), &[]));
    let record = quest_file(&fixture, id(2), "quest.json");
    let output = quest_file(&fixture, id(3), "events.jsonl");
    for path in [&record, &output] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).expect("take the read away");
    }

    let listed = list(&fixture, ALL);

    assert_eq!(ids(&listed), [id(1)]);
    let expected = vec![
        named(IssueCode::IoError, &record),
        named(IssueCode::IoError, &output),
    ];
    assert_eq!(warned(&listed), by_file(expected));
}

#[tokio::test]
async fn a_listing_reads_at_most_its_budget_of_output() {
    const LARGE: u64 = 40 * 1024 * 1024;
    let fixture = quest_fixture().await;
    // The newest has the lowest ID, so an order by ID reads the large outputs in another order.
    drop(create(
        &fixture,
        &ours(&fixture, id(1), 3),
        &[step("implement", None)],
    ));
    // Each under the 64 MiB a quest's output is read up to, any two together over it; sparse,
    // so nothing is written.
    for (quest, minute) in [(id(3), 2), (id(2), 1), (id(4), 0)] {
        drop(create(&fixture, &ours(&fixture, quest, minute), &[]));
        fs::OpenOptions::new()
            .write(true)
            .open(quest_file(&fixture, quest, "events.jsonl"))
            .expect("open the output")
            .set_len(LARGE)
            .expect("grow it");
    }

    let listed = list(&fixture, ALL);

    assert_eq!(ids(&listed), [id(1), id(3)]);
    let incomplete: Vec<_> = listed
        .warnings
        .iter()
        .map(|issue| (issue.code, issue.message.as_str(), issue.details.clone()))
        .collect();
    assert_eq!(
        incomplete,
        [(
            IssueCode::QuestListIncomplete,
            "the listing left out 2 quests (020202020202, 040404040404): it reads at most 64 MiB of the quests' output",
            Some(json!({ "quests": [id(2), id(4)] }))
        )]
    );
}

/// The name, bytes, and modification time of every file under `dir`, in order.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>, SystemTime)> {
    let mut files = Vec::new();
    let mut dirs = vec![dir.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("read the directory") {
            let path = entry.expect("an entry").path();
            let metadata = fs::symlink_metadata(&path).expect("metadata");
            if metadata.is_dir() {
                dirs.push(path);
            } else {
                let modified = metadata.modified().expect("a time");
                files.push((path.clone(), fs::read(&path).expect("read"), modified));
            }
        }
    }
    files.sort();
    files
}

#[tokio::test]
async fn listing_changes_no_quest_file() {
    let fixture = quest_fixture().await;
    let _running = create(
        &fixture,
        &ours(&fixture, id(2), 2),
        &[step("implement", None)],
    );
    drop(create(
        &fixture,
        &ours(&fixture, id(1), 1),
        &[result(QuestOutcome::Completed, 0)],
    ));
    // A quest whose lock file is gone, as a removal leaves it for a moment: no lock is made.
    drop(create(&fixture, &ours(&fixture, id(3), 3), &[]));
    let quests = fixture.data().join("quests");
    let locks = fixture.data().join("locks");
    fs::remove_file(locks.join(format!("quest-{}.lock", id(3)))).expect("remove the lock file");
    let before = (snapshot(&quests), snapshot(&locks));

    let listed = list(
        &fixture,
        QuestListRequest {
            all: true,
            all_guilds: true,
            output: ListOutput {
                quiet: false,
                json: false,
            },
        },
    );

    assert_eq!(ids(&listed), [id(2), id(1)]);
    assert_eq!((snapshot(&quests), snapshot(&locks)), before);
}
