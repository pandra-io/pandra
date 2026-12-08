//! `--follow`: the entries of the run that owns the session, as the harness records them.

use std::fs;
use std::io::Write as _;
use std::ops::ControlFlow;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use pandra_fs::CancelToken;
use pandra_ops::session::{LogSelection, LogsRequest, session_logs, session_logs_read};
use pandra_ops::{OperationLimits, Run};
use pandra_protocol::{ActivityKind, IssueCode, LogEvent, Outcome, SessionId, ToolStatus};
use pandra_state::NativeConversation;

use super::{
    Line, brief, call, home, kib_lines, logs, prompt, recorded, request, result, say,
    warnings_and_headers,
};
use crate::common::sessions::{COMPLETED, Fixture};

/// A session whose run `run` still holds it, with a record that holds `lines`.
async fn owned_recorded(fixture: &Fixture, lines: &[Line]) -> (SessionId, Run, PathBuf) {
    let mut run = fixture.begin();
    let id = fixture.create(&mut run, None, None).await;
    let path = home(fixture, &id).join("projects/record.jsonl");
    fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
    run.update_session(&fixture.cx, &id, |record| {
        record.resumable = true;
        record.conversation = Some(NativeConversation {
            id: "c0ffee".to_owned(),
            path: Some(path.to_str().expect("UTF-8").to_owned()),
        });
    })
    .expect("updated");
    append(&path, lines);
    (id, run, path)
}

/// Appends `lines` to the record at `path`.
fn append(path: &Path, lines: &[Line]) {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("open the record");
    for line in lines {
        writeln!(file, "{}", line.json()).expect("append to the record");
    }
}

/// The log of `request` while `drive` sees each line it shows.
async fn following(
    fixture: &Fixture,
    request: &LogsRequest,
    mut drive: impl FnMut(&LogEvent),
) -> Vec<LogEvent> {
    let mut shown = Vec::new();
    session_logs(&fixture.cx, request, &mut |event| {
        drive(&event);
        shown.push(event);
        ControlFlow::Continue(())
    })
    .await
    .expect("the log");
    shown
}

/// The request to follow the whole log of `id`.
fn follow(id: &SessionId) -> LogsRequest {
    LogsRequest {
        follow: true,
        ..request(id)
    }
}

/// Whether `event` shows the entry `seq` with `update`.
fn is(event: &LogEvent, seq: u64, update: ActivityKind) -> bool {
    matches!(event, LogEvent::Activity(entry) if entry.seq == seq && entry.activity.update == update)
}

#[tokio::test(start_paused = true)]
async fn follow_shows_a_call_as_it_ends_and_returns_when_its_run_does() {
    let fixture = Fixture::new().await;
    let (id, run, path) = owned_recorded(
        &fixture,
        &[
            prompt(Some((0, 0)), "hi"),
            call(Some((1, 0)), "t1", "sleep"),
        ],
    )
    .await;
    let mut run = Some(run);
    let shown = following(&fixture, &follow(&id), |event| {
        if is(event, 2, ActivityKind::ToolCall) {
            append(
                &path,
                &[
                    result(Some((2, 0)), "t1", ToolStatus::Completed, "done"),
                    say(Some((2, 0)), "after"),
                ],
            );
        } else if is(event, 2, ActivityKind::ToolCallUpdate) {
            append(&path, &[say(Some((3, 0)), "last")]);
            drop(run.take());
        }
    })
    .await;
    assert_eq!(
        brief(&shown),
        [
            "run 0",
            "#1 UserMessage",
            "#2 ToolCall InProgress",
            "#2 ToolCallUpdate Completed",
            "#3 AgentMessage",
            "#4 AgentMessage",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn follow_reads_the_record_up_to_the_bound_in_all_and_waits_for_the_run() {
    let fixture = Fixture::new().await.with_limits(OperationLimits {
        log_record_bytes: 66 << 10,
        ..OperationLimits::default()
    });
    // Lines of 1 KiB: 40 messages and a call before the follow, and 40 messages appended once
    // the call shows at the record's end, so that each read is within the bound but not both.
    let empty = call(Some((1, 0)), "t1", "").json().len();
    let mut lines = kib_lines(40);
    lines.push(call(Some((1, 0)), "t1", &"x".repeat(1023 - empty)));
    let (id, run, path) = owned_recorded(&fixture, &lines).await;
    let ended = Arc::new(AtomicBool::new(false));
    let ending = Arc::clone(&ended);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        ending.store(true, Ordering::SeqCst);
        drop(run);
    });
    let shown = following(&fixture, &follow(&id), |event| {
        if is(event, 41, ActivityKind::ToolCall) {
            append(&path, &kib_lines(40));
        }
    })
    .await;
    assert!(
        ended.load(Ordering::SeqCst),
        "returned before the run ended"
    );
    let shown = brief(&shown);
    assert_eq!(shown.len(), 68, "{shown:?}");
    assert_eq!(
        shown[40..42],
        ["#40 AgentMessage", "#41 ToolCall InProgress"]
    );
    assert_eq!(shown[66..], ["#66 AgentMessage", "warning LogRecordCut"]);
}

#[tokio::test(start_paused = true)]
async fn follow_of_a_session_no_run_owns_reads_once() {
    let fixture = Fixture::new().await;
    let id = recorded(&fixture, 1, &[call(Some((1, 0)), "t1", "sleep")]).await;
    assert_eq!(
        brief(&logs(&fixture, &follow(&id)).await),
        ["run 0", "#1 ToolCall InProgress"]
    );
}

#[tokio::test(start_paused = true)]
async fn follow_remembers_1024_calls_in_progress() {
    let fixture = Fixture::new().await;
    let calls: Vec<Line> = (1..=1025)
        .map(|n| call(Some((1, 0)), &format!("t{n}"), "sleep"))
        .collect();
    let (id, run, path) = owned_recorded(&fixture, &calls).await;
    let mut run = Some(run);
    let shown = following(&fixture, &follow(&id), |event| {
        if is(event, 1025, ActivityKind::ToolCall) {
            // The last 1,024 calls, from t2, are remembered; t1 is not.
            append(
                &path,
                &["t1", "t2", "t1025"]
                    .map(|id| result(Some((2, 0)), id, ToolStatus::Completed, "done")),
            );
            drop(run.take());
        }
    })
    .await;
    let shown = brief(&shown);
    assert_eq!(shown.len(), 1 + 1025 + 2);
    assert!(
        shown[1..=1025]
            .iter()
            .zip(1..)
            .all(|(line, seq)| *line == format!("#{seq} ToolCall InProgress"))
    );
    assert_eq!(
        shown[1026..],
        [
            "#2 ToolCallUpdate Completed",
            "#1025 ToolCallUpdate Completed"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn follow_remembers_calls_in_progress_within_the_window() {
    let fixture = Fixture::new().await.with_limits(OperationLimits {
        log_window_bytes: 4 << 10,
        ..OperationLimits::default()
    });
    let fits = ["#3 ToolCallUpdate Completed", "#4 ToolCallUpdate Completed"];
    let over = ["#4 ToolCallUpdate Completed"];
    // A remembered call with a 795-byte ID counts as 1 KiB. The last four fill the window
    // exactly, until one extra byte in the last ID displaces call #3 as well.
    let rows = [
        ("exactly the window", 795, fits.as_slice()),
        ("one byte past the window", 796, over.as_slice()),
    ];
    for (name, last_id_bytes, expected) in rows {
        let mut ids: Vec<String> = (b'a'..=b'e')
            .map(|c| char::from(c).to_string().repeat(795))
            .collect();
        ids.push("f".repeat(last_id_bytes));
        let calls: Vec<Line> = ids
            .iter()
            .map(|id| call(Some((1, 0)), id, "sleep"))
            .collect();
        let (id, run, path) = owned_recorded(&fixture, &calls).await;
        let mut run = Some(run);
        let shown = following(&fixture, &follow(&id), |event| {
            if is(event, 6, ActivityKind::ToolCall) {
                append(
                    &path,
                    &[
                        result(Some((2, 0)), &ids[1], ToolStatus::Completed, "done"),
                        result(Some((2, 0)), &ids[2], ToolStatus::Completed, "done"),
                        result(Some((2, 0)), &ids[3], ToolStatus::Completed, "done"),
                    ],
                );
                drop(run.take());
            }
        })
        .await;
        assert_eq!(&brief(&shown)[7..], expected, "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn follow_with_failed_shows_no_call_in_progress() {
    let fixture = Fixture::new().await;
    let (id, run, path) = owned_recorded(
        &fixture,
        &[
            call(Some((1, 0)), "t1", "make"),
            call(Some((1, 0)), "t2", "ls"),
        ],
    )
    .await;
    let request = LogsRequest {
        selection: LogSelection::Failed,
        ..follow(&id)
    };
    let end = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        append(
            &path,
            &[
                result(Some((2, 0)), "t2", ToolStatus::Completed, "ok"),
                result(Some((2, 0)), "t1", ToolStatus::Failed, "error"),
            ],
        );
        drop(run);
    };
    let (shown, ()) = tokio::join!(logs(&fixture, &request), end);
    assert_eq!(brief(&shown), ["run 0", "#1 ToolCall Failed"]);
}

#[tokio::test(start_paused = true)]
async fn follow_with_tail_shows_the_end_of_the_calls_it_showed() {
    let fixture = Fixture::new().await;
    let (id, run, path) = owned_recorded(
        &fixture,
        &[
            call(Some((1, 0)), "t1", "sleep"),
            call(Some((1, 0)), "t2", "sleep"),
        ],
    )
    .await;
    let mut run = Some(run);
    let request = LogsRequest {
        tail: Some(1),
        ..follow(&id)
    };
    let shown = following(&fixture, &request, |event| {
        if is(event, 2, ActivityKind::ToolCall) {
            append(
                &path,
                &[
                    result(Some((2, 0)), "t1", ToolStatus::Completed, "done"),
                    result(Some((2, 0)), "t2", ToolStatus::Completed, "done"),
                ],
            );
            drop(run.take());
        }
    })
    .await;
    assert_eq!(
        brief(&shown),
        [
            "run 0",
            "#2 ToolCall InProgress",
            "#2 ToolCallUpdate Completed"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn follow_reads_the_record_the_harness_creates_while_it_runs() {
    let fixture = Fixture::new().await;
    let (id, run, path) = owned_recorded(&fixture, &[]).await;
    fs::remove_file(&path).expect("remove the record");
    let end = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        append(&path, &[say(Some((1, 0)), "hello")]);
        drop(run);
    };
    let request = follow(&id);
    let (shown, ()) = tokio::join!(logs(&fixture, &request), end);
    assert_eq!(brief(&shown), ["run 0", "#1 AgentMessage"]);

    let (id, run, path) = owned_recorded(&fixture, &[]).await;
    fs::remove_file(&path).expect("remove the record");
    let end = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        drop(run);
    };
    let request = follow(&id);
    let (shown, ()) = tokio::join!(logs(&fixture, &request), end);
    assert_eq!(
        warnings_and_headers(&shown),
        (vec![IssueCode::ConversationRecordMissing], 1)
    );
    // The header, shown only at the end, says how the run ended.
    let outcomes: Vec<_> = shown
        .iter()
        .filter_map(|event| match event {
            LogEvent::Run(run) => Some(run.outcome),
            _ => None,
        })
        .collect();
    assert_eq!(outcomes, [Some(Outcome::Interrupted)]);
}

#[tokio::test(start_paused = true)]
async fn follow_with_failed_shows_each_call_under_its_run() {
    let fixture = Fixture::new().await;
    let id = recorded(&fixture, 1, &[]).await;
    fixture.clock.advance();
    let mut run = Some(fixture.resume(&id));
    let path = home(&fixture, &id).join("projects/record.jsonl");
    // A call of the first run never ends while a failed call of the second is shown.
    append(
        &path,
        &[
            call(Some((1, 0)), "t1", "make"),
            call(Some((61, 0)), "t2", "ls"),
            result(Some((62, 0)), "t2", ToolStatus::Failed, "error"),
        ],
    );
    let request = LogsRequest {
        selection: LogSelection::Failed,
        ..follow(&id)
    };
    let shown = following(&fixture, &request, |event| {
        if is(event, 2, ActivityKind::ToolCall) {
            append(
                &path,
                &[result(
                    Some((63, 0)),
                    "t1",
                    ToolStatus::Failed,
                    "interrupted",
                )],
            );
            drop(run.take());
        }
    })
    .await;
    assert_eq!(
        brief(&shown),
        ["run 1", "#2 ToolCall Failed", "run 0", "#1 ToolCall Failed"]
    );
}

#[tokio::test(start_paused = true)]
async fn follow_returns_when_its_run_ends_and_another_takes_the_session() {
    let fixture = Fixture::new().await;
    let (id, run, path) = owned_recorded(&fixture, &[call(Some((1, 0)), "t1", "sleep")]).await;
    let mut run = Some(run);
    let mut next = None;
    let shown = following(&fixture, &follow(&id), |event| {
        if is(event, 1, ActivityKind::ToolCall)
            && let Some(run) = run.take()
        {
            append(&path, &[say(Some((2, 0)), "bye")]);
            run.finish(&fixture.cx, COMPLETED).expect("finished");
            fixture.clock.advance();
            next = Some(fixture.resume(&id));
        }
    })
    .await;
    assert_eq!(
        brief(&shown),
        ["run 0", "#1 ToolCall InProgress", "#2 AgentMessage"]
    );
    drop(next);
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_follow_returns() {
    let fixture = Fixture::new().await;
    // Two entries in the history: the token is cancelled at the first, so the second is not shown.
    let (id, run, _path) = owned_recorded(
        &fixture,
        &[prompt(Some((0, 0)), "hi"), say(Some((1, 0)), "hello")],
    )
    .await;
    let cancel = CancelToken::new();
    let cx = fixture.cx.clone().with_cancel(cancel.clone());
    let mut shown = Vec::new();

    let ended = tokio::time::timeout(
        Duration::from_secs(60),
        session_logs(&cx, &follow(&id), &mut |event| {
            if is(&event, 1, ActivityKind::UserMessage) {
                cancel.cancel();
            }
            shown.push(event);
            ControlFlow::Continue(())
        }),
    )
    .await;

    ended
        .expect("the follow returns once cancelled")
        .expect("the log");
    assert_eq!(brief(&shown), ["run 0", "#1 UserMessage"]);
    // The run still owns the session: only the token ended the follow.
    drop(run);
}

#[tokio::test(start_paused = true)]
async fn an_idle_follow_returns_once_cancelled() {
    let fixture = Fixture::new().await;
    let (id, run, _path) = owned_recorded(&fixture, &[prompt(Some((0, 0)), "hi")]).await;
    let cancel = CancelToken::new();
    let cx = fixture.cx.clone().with_cancel(cancel.clone());
    // The token is cancelled once the one entry is shown, while the follow waits for more.
    let (seen, shown_first) = tokio::sync::oneshot::channel();
    let mut seen = Some(seen);
    let stopper = cancel.clone();
    tokio::spawn(async move {
        shown_first.await.expect("the first entry is shown");
        stopper.cancel();
    });
    let mut shown = Vec::new();

    let ended = tokio::time::timeout(
        Duration::from_secs(60),
        session_logs(&cx, &follow(&id), &mut |event| {
            if is(&event, 1, ActivityKind::UserMessage)
                && let Some(seen) = seen.take()
            {
                let _ = seen.send(());
            }
            shown.push(event);
            ControlFlow::Continue(())
        }),
    )
    .await;

    ended
        .expect("the follow returns once cancelled")
        .expect("the log");
    assert_eq!(brief(&shown), ["run 0", "#1 UserMessage"]);
    // The run still owns the session: only the token ended the follow.
    drop(run);
}

#[tokio::test(start_paused = true)]
async fn a_follow_calls_read_after_each_read() {
    let fixture = Fixture::new().await;
    let (id, run, path) = owned_recorded(
        &fixture,
        &[
            prompt(Some((0, 0)), "hi"),
            say(Some((1, 0)), "one"),
            say(Some((2, 0)), "two"),
        ],
    )
    .await;
    // What the log showed, each event as `brief` names it and each `read` as `read`.
    let marks = std::cell::RefCell::new(Vec::new());
    let mut run = Some(run);
    let mut appended = false;
    let mut show = |event: LogEvent| {
        let shown = brief(std::slice::from_ref(&event)).remove(0);
        // The entry appended while it follows lets the run go, so the follow ends.
        if shown.starts_with("#4") {
            drop(run.take());
        }
        marks.borrow_mut().push(shown);
        ControlFlow::Continue(())
    };
    let mut read = || {
        if !appended {
            append(&path, &[say(Some((3, 0)), "three")]);
            appended = true;
        }
        marks.borrow_mut().push("read".to_owned());
        ControlFlow::Continue(())
    };
    let request = follow(&id);
    let log = session_logs_read(&fixture.cx, &request, &mut show, &mut read);
    // On the paused clock, a follow that never lets the run go ends the test at once.
    tokio::time::timeout(Duration::from_secs(60), log)
        .await
        .expect("the follow ends once the appended entry is read")
        .expect("the log");
    let marks = marks.into_inner();
    let first = marks
        .iter()
        .position(|mark| mark == "read")
        .expect("a read");
    assert_eq!(
        marks[..first],
        [
            "run 0",
            "#1 UserMessage",
            "#2 AgentMessage",
            "#3 AgentMessage"
        ],
        "{marks:?}"
    );
    let next = first
        + 1
        + marks[first + 1..]
            .iter()
            .position(|mark| mark == "read")
            .expect("a second read");
    assert_eq!(marks[first + 1..next], ["#4 AgentMessage"], "{marks:?}");
}
