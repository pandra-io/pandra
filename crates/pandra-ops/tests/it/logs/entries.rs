//! The log's entries: their numbers, runs, selection, and the hold window.

use std::ops::{ControlFlow, RangeInclusive};
use std::time::{Duration, SystemTime};

use pandra_ops::OperationLimits;
use pandra_ops::session::{LogSelection, LogsRequest, Since, session_logs};
use pandra_protocol::{ErrorCode, IssueCode, LogEvent, SessionId, ToolStatus};
use serde_json::json;

use super::{
    Line, agent, brief, call, entries, kib_lines, logs, prompt, recorded, recorded_bytes, request,
    result, say, think, view,
};
use crate::common::sessions::{COMPLETED, Fixture, START};

#[tokio::test]
async fn entries_are_numbered_across_runs_and_belong_to_the_run_they_were_recorded_in() {
    let fixture = Fixture::new().await;
    let lines = [
        // Copied from another session before the first run started.
        prompt(Some((-10, 0)), "forked"),
        // In the second the first run started.
        prompt(Some((0, 500)), "review"),
        call(Some((5, 0)), "t1", "cargo test"),
        result(Some((6, 0)), "t1", ToolStatus::Failed, "failed"),
        say(None, "a test fails"),
        prompt(Some((60, 200)), "fix it"),
        // Recorded with a time before its run's start, as after the clock was set back.
        say(Some((30, 0)), "fixed"),
    ];
    let id = recorded(&fixture, 3, &lines).await;
    assert_eq!(
        view(&fixture, &id, LogSelection::Default).await,
        [
            "#1 UserMessage",
            "run 0",
            "#2 UserMessage",
            "#3 ToolCall Failed",
            "#4 AgentMessage",
            "run 1",
            "#5 UserMessage",
            "#6 AgentMessage",
            "run 2",
        ]
    );
    assert_eq!(
        view(&fixture, &id, LogSelection::Failed).await,
        ["run 0", "#3 ToolCall Failed"]
    );
    assert_eq!(
        view(
            &fixture,
            &id,
            LogSelection::Items(vec![RangeInclusive::new(6, 6)])
        )
        .await,
        ["run 1", "#6 AgentMessage"]
    );
}

#[tokio::test]
async fn the_default_leaves_out_what_an_entry_in_full_shows() {
    let fixture = Fixture::new().await;
    let lines = [
        think(Some((1, 0)), "first"),
        think(Some((1, 0)), "second"),
        call(Some((1, 0)), "t1", "ls"),
        result(
            Some((2, 0)),
            "t1",
            ToolStatus::Failed,
            "a\nb\n\nc\n \n\nd\n\n  \n",
        ),
    ];
    let id = recorded(&fixture, 1, &lines).await;
    let default = logs(&fixture, &request(&id)).await;
    let [entry] = entries(&default)[..] else {
        panic!("one entry: {default:?}");
    };
    assert_eq!(
        (&entry.input, &entry.output, &entry.thought, &entry.error),
        (&None, &None, &None, &Some("b\nc\nd".to_owned()))
    );
    let full = logs(
        &fixture,
        &LogsRequest {
            selection: LogSelection::Full,
            ..request(&id)
        },
    )
    .await;
    let [entry] = entries(&full)[..] else {
        panic!("one entry: {full:?}");
    };
    assert_eq!(entry.input, Some(json!({"command": "ls"})));
    assert_eq!(entry.output.as_deref(), Some("a\nb\n\nc\n \n\nd\n\n  \n"));
    assert_eq!(entry.thought.as_deref(), Some("first\nsecond"));
}

#[tokio::test]
async fn a_failed_call_with_only_blank_output_has_no_error() {
    let fixture = Fixture::new().await;
    let lines = [
        call(Some((1, 0)), "t1", "false"),
        result(Some((2, 0)), "t1", ToolStatus::Failed, " \n\n"),
    ];
    let id = recorded(&fixture, 1, &lines).await;
    let shown = logs(&fixture, &request(&id)).await;
    let [entry] = entries(&shown)[..] else {
        panic!("one entry: {shown:?}");
    };
    assert_eq!(entry.error, None);
}

/// The log of `id` with `--item` `ranges`: its lines, and its error.
async fn items(
    fixture: &Fixture,
    id: &SessionId,
    ranges: Vec<RangeInclusive<u64>>,
) -> (Vec<String>, Option<pandra_ops::OpError>) {
    let request = LogsRequest {
        selection: LogSelection::Items(ranges),
        ..request(id)
    };
    let mut shown = Vec::new();
    let result = session_logs(&fixture.cx, &request, &mut |event| {
        shown.push(event);
        ControlFlow::Continue(())
    })
    .await;
    (brief(&shown), result.err())
}

#[tokio::test]
async fn an_item_shows_its_call_in_full_with_the_result_recorded_after_it() {
    let fixture = Fixture::new().await;
    let output = (1..=250)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let lines = [
        prompt(Some((1, 0)), "test it"),
        think(Some((1, 0)), "run the tests"),
        call(Some((1, 0)), "t1", "cargo test"),
        say(Some((1, 0)), "waiting"),
        result(Some((2, 0)), "t1", ToolStatus::Completed, &output),
    ];
    let id = recorded(&fixture, 1, &lines).await;
    let request = LogsRequest {
        selection: LogSelection::Items(vec![RangeInclusive::new(2, 2)]),
        ..request(&id)
    };
    let shown = logs(&fixture, &request).await;
    assert_eq!(brief(&shown), ["run 0", "#2 ToolCall Completed"]);
    let call = entries(&shown)[0];
    assert_eq!(call.input, Some(json!({"command": "cargo test"})));
    // Only `--full` cuts an output.
    assert_eq!(call.output.as_deref(), Some(output.as_str()));
    assert_eq!(call.thought.as_deref(), Some("run the tests"));
}

#[tokio::test]
async fn items_show_the_entries_named_once_and_fail_past_the_last() {
    let fixture = Fixture::new().await;
    let lines = [
        prompt(Some((1, 0)), "one"),
        say(Some((1, 0)), "two"),
        say(Some((1, 0)), "three"),
    ];
    let id = recorded(&fixture, 1, &lines).await;
    let (shown, error) = items(&fixture, &id, vec![2..=3, 3..=3, 1..=1]).await;
    assert_eq!(
        shown,
        [
            "run 0",
            "#1 UserMessage",
            "#2 AgentMessage",
            "#3 AgentMessage"
        ]
    );
    assert!(error.is_none(), "{error:?}");

    let (shown, error) = items(&fixture, &id, vec![2..=2, 9..=12, 5..=5]).await;
    assert_eq!(shown, ["run 0", "#2 AgentMessage"]);
    let error = error.expect("an error").to_error_object();
    assert_eq!(error.code, ErrorCode::LogEntryNotFound);
    assert_eq!(
        error.message,
        format!("no entry #5 in the log of session {id}; the last is #3")
    );
    assert_eq!(error.details, Some(json!({"requested": 5, "last": 3})));

    let empty = recorded(&fixture, 1, &[]).await;
    let (shown, error) = items(&fixture, &empty, vec![RangeInclusive::new(1, 1)]).await;
    assert!(shown.is_empty(), "{shown:?}");
    let error = error.expect("an error").to_error_object();
    assert_eq!(
        error.message,
        format!("the log of session {empty} has no entries")
    );
    assert_eq!(error.details, Some(json!({"requested": 1, "last": null})));
}

#[tokio::test]
async fn failed_shows_only_the_calls_that_failed_in_full() {
    let fixture = Fixture::new().await;
    let lines = [
        call(Some((1, 0)), "t1", "ls"),
        call(Some((1, 0)), "t2", "cargo test"),
        say(Some((1, 0)), "running"),
        result(Some((2, 0)), "t2", ToolStatus::Failed, "error"),
        result(Some((2, 0)), "t1", ToolStatus::Completed, "ok"),
        // A second result for a call that ended changes nothing.
        result(Some((2, 0)), "t2", ToolStatus::Completed, "ok"),
        call(Some((3, 0)), "t3", "never ends"),
    ];
    let id = recorded(&fixture, 1, &lines).await;
    let shown = logs(
        &fixture,
        &LogsRequest {
            selection: LogSelection::Failed,
            ..request(&id)
        },
    )
    .await;
    assert_eq!(brief(&shown), ["run 0", "#2 ToolCall Failed"]);
    let entry = entries(&shown)[0];
    assert_eq!(entry.input, Some(json!({"command": "cargo test"})));
    assert_eq!(entry.output.as_deref(), Some("error"));
}

#[tokio::test]
async fn full_cuts_an_output_after_its_200th_line() {
    let fixture = Fixture::new().await;
    let numbered = |count: usize| {
        (1..=count)
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let lines = [
        call(Some((1, 0)), "t1", "seq 200"),
        result(Some((1, 0)), "t1", ToolStatus::Completed, &numbered(200)),
        call(Some((1, 0)), "t2", "seq 201"),
        result(
            Some((1, 0)),
            "t2",
            ToolStatus::Completed,
            &format!("{}\n", numbered(201)),
        ),
    ];
    let id = recorded(&fixture, 1, &lines).await;
    let shown = logs(
        &fixture,
        &LogsRequest {
            selection: LogSelection::Full,
            ..request(&id)
        },
    )
    .await;
    let outputs: Vec<_> = entries(&shown)
        .iter()
        .map(|entry| entry.output.clone().expect("an output"))
        .collect();
    assert_eq!(
        outputs,
        [numbered(200), format!("{}\n… 1 more lines", numbered(200))]
    );
}

/// A call `t1`, `behind` messages after it, and then its result.
fn held_behind(behind: usize) -> Vec<Line> {
    let mut lines = vec![call(Some((1, 0)), "t1", "sleep")];
    lines.extend((0..behind).map(|_| say(Some((1, 0)), "waiting")));
    lines.push(result(Some((2, 0)), "t1", ToolStatus::Completed, "done"));
    lines
}

#[tokio::test]
async fn a_call_holds_back_1000_entries_and_then_shows_as_not_ended() {
    let fixture = Fixture::new().await;
    let id = recorded(&fixture, 1, &held_behind(1_000)).await;
    let shown = view(&fixture, &id, LogSelection::Default).await;
    assert_eq!(
        shown[..3],
        ["run 0", "#1 ToolCall Completed", "#2 AgentMessage"]
    );
    assert_eq!(shown.len(), 1_002);

    let id = recorded(&fixture, 1, &held_behind(1_001)).await;
    let shown = view(&fixture, &id, LogSelection::Default).await;
    assert_eq!(
        shown[..3],
        ["run 0", "#1 ToolCall InProgress", "#2 AgentMessage"]
    );
    assert_eq!(shown.len(), 1_003, "the late result shows nothing");

    // `--tail` keeps a ring instead, in which the result still ends the call.
    let ring = LogsRequest {
        tail: Some(1_002),
        ..request(&id)
    };
    let shown = brief(&logs(&fixture, &ring).await);
    assert_eq!(
        shown[..3],
        ["run 0", "#1 ToolCall Completed", "#2 AgentMessage"]
    );
    let ring = LogsRequest {
        tail: Some(2),
        ..request(&id)
    };
    assert_eq!(
        brief(&logs(&fixture, &ring).await),
        ["run 0", "#1001 AgentMessage", "#1002 AgentMessage"]
    );
}

/// Text of `mebibytes` MiB.
fn large(mebibytes: usize) -> String {
    "x".repeat(mebibytes << 20)
}

/// Text of `kibibytes` KiB.
fn kib(kibibytes: usize) -> String {
    "x".repeat(kibibytes << 10)
}

#[tokio::test]
async fn the_window_holds_its_bytes_inputs_included() {
    let fixture = Fixture::new().await.with_limits(OperationLimits {
        log_window_bytes: 4 << 10,
        ..OperationLimits::default()
    });
    let lines = |text_bytes| {
        [
            call(Some((1, 0)), "t1", "sleep"),
            say(Some((1, 0)), &"x".repeat(text_bytes)),
            result(Some((2, 0)), "t1", ToolStatus::Completed, "done"),
        ]
    };
    // The call and the message's overhead account for 441 bytes in the default view. The
    // same record exceeds the window in the full view because it also holds the tool input.
    let exact = recorded(&fixture, 1, &lines(3_655)).await;
    let over = recorded(&fixture, 1, &lines(3_656)).await;
    let rows = [
        (
            "exactly the window",
            &exact,
            LogSelection::Default,
            "#1 ToolCall Completed",
        ),
        (
            "the tool input tips the balance",
            &exact,
            LogSelection::Full,
            "#1 ToolCall InProgress",
        ),
        (
            "one byte past the window",
            &over,
            LogSelection::Default,
            "#1 ToolCall InProgress",
        ),
    ];
    for (name, id, selection, expected) in rows {
        assert_eq!(
            view(&fixture, id, selection).await[..2],
            ["run 0", expected],
            "{name}"
        );
    }
}

#[tokio::test]
async fn thinking_past_the_window_is_cut() {
    let fixture = Fixture::new().await.with_limits(OperationLimits {
        log_window_bytes: 1 << 20,
        ..OperationLimits::default()
    });
    // Five thoughts of 224 KiB: cut to what the window of 1 MiB has room for.
    let mut lines: Vec<_> = (0..5).map(|_| think(Some((1, 0)), &kib(224))).collect();
    lines.push(say(Some((1, 0)), "done"));
    let id = recorded(&fixture, 1, &lines).await;
    let shown = logs(
        &fixture,
        &LogsRequest {
            selection: LogSelection::Full,
            ..request(&id)
        },
    )
    .await;
    let thought = entries(&shown)[0].thought.as_ref().expect("a thought");
    assert!(thought.len() <= 1 << 20, "{}", thought.len());
    assert!(thought.len() > 896 << 10, "{}", thought.len());
}

/// A cut inside a character keeps the characters before it, within the window's bytes.
#[tokio::test]
async fn thinking_is_cut_before_a_character_the_window_splits() {
    let fixture = Fixture::new().await.with_limits(OperationLimits {
        log_window_bytes: 1_000,
        ..OperationLimits::default()
    });
    // Characters of three bytes each: the window of 1,000 bytes ends inside the 334th.
    let lines = [
        think(Some((1, 0)), &"\u{3042}".repeat(400)),
        say(Some((1, 0)), "done"),
    ];
    let id = recorded(&fixture, 1, &lines).await;
    let shown = logs(
        &fixture,
        &LogsRequest {
            selection: LogSelection::Full,
            ..request(&id)
        },
    )
    .await;
    let thought = entries(&shown)[0].thought.as_deref().expect("a thought");
    assert_eq!(thought, "\u{3042}".repeat(333));
}

#[tokio::test]
async fn since_drops_the_entries_recorded_before_it() {
    let fixture = Fixture::new().await;
    let noon = 12 * 60 * 60;
    let lines = [
        say(Some((noon, 100)), "before"),
        // Without a time of its own, an entry has the time of the entry before it.
        say(None, "before too"),
        say(Some((noon, 950)), "after"),
        say(None, "after too"),
    ];
    let id = recorded(&fixture, 1, &lines).await;
    let since = |since| LogsRequest {
        since: Some(since),
        ..request(&id)
    };
    let at = SystemTime::UNIX_EPOCH
        + Duration::from_secs(START + noon.cast_unsigned())
        + Duration::from_millis(900);
    assert_eq!(
        brief(&logs(&fixture, &since(Since::At(at))).await),
        ["run 0", "#3 AgentMessage", "#4 AgentMessage"]
    );
    // A duration before the clock's earliest time keeps every entry.
    let ago = since(Since::Ago(Duration::from_secs(u64::MAX)));
    assert_eq!(brief(&logs(&fixture, &ago).await).len(), 5);
}

#[tokio::test]
async fn a_plan_tools_result_and_a_result_of_no_call_show_nothing() {
    let fixture = Fixture::new().await;
    let todos =
        json!({"todos": [{"content": "test", "status": "in_progress", "activeForm": "testing"}]});
    let lines = [
        agent(
            Some((1, 0)),
            &json!([{"type": "tool_use", "id": "p1", "name": "TodoWrite", "input": todos}]),
        ),
        result(
            Some((1, 0)),
            "p1",
            ToolStatus::Completed,
            "Todos have been modified",
        ),
        result(Some((1, 0)), "unknown", ToolStatus::Failed, "lost"),
        say(Some((1, 0)), "done"),
    ];
    let id = recorded(&fixture, 1, &lines).await;
    assert_eq!(
        view(&fixture, &id, LogSelection::Default).await,
        ["run 0", "#1 Plan", "#2 AgentMessage"]
    );
}

#[tokio::test]
async fn skipped_lines_are_counted_once() {
    let fixture = Fixture::new().await;
    let mut record = format!("{}\n", say(Some((1, 0)), "first").json());
    record.push_str(&say(Some((1, 0)), &large(16)).json());
    record.push('\n');
    record.push_str("not json\n");
    record.push_str(&say(Some((1, 0)), "second").json());
    record.push('\n');
    // A line the harness is still writing.
    record.push_str("{\"type\":");
    let id = recorded_bytes(&fixture, 1, record.as_bytes()).await;
    let shown = logs(&fixture, &request(&id)).await;
    assert_eq!(
        brief(&shown),
        [
            "run 0",
            "#1 AgentMessage",
            "#2 AgentMessage",
            "warning LogEntriesSkipped"
        ]
    );
    let LogEvent::Warning(issue) = &shown[3] else {
        unreachable!()
    };
    assert_eq!(issue.details, Some(json!({"count": 2})));
}

#[tokio::test]
async fn a_record_is_read_up_to_the_bound_in_all() {
    let cut = |bytes: u64| vec![(IssueCode::LogRecordCut, Some(json!({ "bytes": bytes })))];
    // Lines of 1 KiB, and bounds past the first read of 64 KiB, so that the bound counts every
    // read of the record together.
    let rows = [
        ("within the bound", 65, 66 << 10, 65, vec![]),
        ("exactly the bound", 66, 66 << 10, 66, vec![]),
        (
            "a byte past the bound",
            66,
            (66 << 10) - 1,
            65,
            cut((66 << 10) - 1),
        ),
        ("far past the bound", 200, 66 << 10, 66, cut(66 << 10)),
    ];
    for (name, lines, bound, shown, warnings) in rows {
        let fixture = Fixture::new().await.with_limits(OperationLimits {
            log_record_bytes: bound,
            ..OperationLimits::default()
        });
        let id = recorded(&fixture, 1, &kib_lines(lines)).await;
        let log = logs(&fixture, &request(&id)).await;
        let seqs: Vec<u64> = entries(&log).iter().map(|entry| entry.seq).collect();
        let issues: Vec<_> = log
            .iter()
            .filter_map(|event| match event {
                LogEvent::Warning(issue) => Some((issue.code, issue.details.clone())),
                _ => None,
            })
            .collect();
        assert_eq!((seqs, issues), ((1..=shown).collect(), warnings), "{name}");
    }
}

#[tokio::test]
async fn an_item_past_the_bound_fails_naming_the_bound() {
    type Message = fn(&SessionId) -> String;
    // Lines of 1 KiB: a bound past the 66th, and one inside the first.
    let rows: [(&str, usize, Message, serde_json::Value); 2] = [
        (
            "entries before the bound",
            66 << 10,
            |id| {
                format!(
                    "no entry #68 in the log of session {id} in the first 66 KiB of the \
                     harness's record, the most the log reads; the last is #66"
                )
            },
            json!({"requested": 68, "last": 66}),
        ),
        (
            "no entry before the bound",
            1000,
            |id| {
                format!(
                    "the log of session {id} has no entries in the first 1000 bytes of the \
                     harness's record, the most the log reads"
                )
            },
            json!({"requested": 68, "last": null}),
        ),
    ];
    for (name, bound, message, details) in rows {
        let fixture = Fixture::new().await.with_limits(OperationLimits {
            log_record_bytes: bound,
            ..OperationLimits::default()
        });
        let id = recorded(&fixture, 1, &kib_lines(70)).await;
        let (shown, error) = items(&fixture, &id, vec![RangeInclusive::new(68, 68)]).await;
        assert_eq!(shown, ["warning LogRecordCut"], "{name}");
        let error = error.expect("an error").to_error_object();
        assert_eq!(
            (error.code, error.message, error.details),
            (ErrorCode::LogEntryNotFound, message(&id), Some(details)),
            "{name}"
        );
    }
}

#[tokio::test]
async fn since_a_duration_is_measured_from_the_clock() {
    let fixture = Fixture::new().await;
    let lines = [
        say(Some((3_600 - 601, 0)), "before"),
        say(Some((3_600 - 600, 0)), "after"),
    ];
    let id = recorded(&fixture, 1, &lines).await;
    fixture.clock.set(START + 3_600);
    let request = LogsRequest {
        since: Some("10m".parse().expect("a duration")),
        ..request(&id)
    };
    assert_eq!(
        brief(&logs(&fixture, &request).await),
        ["run 0", "#2 AgentMessage"]
    );
}

#[tokio::test]
async fn a_held_input_counts_as_it_lies_in_memory() {
    let fixture = Fixture::new().await.with_limits(OperationLimits {
        log_window_bytes: 1 << 20,
        ..OperationLimits::default()
    });
    let mut lines = vec![call(Some((1, 0)), "t1", "sleep")];
    // Inputs of 32 KiB of text each, which fit the window of 1 MiB together, but of 16,384
    // values each in memory, which do not.
    let zeros = json!({"command": "x", "values": vec![0; 1 << 14]});
    lines.extend((2..5).map(|n| {
        agent(
            Some((1, 0)),
            &json!([{"type": "tool_use", "id": format!("t{n}"), "name": "Bash", "input": zeros}]),
        )
    }));
    lines.push(result(Some((2, 0)), "t1", ToolStatus::Completed, "done"));
    let id = recorded(&fixture, 1, &lines).await;
    let shown = view(&fixture, &id, LogSelection::Full).await;
    assert_eq!(shown[..2], ["run 0", "#1 ToolCall InProgress"]);
}

#[tokio::test]
async fn tail_remembers_1024_calls_let_go_by_the_window() {
    let fixture = Fixture::new().await;
    let mut lines: Vec<Line> = (1..=1025)
        .map(|n| call(Some((1, 0)), &format!("t{n}"), "sleep"))
        .collect();
    lines.extend((0..1001).map(|_| say(Some((1, 0)), "waiting")));
    // The last 1,024 calls, from t2, are remembered; t1 is not.
    lines.extend(
        ["t1", "t2", "t1025"].map(|id| result(Some((2, 0)), id, ToolStatus::Completed, "done")),
    );
    let id = recorded(&fixture, 1, &lines).await;
    let request = LogsRequest {
        tail: Some(3000),
        ..request(&id)
    };
    let shown = brief(&logs(&fixture, &request).await);
    assert_eq!(
        shown[1..3],
        ["#1 ToolCall InProgress", "#2 ToolCall Completed"]
    );
    assert_eq!(shown[1025], "#1025 ToolCall Completed");
}

#[tokio::test]
async fn tail_keeps_the_window_s_bytes_of_entries_and_says_when_it_shows_fewer() {
    let fixture = Fixture::new().await.with_limits(OperationLimits {
        log_window_bytes: 4 << 10,
        ..OperationLimits::default()
    });
    let fits = [
        "run 0",
        "#2 AgentMessage",
        "#3 AgentMessage",
        "#4 AgentMessage",
        "#5 AgentMessage",
        "warning LogTailShortened",
    ];
    let over = [
        "run 0",
        "#3 AgentMessage",
        "#4 AgentMessage",
        "#5 AgentMessage",
        "warning LogTailShortened",
    ];
    let newest = ["run 0", "#5 AgentMessage", "warning LogTailShortened"];
    // The ring counts 1 KiB per message of 814 text bytes. The last four fit exactly unless
    // the fifth has an extra byte, in which case it displaces two entries. A fifth message
    // that exceeds the whole window still survives by itself.
    let rows = [
        (
            "exactly the window",
            814,
            fits.as_slice(),
            4,
            "the log shows only the last 4 of the 5 entries asked for, as together they would hold \
             more than 4 KiB",
        ),
        (
            "one byte past the window",
            815,
            over.as_slice(),
            3,
            "the log shows only the last 3 of the 5 entries asked for, as together they would hold \
             more than 4 KiB",
        ),
        (
            "the newest alone exceeds the window",
            4_096,
            newest.as_slice(),
            1,
            "the log shows only the last 1 of the 5 entries asked for, as together they would hold \
             more than 4 KiB",
        ),
    ];
    for (name, last_bytes, expected, count, message) in rows {
        let mut lines: Vec<Line> = (0..4)
            .map(|_| say(Some((1, 0)), &"x".repeat(814)))
            .collect();
        lines.push(say(Some((1, 0)), &"y".repeat(last_bytes)));
        let id = recorded(&fixture, 1, &lines).await;
        let request = LogsRequest {
            tail: Some(5),
            ..request(&id)
        };
        let shown = logs(&fixture, &request).await;
        assert_eq!(brief(&shown), expected, "{name}");
        let Some(LogEvent::Warning(warning)) = shown.last() else {
            panic!("{name}: expected a warning last");
        };
        assert_eq!(
            warning.details,
            Some(json!({"requested": 5, "shown": count})),
            "{name}"
        );
        assert_eq!(warning.message, message, "{name}");
    }
}

#[tokio::test]
async fn tail_counts_an_output_that_ends_a_call_in_it() {
    let fixture = Fixture::new().await.with_limits(OperationLimits {
        log_window_bytes: 1 << 20,
        ..OperationLimits::default()
    });
    // Calls the window lets go of, then outputs of 192 KiB each that end them in the ring. The
    // ring counts W = 220,838 bytes for the five calls and the 1,001 waiting messages (measured
    // with empty outputs), and each output byte adds one: W + 4 * 196,608 = 1,007,270 fits the
    // window of 1,048,576 bytes, and W + 5 * 196,608 = 1,203,878 does not, so the last four calls
    // fit and five do not.
    let mut lines: Vec<Line> = (1..=5)
        .map(|n| call(Some((1, 0)), &format!("t{n}"), "sleep"))
        .collect();
    lines.extend((0..1001).map(|_| say(Some((1, 0)), "waiting")));
    lines.extend((1..=5).map(|n| {
        result(
            Some((2, 0)),
            &format!("t{n}"),
            ToolStatus::Completed,
            &kib(192),
        )
    }));
    let id = recorded(&fixture, 1, &lines).await;
    let request = LogsRequest {
        selection: LogSelection::Full,
        tail: Some(3000),
        ..request(&id)
    };
    let shown = logs(&fixture, &request).await;
    let brief = brief(&shown);
    assert_eq!(
        brief[..5],
        [
            "run 0",
            "#2 ToolCall Completed",
            "#3 ToolCall Completed",
            "#4 ToolCall Completed",
            "#5 ToolCall Completed",
        ]
    );
    let Some(LogEvent::Warning(warning)) = shown.last() else {
        panic!("a warning last");
    };
    assert_eq!(
        warning.details,
        Some(json!({"requested": 3000, "shown": 1005}))
    );
}

#[tokio::test]
async fn entries_go_to_their_runs_after_the_clock_went_back() {
    // An entry after the third run's activation and before the second's, and one after both.
    for (name, seconds) in [("between", 360), ("after both", 720)] {
        let fixture = Fixture::new().await;
        let id = recorded(&fixture, 1, &[say(Some((seconds, 0)), "an answer")]).await;
        // Three runs activated at 0, 10, and 5 minutes, in record order: the clock went back
        // between the second and the third.
        for minutes in [10, 5] {
            fixture.clock.set(START + minutes * 60);
            fixture
                .resume(&id)
                .finish(&fixture.cx, COMPLETED)
                .expect("finished");
        }
        assert_eq!(
            view(&fixture, &id, LogSelection::Default).await,
            ["run 0", "run 10", "run 5", "#1 AgentMessage"],
            "{name}"
        );
    }
}
