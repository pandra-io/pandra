//! `quest wait`, `quest stop`, and `quest logs`: which quest a QUEST selects, how a wait reads
//! the quest's lock and output, how a stop reaches the quest's owner, and what logs show.

use std::fs;
use std::future::{Future as _, poll_fn};
use std::ops::ControlFlow;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::pin::pin;
use std::process::Command;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use pandra_fs::EnvVars;
use pandra_ops::session::session_prune;
use pandra_ops::{
    ContextOptions, GuildOptions, QuestLogForm, QuestLogItem, QuestLogLines, QuestLogsRequest,
    QuestRequest, QuestStopRequest, QuestWaitRequest, QuestWork, quest_logs, quest_run_in,
    quest_stop_in, quest_wait,
};
use pandra_protocol::{
    ErrorCode, Event, IssueCode, QuestEvent, QuestId, QuestNotice, QuestOutcome,
    RecordedQuestEvent, StoppedQuest, Tagged,
};
use pandra_state::testing::quest_record;
use pandra_state::{
    LockAttempt, QuestRecord, Sessions, WorkspaceKind, WorkspaceOwner, WorkspaceRecord, socket_dir,
};
use pandra_test_support::{Reply, Scenario, TempDir, skip_as_root};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep};

use super::commands::{commands_fixture, here, say};
use super::record::{quest_dir, recorded};
use crate::common::guild::GuildFixture;

use super::{list, place, quest_fixture, quest_fixture_playing, request, resume_step};
use crate::common::Recorder;

fn wait(quest: &str, timeout: Option<Duration>) -> QuestWaitRequest {
    QuestWaitRequest {
        quest: quest.to_owned(),
        timeout,
        history: false,
    }
}

/// A copy of the quest `id`'s files as the quest `copy` of the guild file `guild`, with a lock
/// file nobody holds, as an ended quest has.
fn copy_quest(fixture: &GuildFixture, id: QuestId, copy: &str, guild: &str) {
    let from = quest_dir(fixture, id);
    let to = fixture.data().join("quests").join(copy);
    fs::write(
        fixture
            .data()
            .join("locks")
            .join(format!("quest-{copy}.lock")),
        "",
    )
    .expect("the copy's lock file");
    fs::create_dir(&to).expect("the copy's directory");
    for file in ["events.jsonl", "lines.log"] {
        fs::copy(from.join(file), to.join(file)).expect("copy the file");
    }
    let mut record: Value =
        serde_json::from_slice(&fs::read(from.join("quest.json")).expect("the record"))
            .expect("JSON");
    record["id"] = copy.into();
    record["guild"] = guild.into();
    // A generated workspace is named by its quest's ID, so the copy's is its own.
    record["workspace"]["path"] = fixture
        .data()
        .join("workspaces")
        .join(&copy[..12])
        .display()
        .to_string()
        .into();
    fs::write(to.join("quest.json"), record.to_string()).expect("the copy's record");
}

#[tokio::test]
async fn quest_is_a_prefix_of_four_characters_of_any_quest_on_the_machine() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let ran = recorded(&fixture, request("change")).await;
    let id = ran.id();
    drop(ran.outcome.hold);
    // Explicit IDs, so no prefix the test uses can match the quest it carried out.
    let elsewhere = format!("0000{}", "e".repeat(28));
    copy_quest(&fixture, id, &elsewhere, "/elsewhere/pandra-guild.toml");
    fs::remove_dir_all(quest_dir(&fixture, id)).expect("remove the original");
    // No guild file here or above, so a lookup that opened one would fail.
    let nowhere = fixture.root.path().join("home");
    let cx = || fixture.context_in(&nowhere, ContextOptions::default(), &[]);

    let found = quest_wait(&cx(), wait(&elsewhere[..4], None))
        .await
        .expect("the other guild's quest")
        .document;
    assert_eq!(
        (found.quest_id.to_string(), found.outcome),
        (elsewhere.clone(), Some(QuestOutcome::Completed))
    );
    for quest in ["000", "ffff"] {
        let error = quest_wait(&cx(), wait(quest, None))
            .await
            .expect_err("no such quest");
        assert_eq!(error.code(), ErrorCode::QuestIdNotFound, "{quest}");
    }
    let mut lines = Vec::new();
    let logs = QuestLogsRequest {
        quest: elsewhere[..4].to_owned(),
        follow: false,
        form: QuestLogForm::Lines(QuestLogLines::WithoutCommands),
    };
    quest_logs(&cx(), &logs, &mut |item| {
        lines.push(item);
        ControlFlow::Continue(())
    })
    .await
    .expect("the other guild's lines");
    assert_ne!(lines, []);
    let stop = QuestStopRequest {
        quests: vec![elsewhere[..4].to_owned()],
    };
    let stopped = quest_stop_in(&cx(), stop, fixture.root.path())
        .await
        .expect("the other guild's quest, ended")
        .stopped;
    assert_eq!(
        stopped,
        [StoppedQuest {
            quest_id: elsewhere.parse().expect("an ID"),
            name: "change".to_owned(),
            running: false,
        }]
    );

    let twin = format!("0000{}", "1".repeat(28));
    let first = elsewhere.parse().expect("an ID");
    copy_quest(&fixture, first, &twin, "/another/pandra-guild.toml");
    let error = quest_wait(&cx(), wait("0000", None))
        .await
        .expect_err("two quests of different guild files");
    assert_eq!(error.code(), ErrorCode::QuestAmbiguous);
    assert!(
        error.to_string().contains(&elsewhere[..12]) && error.to_string().contains(&twin[..12]),
        "{error}"
    );
}

#[tokio::test]
async fn quest_wait_reads_the_lock_then_the_quest_s_output() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let ran = recorded(&fixture, request("change")).await;
    let id = ran.id().to_string();
    let hold = ran.outcome.hold;

    let running = quest_wait(
        &fixture.context(),
        wait(&id, Some(Duration::from_millis(300))),
    )
    .await
    .expect("a report")
    .document;
    assert!(running.running);
    assert_eq!(running.outcome, None);
    assert_eq!(running.profile, None);

    // A timeout too long for the clock waits until the quest ends.
    let cx = fixture.context();
    let mut ended = pin!(quest_wait(&cx, wait(&id, Some(Duration::MAX))));
    let waiting = poll_fn(|context| Poll::Ready(ended.as_mut().poll(context).is_pending())).await;
    assert!(waiting, "the wait found the quest running");
    drop(hold);
    let ended = ended.await.expect("a report").document;
    assert!(!ended.running);
    assert_eq!(
        (ended.outcome, ended.exit_code),
        (Some(QuestOutcome::Completed), Some(0))
    );
    assert!(ended.answer.is_some());
    assert_eq!(ended.error, None);
}

/// A wait gives the profile the quest's record keeps.
#[tokio::test]
async fn quest_wait_gives_the_recorded_profile() {
    let fixture = quest_fixture().await;
    fixture.write_guild(&format!(
        "{}\n[profiles.cross-review]\n",
        fixture.write_quest("change", super::CHANGE)
    ));
    fixture.approved().await;
    let ran = recorded(
        &fixture,
        QuestRequest {
            guild: GuildOptions {
                profile: Some("cross-review".to_owned()),
            },
            ..request("change")
        },
    )
    .await;
    let id = ran.id().to_string();
    drop(ran.outcome.hold);

    let ended = quest_wait(&fixture.context(), wait(&id, None))
        .await
        .expect("a report")
        .document;

    assert_eq!(ended.profile.as_deref(), Some("cross-review"));
}

#[tokio::test]
async fn a_quest_whose_owner_left_no_result_is_interrupted() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let ran = recorded(&fixture, request("change")).await;
    let id = ran.id();
    drop(ran.outcome.hold);
    let events = quest_dir(&fixture, id).join("events.jsonl");
    let text = fs::read_to_string(&events).expect("the events");
    let without_result: Vec<&str> = text
        .lines()
        .filter(|line| !line.contains(r#""type":"result""#))
        .collect();
    fs::write(&events, format!("{}\n", without_result.join("\n")))
        .expect("the events without the result");
    let cx = fixture.context();
    let report = async || {
        quest_wait(&cx, wait(&id.to_string(), None))
            .await
            .expect("a report")
    };

    let ended = report().await;

    assert!(!ended.document.running);
    assert_eq!(
        (
            ended.document.outcome,
            ended.document.exit_code,
            ended.document.usage,
            ended.document.error
        ),
        (Some(QuestOutcome::Interrupted), None, None, None)
    );
    // The work stays in the quest's workspace, with its sessions while one stays, and without
    // them once none does.
    let first: Value = text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("an event"))
        .find(|event| event["type"] == "session")
        .expect("the first session");
    let path = PathBuf::from(first["workspace"].as_str().expect("a path"));
    let work = Some(QuestWork {
        path: path.clone(),
        sessions: true,
        name: "change".to_owned(),
        resume: Some(resume_step(&fixture, id)),
        resume_in: None,
    });
    assert_eq!(ended.work, work);
    // A resume that died after its `quest` event goes on in the first attempt's sessions.
    let mut resumed: Value = text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("an event"))
        .find(|event| event["type"] == "quest")
        .expect("the quest event");
    resumed["attempt"] = 2.into();
    fs::write(
        &events,
        format!("{}\n{resumed}\n", without_result.join("\n")),
    )
    .expect("the events of a resume that died");
    assert_eq!(report().await.work, work, "after a resume that died");
    fs::remove_dir_all(fixture.data().join("sessions")).expect("remove every session");
    assert_eq!(place(report().await.work.as_ref()), Some((path, false)));
}

/// The ID of the quest whose events `events` holds, once one of them satisfies `started`.
async fn started(events: &Recorder, started: impl Fn(&Event) -> bool) -> QuestId {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let seen = events.events();
        if seen.iter().any(&started) {
            return seen
                .iter()
                .find_map(|event| match event {
                    Event::Quest(QuestNotice::Identified(started)) => Some(started.id),
                    _ => None,
                })
                .expect("the quest's ID");
        }
        assert!(
            Instant::now() < deadline,
            "the quest did not start: {seen:?}"
        );
        sleep(Duration::from_millis(20)).await;
    }
}

/// Carries out the quest `request` names, stops it with `quest stop` once one of its events
/// satisfies `ready`, and checks how it ended.
async fn stopped_while_running(
    fixture: &GuildFixture,
    request: QuestRequest,
    ready: impl Fn(&Event) -> bool,
) {
    let name = request.name.clone();
    let sockets = TempDir::new();
    let events = Arc::new(Recorder::default());
    let cx = fixture
        .context()
        .with_events(Arc::<Recorder>::clone(&events));
    let quest = async {
        let mut outcome = quest_run_in(&cx, request, sockets.path()).await;
        // As the command lets the quest go once it has written what follows it.
        outcome.hold = None;
        outcome
    };
    let stop = async {
        let id = started(&events, ready).await;
        // A process of the test's own in the owner's place, which the stop must leave alone.
        let mut bystander = Command::new("sleep").arg("30").spawn().expect("sleep");
        let record = quest_dir(fixture, id).join("quest.json");
        let mut fields: Value =
            serde_json::from_slice(&fs::read(&record).expect("the record")).expect("JSON");
        fields["owner_pid"] = bystander.id().into();
        fs::write(&record, fields.to_string()).expect("the record");

        let stopped = quest_stop_in(
            &fixture.context(),
            QuestStopRequest {
                quests: vec![id.to_string()],
            },
            sockets.path(),
        )
        .await
        .expect("stopped");

        let sessions = Sessions::open(fixture.context().dirs()).expect("the sessions");
        let free = matches!(
            sessions.try_lock_quest(&id).expect("try the lock"),
            LockAttempt::Acquired(_)
        );
        let alive = bystander.try_wait().expect("its state").is_none();
        bystander.kill().expect("kill it");
        bystander.wait().expect("reap it");
        (id, stopped, free, alive)
    };

    let (outcome, (id, stopped, free, alive)) = tokio::join!(quest, stop);

    assert_eq!(
        stopped.stopped,
        [StoppedQuest {
            quest_id: id,
            name,
            running: true,
        }],
        "the stop reports the quest as running"
    );
    assert!(free, "it returns once the quest's lock is free");
    assert!(alive, "the PID in the record is never signaled");
    assert_eq!(
        outcome.result.outcome,
        QuestOutcome::Interrupted,
        "the stopped quest is interrupted"
    );
}

#[tokio::test]
async fn quest_stop_interrupts_a_quest_whose_member_runs() {
    let fixture = quest_fixture_playing(&Scenario::choosing(&[("", Reply::UntilInterrupt)])).await;
    fixture.approved().await;
    stopped_while_running(
        &fixture,
        request("change"),
        |event| matches!(event, Event::Step { event, .. } if matches!(**event, Event::Session { .. })),
    )
    .await;
}

#[tokio::test]
async fn quest_stop_interrupts_a_quest_whose_script_runs() {
    // Only bash is on the quest's PATH, so the script names sleep by its path.
    let path = EnvVars::from_vars(std::env::var_os("PATH").map(|path| ("PATH".into(), path)));
    let sleep = pandra_fs::find_program("sleep", &path).expect("sleep on PATH");
    let fixture = commands_fixture(&[(
        "say",
        &say(&format!("echo ready\n'{}' 30\n", sleep.display())),
    )])
    .await;
    stopped_while_running(
        &fixture,
        here("say"),
        |event| matches!(event, Event::Step { event, .. } if matches!(**event, Event::Activity(_))),
    )
    .await;
}

/// The quest `id`'s own answer, from its events file.
fn answer_of(fixture: &GuildFixture, id: QuestId) -> RecordedQuestEvent {
    Sessions::open(fixture.context().dirs())
        .expect("the sessions")
        .quest_events(&id)
        .expect("the events")
        .into_iter()
        .find(|kept| matches!(kept.event, QuestEvent::Answer(Tagged { step: None, .. })))
        .expect("the answer")
}

fn line(text: &str) -> QuestLogItem {
    QuestLogItem::Line(text.to_owned())
}

/// Returns once `shown` has carried `item`.
async fn until(shown: &mut mpsc::UnboundedReceiver<QuestLogItem>, item: &QuestLogItem) {
    while shown.recv().await.as_ref() != Some(item) {}
}

#[tokio::test]
async fn quest_logs_shows_each_line_once_and_then_the_quest_s_answer() {
    let rows = [
        (
            QuestLogLines::WithoutCommands,
            ["first", "second", "  tail", "third", "fourth"],
        ),
        (
            QuestLogLines::Full,
            ["first", "second", "[t] out", "third", "fourth"],
        ),
    ];
    for (lines_form, expected_lines) in rows {
        let fixture = quest_fixture().await;
        fixture.approved().await;
        let ran = recorded(&fixture, request("change")).await;
        let id = ran.id();
        let hold = ran.outcome.hold;
        let lines = quest_dir(&fixture, id).join("lines.log");
        let append = |text: &str| {
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(&lines)
                .expect("the lines");
            std::io::Write::write_all(&mut file, text.as_bytes()).expect("append");
        };
        append("first\nsecond\n");
        let follow = QuestLogsRequest {
            quest: id.to_string(),
            follow: true,
            form: QuestLogForm::Lines(lines_form),
        };
        let (seen, mut shown_so_far) = mpsc::unbounded_channel();
        let mut shown = Vec::new();
        let mut collect = |item: QuestLogItem| {
            let _ = seen.send(item.clone());
            shown.push(item);
            ControlFlow::Continue(())
        };
        let cx = fixture.context();

        // Each append waits until the follower has shown what came before it, so "four" has
        // been read without its end when the rest comes.
        let (followed, ()) = tokio::join!(quest_logs(&cx, &follow, &mut collect), async {
            until(&mut shown_so_far, &line("second")).await;
            append("\u{1e}[t] out\n\u{1f}  tail\nthird\nfour");
            until(&mut shown_so_far, &line("third")).await;
            append("th\n");
            until(&mut shown_so_far, &line("fourth")).await;
            drop(hold);
        });

        followed.expect("followed");
        let mut expected: Vec<QuestLogItem> = expected_lines.into_iter().map(line).collect();
        expected.push(QuestLogItem::Event(answer_of(&fixture, id)));
        assert_eq!(shown, expected, "{lines_form:?}");
        let mut again = Vec::new();
        quest_logs(
            &fixture.context(),
            &QuestLogsRequest {
                follow: false,
                ..follow.clone()
            },
            &mut |item| {
                again.push(item);
                ControlFlow::Continue(())
            },
        )
        .await
        .expect("shown");
        assert_eq!(
            again, expected,
            "{lines_form:?}: an ended quest's lines, without following"
        );
    }
}

#[tokio::test]
async fn a_wait_fails_when_the_quest_s_output_cannot_be_read() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let ran = recorded(&fixture, request("change")).await;
    let id = ran.id();
    drop(ran.outcome.hold);
    fs::write(quest_dir(&fixture, id).join("events.jsonl"), "{\n").expect("a broken output");

    let error = quest_wait(&fixture.context(), wait(&id.to_string(), None))
        .await
        .expect_err("no report from an output it cannot read");

    assert_eq!(error.code(), ErrorCode::RecordInvalid, "{error}");
}

#[tokio::test]
async fn quest_stop_connects_to_no_socket_outside_where_owners_put_theirs() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let ended = recorded(&fixture, request("change")).await;
    let ended_id = ended.id();
    drop(ended.outcome.hold);
    let ran = recorded(&fixture, request("change")).await;
    let id = ran.id();
    let elsewhere = TempDir::new();
    let socket = elsewhere.path().join("owner.sock");
    let listener = UnixListener::bind(&socket).expect("a listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let record = quest_dir(&fixture, id).join("quest.json");
    let mut fields: Value =
        serde_json::from_slice(&fs::read(&record).expect("the record")).expect("JSON");
    fields["socket"] = socket.to_str().expect("UTF-8").into();
    fs::write(&record, fields.to_string()).expect("the record");

    let error = quest_stop_in(
        &fixture.context(),
        QuestStopRequest {
            quests: vec![ended_id.to_string(), id.to_string()],
        },
        TempDir::new().path(),
    )
    .await
    .expect_err("a socket elsewhere");

    assert_eq!(error.code(), ErrorCode::PathInvalid, "{error}");
    assert!(
        error.to_string().starts_with("1 quest not stopped: "),
        "{error}"
    );
    // The quest that was handled is reported with the one that failed.
    let details = error.to_error_object().details.expect("details");
    assert_eq!(
        (
            &details["stopped"][0]["quest_id"],
            &details["stopped"][0]["running"]
        ),
        (&Value::from(ended_id.to_string()), &Value::from(false)),
        "{details}"
    );
    assert_eq!(
        listener.accept().map(drop).map_err(|error| error.kind()),
        Err(std::io::ErrorKind::WouldBlock),
        "nothing connected to the socket"
    );
    let sessions = Sessions::open(fixture.context().dirs()).expect("the sessions");
    assert!(matches!(
        sessions.try_lock_quest(&id).expect("try the lock"),
        LockAttempt::Busy
    ));
    drop(ran.outcome.hold);
}

#[tokio::test(start_paused = true)]
async fn quest_stop_times_out_when_the_owner_does_not_answer() {
    let fixture = crate::remove::Fixture::new().await;
    let sessions = fixture.sessions();
    // The quest's owner takes every connection and answers nothing, not even the `hello`, whose
    // own limit of 10 seconds would end the last try past the 25 seconds.
    let socket = socket_dir(fixture.data_dir()).join("0123456789ab.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("listen as the owner");
    // Ends with the test's runtime.
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let (connection, _) = listener.accept().await.expect("accept");
            held.push(connection);
        }
    });
    let id = QuestId::from_random_bytes([7; 16]);
    let quest = sessions
        .create_quest(
            &QuestRecord {
                socket: socket.to_str().expect("a UTF-8 path").to_owned(),
                ..quest_record(id)
            },
            "",
        )
        .expect("create the quest");
    let start = Instant::now();

    let error = quest_stop_in(
        &fixture.cx,
        QuestStopRequest {
            quests: vec![id.to_string()],
        },
        fixture.temp.path(),
    )
    .await
    .expect_err("not stopped");

    let waited = start.elapsed();
    assert_eq!(error.code(), ErrorCode::StopTimeout, "{error}");
    assert!(
        error
            .to_string()
            .ends_with("within 25 seconds while its owner could not be reached"),
        "{error}"
    );
    assert!(
        (Duration::from_secs(25)..Duration::from_secs(26)).contains(&waited),
        "waited {waited:?}"
    );
    drop(quest);
}

/// What `quest logs` shows of the quest `id` without following.
async fn logs_of(fixture: &GuildFixture, id: QuestId, form: QuestLogForm) -> Vec<QuestLogItem> {
    let mut shown = Vec::new();
    let request = QuestLogsRequest {
        quest: id.to_string(),
        follow: false,
        form,
    };
    quest_logs(&fixture.context(), &request, &mut |item| {
        shown.push(item);
        ControlFlow::Continue(())
    })
    .await
    .expect("shown");
    shown
}

#[tokio::test]
async fn quest_logs_shows_a_long_line_in_pieces() {
    let piece = 64 * 1024;
    let rows = [
        (
            "pieces of the limit",
            format!("{}\n", "x".repeat(3 * piece + 10)),
            vec![
                "x".repeat(piece),
                "x".repeat(piece),
                "x".repeat(piece),
                "x".repeat(10),
            ],
        ),
        // A 2-byte character at bytes 65,535 and 65,536 of the line goes to the next piece whole.
        (
            "a character across the cut",
            format!("{}é{}\n", "x".repeat(piece - 1), "x".repeat(piece + 8)),
            vec![
                "x".repeat(piece - 1),
                format!("é{}", "x".repeat(piece - 2)),
                "x".repeat(10),
            ],
        ),
        // The file's first read ends with the line's last byte; its newline comes in the next.
        (
            "a line of the limit whose newline comes in the next read",
            format!("{}\nnext\n", "x".repeat(piece)),
            vec!["x".repeat(piece), "next".to_owned()],
        ),
    ];
    for (name, text, pieces) in rows {
        let fixture = quest_fixture().await;
        fixture.approved().await;
        let ran = recorded(&fixture, request("change")).await;
        let id = ran.id();
        drop(ran.outcome.hold);
        fs::write(quest_dir(&fixture, id).join("lines.log"), text).expect("the lines");

        let shown = logs_of(
            &fixture,
            id,
            QuestLogForm::Lines(QuestLogLines::WithoutCommands),
        )
        .await;

        let mut expected: Vec<QuestLogItem> = pieces.iter().map(|piece| line(piece)).collect();
        expected.push(QuestLogItem::Event(answer_of(&fixture, id)));
        assert!(shown == expected, "{name}");
    }
}

#[tokio::test]
async fn quest_logs_shows_each_line_by_its_mark() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let ran = recorded(&fixture, request("change")).await;
    let id = ran.id();
    // The owner is gone, and its last line has no newline.
    drop(ran.outcome.hold);
    // A command's line of 131,082 bytes after its mark, with a 2-byte character at bytes 65,534
    // and 65,535 of the line. It starts the file, so its mark and the next 65,535 bytes come in
    // one read, and a piece counted from the mark would end inside the character.
    let head = format!("[t] {}é", "y".repeat(65_530));
    let long = format!("\u{1e}{head}{}\n", "y".repeat(65_546));
    let text = format!(
        "{long}[t] $ make\n\u{1e}[t] out-1\n[t] changes requested (exit status 2)\n\u{1f}  out-9\n\u{1e}[t] cut"
    );
    fs::write(quest_dir(&fixture, id).join("lines.log"), text).expect("the lines");
    let answer = QuestLogItem::Event(answer_of(&fixture, id));

    let without_commands = logs_of(
        &fixture,
        id,
        QuestLogForm::Lines(QuestLogLines::WithoutCommands),
    )
    .await;
    let full = logs_of(&fixture, id, QuestLogForm::Lines(QuestLogLines::Full)).await;

    assert_eq!(
        without_commands,
        [
            line("[t] $ make"),
            line("[t] changes requested (exit status 2)"),
            line("  out-9"),
            answer.clone(),
        ]
    );
    assert_eq!(
        full,
        [
            line(&head),
            line(&"y".repeat(65_536)),
            line(&"y".repeat(10)),
            line("[t] $ make"),
            line("[t] out-1"),
            line("[t] changes requested (exit status 2)"),
            line("[t] cut"),
            answer,
        ]
    );
}

#[tokio::test]
async fn quest_logs_json_follows_each_event_once_until_the_quest_ends() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let ran = recorded(&fixture, request("change")).await;
    let id = ran.id();
    let hold = ran.outcome.hold;
    let follow = QuestLogsRequest {
        quest: id.to_string(),
        follow: true,
        form: QuestLogForm::Events,
    };
    let (seen, mut shown_so_far) = mpsc::unbounded_channel();
    let mut shown = Vec::new();
    let mut collect = |item: QuestLogItem| {
        let _ = seen.send(());
        shown.push(item);
        ControlFlow::Continue(())
    };
    let cx = fixture.context();

    // The quest ends once the follower has shown an event of the running quest.
    let (followed, ()) = tokio::join!(quest_logs(&cx, &follow, &mut collect), async {
        shown_so_far.recv().await;
        drop(hold);
    });

    followed.expect("followed");
    let events: Vec<QuestLogItem> = Sessions::open(fixture.context().dirs())
        .expect("the sessions")
        .quest_events(&id)
        .expect("the events")
        .into_iter()
        .map(QuestLogItem::Event)
        .collect();
    assert!(events.len() > 2, "the quest kept its events: {events:?}");
    assert_eq!(shown, events);
    assert_eq!(logs_of(&fixture, id, QuestLogForm::Events).await, events);
}

#[tokio::test]
async fn wait_names_the_workspace_of_a_quest_whose_owner_died_once_it_exists() {
    let fixture = quest_fixture().await;
    let sessions = Sessions::open(fixture.context().dirs()).expect("open the sessions");
    let id = QuestId::from_random_bytes([4; 16]);
    let path = fixture.data().join("workspaces").join(id.short());
    // The owner wrote the record and died before it created the workspace.
    let created = sessions
        .create_quest(
            &QuestRecord {
                guild: fixture.guild_file(),
                guild_identity: fixture.guild_file(),
                workspace: WorkspaceRecord {
                    path: path.to_str().expect("UTF-8").to_owned(),
                    kind: WorkspaceKind::Generated,
                },
                ..quest_record(id)
            },
            "",
        )
        .expect("the quest's record");
    drop(created);

    let before = quest_wait(&fixture.context(), wait(&id.to_string(), None))
        .await
        .expect("ended");
    sessions
        .create_generated(&WorkspaceOwner::Quest(id))
        .expect("the quest's workspace");
    let after = quest_wait(&fixture.context(), wait(&id.to_string(), None))
        .await
        .expect("ended");

    assert_eq!(before.document.outcome, Some(QuestOutcome::Interrupted));
    assert_eq!(before.work, None, "no workspace yet");
    assert_eq!(place(after.work.as_ref()), Some((path, false)));
}

#[tokio::test]
async fn a_wait_reads_the_latest_attempt() {
    let fixture = quest_fixture().await;
    let id = QuestId::from_random_bytes([5; 16]);
    drop(list::create(
        &fixture,
        &list::ours(&fixture, id, 1),
        &list::two_attempts(id),
    ));

    let ended = quest_wait(&fixture.context(), wait(&id.to_string(), None))
        .await
        .expect("ended");

    assert_eq!(
        (
            ended.document.running,
            ended.document.outcome,
            ended.document.exit_code,
            ended.document.error
        ),
        (false, Some(QuestOutcome::Interrupted), None, None)
    );
    assert_eq!(ended.failed_run, None);

    // An answer of an earlier attempt is not the latest one's.
    let answered = QuestId::from_random_bytes([6; 16]);
    drop(list::create(
        &fixture,
        &list::ours(&fixture, answered, 2),
        &list::answered_then_resumed(answered),
    ));
    let ended = quest_wait(&fixture.context(), wait(&answered.to_string(), None))
        .await
        .expect("ended");
    assert_eq!(ended.document.answer, None);
}

#[tokio::test]
async fn a_wait_reads_a_waiting_quest_until_the_answer_s_turn_starts() {
    let fixture = quest_fixture().await;
    let stopped = QuestId::from_random_bytes([5; 16]);
    drop(list::create(
        &fixture,
        &list::ours(&fixture, stopped, 1),
        &[list::waiting(stopped), list::stopped_take_over(stopped)].concat(),
    ));
    let killed = QuestId::from_random_bytes([6; 16]);
    drop(list::create(
        &fixture,
        &list::ours(&fixture, killed, 2),
        &[list::waiting(killed), list::killed_answer(killed)].concat(),
    ));

    let waits = quest_wait(&fixture.context(), wait(&stopped.to_string(), None))
        .await
        .expect("ended");
    let ended = quest_wait(&fixture.context(), wait(&killed.to_string(), None))
        .await
        .expect("ended");

    let shown = |document: &pandra_protocol::QuestWaitDocument| {
        (
            document.outcome,
            document.exit_code,
            document
                .answer
                .as_ref()
                .and_then(|answer| answer.text.clone()),
            document.usage.and_then(|usage| usage.input_tokens),
            document.error.is_some(),
        )
    };
    assert_eq!(
        shown(&waits.document),
        (
            Some(QuestOutcome::InputRequired),
            Some(0),
            Some("QUESTION".to_owned()),
            Some(42),
            false
        )
    );
    assert_eq!(
        shown(&ended.document),
        (Some(QuestOutcome::Interrupted), None, None, None, false)
    );
}

#[tokio::test]
async fn an_unreadable_record_still_fails_a_quest_lookup_and_the_sweep() {
    if skip_as_root() {
        return;
    }
    let fixture = quest_fixture().await;
    // Ended, and no session names it, so a prune would otherwise remove it.
    let healthy = list::id(1);
    drop(list::create(
        &fixture,
        &list::ours(&fixture, healthy, 1),
        &[],
    ));
    drop(list::create(
        &fixture,
        &list::ours(&fixture, list::id(2), 2),
        &[],
    ));
    let unreadable = list::quest_file(&fixture, list::id(2), "quest.json");
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000))
        .expect("take the read away");

    let waited = quest_wait(&fixture.context(), wait(&healthy.to_string()[..4], None))
        .await
        .expect_err("a record that cannot be read");
    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    assert_eq!(waited.code(), ErrorCode::IoError);
    let kept: Vec<_> = pruned
        .warnings
        .iter()
        .map(|warning| {
            (
                warning.code,
                warning.message.split(':').next().map(str::to_owned),
            )
        })
        .collect();
    assert_eq!(
        kept,
        [(
            IssueCode::QuestKept,
            Some("the ended quests stay because they cannot be listed".to_owned())
        )]
    );
    assert!(list::quest_file(&fixture, healthy, "quest.json").is_file());
}
