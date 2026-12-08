//! How a tool's result is made from its commands' output: documents passed on, `list_agents`
//! and `wait_sessions` combined, a log rendered as text, and output past the 16 MiB kept.

use std::fs;
use std::time::{Duration, UNIX_EPOCH};

use pandra_mcp_server::ServeOptions;
use pandra_ops::session::log_text;
use pandra_protocol::{
    ActivityEvent, ActivityKind, ErrorObject, InteractionMode, LogActivity, LogEvent, LogRun,
    Origin, RunId, Timestamp, Usage,
};
use pandra_test_support::TempDir;
use serde_json::{Value, json};

use crate::fixture::{Served, error_code, is_error, script, text};

/// A script that prints the file named by its last argument, the session or the profile of `guild
/// list`, with `.out` added, and exits with the code in the file with `.exit` added, or 0. `agent
/// list` prints `agents.out`.
const PRINTS: &str = r#"dir=$(dirname "$0")
for arg in "$@"; do name=$arg; done
case "$*" in *"agent list"*) name=agents;; esac
case "$name" in --profile=*) name=${name#--profile=};; esac
cat "$dir/$name.out"
exit "$(cat "$dir/$name.exit" 2>/dev/null || echo 0)"
"#;

/// A server whose `pandra` prints `outputs`, each a file name, its output, and its exit code.
async fn printing(outputs: &[(&str, &str, i32)]) -> Served {
    let temp = TempDir::new();
    script(temp.path(), PRINTS);
    for (name, output, exit) in outputs {
        write(temp.path(), name, output, *exit);
    }
    Served::start(temp, ServeOptions::default()).await
}

fn write(dir: &std::path::Path, name: &str, output: &str, exit: i32) {
    fs::write(dir.join(format!("{name}.out")), output).expect("write the output");
    fs::write(dir.join(format!("{name}.exit")), exit.to_string()).expect("write the exit code");
}

/// An error document of `code`, as a command prints it.
fn error_document(code: &str) -> String {
    format!(
        r#"{{"schema_version":"1.0","error":{{"code":"{code}","origin":"pandra","message":"m","issues":[],"details":null,"remediation":[]}}}}"#
    )
}

/// A `session wait` document of the session whose ID is 32 times `digit`.
fn wait_document(digit: char, running: &str, outcome: &str) -> String {
    let session: String = std::iter::repeat_n(digit, 32).collect();
    format!(
        r#"{{"schema_version":"1.0","session_id":"{session}","run_id":"4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b","running":{running},"outcome":{outcome},"exit_code":null,"usage":null,"skills":null,"answer":null,"error":null,"warnings":[]}}"#
    )
}

#[tokio::test]
async fn each_tool_shapes_its_output() {
    let agents = r#"{"schema_version":"1.0","agents":[]}"#;
    let b = wait_document('b', "false", r#""completed""#);
    let a = wait_document('a', "false", r#""completed""#);
    let running = wait_document('c', "true", "null");
    let failed = wait_document('d', "false", r#""failed""#);
    let ended = wait_document('e', "false", r#""completed""#);
    let missing = error_document("session_not_found");
    let mut served = printing(&[
        ("ok", "{\"sent\":1}\n", 0),
        ("bad", &format!("{missing}\n"), 1),
        ("agents", &format!("{agents}\n"), 0),
        (
            "none",
            &format!("{}\n", error_document("guild_not_found")),
            1,
        ),
        (
            "broken",
            &format!("{}\n", error_document("configuration_invalid")),
            1,
        ),
        ("a", &format!("{a}\n"), 0),
        ("b", &format!("{b}\n"), 0),
        ("running", &format!("{running}\n"), 124),
        ("failed", &format!("{failed}\n"), 1),
        ("ended", &format!("{ended}\n"), 124),
        ("missing", &format!("{missing}\n"), 2),
    ])
    .await;
    let rows: Vec<(&str, &str, Value, bool, String)> = vec![
        (
            "exit 0",
            "send_message",
            json!({"session": "ok", "prompt": "p"}),
            false,
            "{\"sent\":1}".to_owned(),
        ),
        (
            "exit 1 with an error document",
            "send_message",
            json!({"session": "bad", "prompt": "p"}),
            true,
            missing.clone(),
        ),
        (
            "a directory without a guild",
            "list_agents",
            json!({"profile": "none"}),
            false,
            agents.to_owned(),
        ),
        (
            "a guild that fails otherwise",
            "list_agents",
            json!({"profile": "broken"}),
            true,
            error_document("configuration_invalid"),
        ),
        (
            "a guild and the agents",
            "list_agents",
            json!({"profile": "ok"}),
            false,
            format!("{{\"sent\":1}}\n{agents}"),
        ),
        (
            "sessions in the order given",
            "wait_sessions",
            json!({"sessions": ["b", "a"]}),
            false,
            format!("{b}\n{a}"),
        ),
        (
            "wait documents whatever their exit code",
            "wait_sessions",
            json!({"sessions": ["running", "failed", "ended"]}),
            false,
            format!("{running}\n{failed}\n{ended}"),
        ),
        (
            "an error line among the sessions",
            "wait_sessions",
            json!({"sessions": ["missing", "a"]}),
            true,
            format!("{missing}\n{a}"),
        ),
    ];
    for (name, tool, arguments, error, expected) in rows {
        let result = served.call(tool, arguments).await;
        assert_eq!(is_error(&result), error, "{name}: {result}");
        assert_eq!(text(&result), expected, "{name}");
    }
}

#[tokio::test]
async fn an_output_that_is_no_document_or_an_agent_listing_that_fails_is_an_error() {
    let a = wait_document('a', "false", r#""completed""#);
    let mut served = printing(&[
        ("a", &format!("{a}\n"), 0),
        ("garbage", "not a document\n", 0),
        (
            "none",
            &format!("{}\n", error_document("guild_not_found")),
            1,
        ),
        (
            "agents",
            &format!("{}\n", error_document("record_invalid")),
            1,
        ),
    ])
    .await;

    // A line that is no document is an error of its own, beside the other session's line.
    let result = served
        .call("wait_sessions", json!({"sessions": ["garbage", "a"]}))
        .await;
    assert!(is_error(&result), "{result}");
    let lines: Vec<&str> = text(&result).lines().collect();
    let first: Value = serde_json::from_str(lines[0]).expect("an error document");
    assert_eq!(first["error"]["code"], "io_error");
    assert_eq!(lines[1], a);

    // A failing agent listing fails the tool, after a guild that is not there.
    let result = served.call("list_agents", json!({"profile": "none"})).await;
    assert!(is_error(&result), "{result}");
    assert_eq!(text(&result), error_document("record_invalid"));
}

/// 2026-11-17T06:10:03Z.
const STARTED: u64 = 1_794_895_803;

fn version() -> LogEvent {
    LogEvent::Version {
        schema_version: "1.0".to_owned(),
    }
}

fn run() -> LogEvent {
    LogEvent::Run(LogRun {
        run_id: "5ab43a2c9d1e4f60a7b8c9d0e1f2a3b4"
            .parse::<RunId>()
            .expect("a run ID"),
        mode: InteractionMode::Headless,
        started_at: Timestamp::from_system_time(UNIX_EPOCH + Duration::from_secs(STARTED)),
        ended_at: None,
        outcome: None,
        usage: Usage {
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: None,
            cost_usd: None,
        },
    })
}

fn activity(seq: u64, text: String) -> LogEvent {
    LogEvent::Activity(LogActivity {
        activity: ActivityEvent {
            update: ActivityKind::AgentMessage,
            text: Some(text),
            tool_call_id: None,
            title: None,
            kind: None,
            status: None,
            entries: None,
        },
        seq,
        recorded_at: None,
        error: None,
        input: None,
        output: None,
        thought: None,
    })
}

/// `events` as `pandra logs --json` prints them.
fn lines(events: &[LogEvent]) -> String {
    let mut text = String::new();
    for event in events {
        text.push_str(&serde_json::to_string(event).expect("an event is JSON"));
        text.push('\n');
    }
    text
}

#[tokio::test]
async fn logs_are_text_and_their_errors_documents() {
    let first = activity(1, "first".to_owned());
    let second = activity(2, "second".to_owned());
    let failure = LogEvent::Error(ErrorObject {
        code: pandra_protocol::ErrorCode::SessionBusy,
        origin: Origin::Pandra,
        message: "busy".to_owned(),
        issues: Vec::new(),
        details: None,
        remediation: Vec::new(),
    });
    let usage = error_document("usage_error");
    let mut served = printing(&[
        (
            "log",
            &lines(&[version(), run(), first.clone(), second.clone()]),
            0,
        ),
        ("failing", &lines(&[version(), run(), failure]), 1),
        ("usage", &format!("{usage}\n"), 2),
        (
            "broken",
            &format!("{}not an event\n", lines(&[version()])),
            0,
        ),
    ])
    .await;

    let result = served.call("read_logs", json!({"session": "log"})).await;
    assert!(!is_error(&result), "{result}");
    let expected = [run(), first, second]
        .iter()
        .map(log_text)
        .collect::<String>();
    assert_eq!(text(&result), expected.trim_end_matches('\n'));

    let result = served
        .call("read_logs", json!({"session": "failing"}))
        .await;
    assert!(is_error(&result), "{result}");
    assert_eq!(error_code(&result), "session_busy");

    let result = served.call("read_logs", json!({"session": "usage"})).await;
    assert!(is_error(&result), "{result}");
    assert_eq!(text(&result), usage);

    // A line after the version that is no log event is the command's failure to report.
    let result = served.call("read_logs", json!({"session": "broken"})).await;
    assert!(is_error(&result), "{result}");
    assert_eq!(error_code(&result), "io_error");
}

#[tokio::test]
async fn a_log_past_the_bound_ends_with_its_last_whole_entry() {
    const KEPT: usize = 16 * 1024 * 1024;
    // Entries of distinct lengths, so that an entry too many or too few ends the text otherwise.
    let mut events = vec![version(), run()];
    let mut log = lines(&events);
    let mut last_whole = None;
    let mut seq = 0;
    while log.len() <= KEPT + 100_000 {
        seq += 1;
        let entry = activity(
            seq,
            format!(
                "#{seq} {}",
                "x".repeat(4000 + usize::try_from(seq % 997).expect("a small length"))
            ),
        );
        log.push_str(&lines(std::slice::from_ref(&entry)));
        if log.len() <= KEPT {
            last_whole = Some(entry.clone());
        }
        events.push(entry);
    }
    let last_whole = last_whole.expect("an entry within the bound");
    let big = "x".repeat(KEPT + 1);
    let a = wait_document('a', "false", r#""completed""#);
    let mut served = printing(&[
        ("long", &log, 0),
        ("big", &big, 0),
        ("a", &format!("{a}\n"), 0),
    ])
    .await;

    let result = served.call("read_logs", json!({"session": "long"})).await;
    assert!(!is_error(&result), "{}", &text(&result)[..200]);
    let ending = format!(
        "{}… log cut at 16 MiB; item, tail, or since shows the rest",
        log_text(&last_whole)
    );
    assert!(
        text(&result).ends_with(&ending),
        "ends with {:?}",
        &text(&result)[text(&result).len() - 300..]
    );

    let result = served
        .call("wait_sessions", json!({"sessions": ["big", "a"]}))
        .await;
    assert!(is_error(&result), "{result}");
    let lines: Vec<&str> = text(&result).lines().collect();
    let first: Value = serde_json::from_str(lines[0]).expect("an error document");
    assert_eq!(first["error"]["code"], "io_error");
    assert_eq!(lines[1], a);
}
