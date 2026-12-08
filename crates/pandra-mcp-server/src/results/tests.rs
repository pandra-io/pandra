//! What `read_logs` makes of a log whose text grows past what the server keeps, and of the
//! warnings `pandra logs` reports beside it.

use pandra_backend::{ProgramRun, ScriptEnd};
use pandra_ops::session::log_text;
use pandra_protocol::{
    ActivityEvent, ActivityKind, ErrorCode, ErrorObject, Issue, IssueCode, LogActivity, LogEvent,
    Origin,
};
use serde_json::{Value, json};

use super::{LOG_CUT, logs};

/// An entry of the log that shows `input` in full.
fn entry(seq: u64, input: Value) -> LogEvent {
    LogEvent::Activity(LogActivity {
        activity: ActivityEvent {
            update: ActivityKind::ToolCall,
            text: None,
            tool_call_id: None,
            title: Some(format!("call {seq}")),
            kind: None,
            status: None,
            entries: None,
        },
        seq,
        recorded_at: None,
        error: None,
        input: Some(input),
        output: None,
        thought: None,
    })
}

/// `events` as `pandra logs --json` prints them, ended as `end`.
fn printed(events: &[LogEvent], end: ScriptEnd) -> ProgramRun {
    let mut stdout = Vec::new();
    for event in events {
        stdout.extend(serde_json::to_vec(event).expect("an event is JSON"));
        stdout.push(b'\n');
    }
    ProgramRun {
        end,
        stdout: Some(stdout),
    }
}

/// The text of a result's one block.
fn text(result: &rmcp::model::CallToolResult) -> String {
    let value = serde_json::to_value(result).expect("a result is JSON");
    value["content"][0]["text"]
        .as_str()
        .expect("a text block")
        .to_owned()
}

#[test]
fn a_rendered_log_past_the_bound_ends_with_its_last_whole_entry() {
    // An input nested 100 deep around 5000 numbers is about 10 KiB as JSON and shown indented,
    // up to 1 MiB, so 24 of them fit the command's output but not the text.
    let mut input = json!(vec![1; 5000]);
    for _ in 0..100 {
        input = json!([input]);
    }
    let entries: Vec<LogEvent> = (1..=24).map(|seq| entry(seq, input.clone())).collect();
    let run = printed(&entries, ScriptEnd::Exited(0));
    assert!(
        run.stdout.as_ref().map_or(0, Vec::len) < 1024 * 1024,
        "the command's output is far within its bound"
    );
    let mut expected = String::new();
    for entry in &entries {
        let shown = log_text(entry);
        if expected.len() + shown.len() + LOG_CUT.len() > 16 * 1024 * 1024 {
            break;
        }
        expected.push_str(&shown);
    }
    expected.push_str(LOG_CUT);

    let (result, _) = logs(&run);

    let text = text(&result);
    assert_eq!(result.is_error, Some(false));
    assert!(text.len() <= 16 * 1024 * 1024, "{} bytes", text.len());
    assert!(
        text == expected,
        "the text ends {:?}",
        &text[text.len() - 200..]
    );
}

#[test]
fn an_error_after_a_full_text_is_the_result() {
    let mut input = json!(vec![1; 5000]);
    for _ in 0..100 {
        input = json!([input]);
    }
    let mut events: Vec<LogEvent> = (1..=24).map(|seq| entry(seq, input.clone())).collect();
    let warning = Issue {
        code: IssueCode::LogEntriesSkipped,
        message: "1 line was left out".to_owned(),
        details: None,
    };
    let failure = ErrorObject {
        code: ErrorCode::LogEntryNotFound,
        origin: Origin::Pandra,
        message: "there is no entry 99".to_owned(),
        issues: Vec::new(),
        details: None,
        remediation: Vec::new(),
    };
    events.push(LogEvent::Warning(warning.clone()));
    events.push(LogEvent::Error(failure));
    let run = printed(&events, ScriptEnd::Exited(1));

    let (result, warnings) = logs(&run);

    assert_eq!(result.is_error, Some(true));
    let document: Value = serde_json::from_str(&text(&result)).expect("an error document");
    assert_eq!(document["error"]["code"], "log_entry_not_found");
    assert_eq!(warnings, [warning]);
}

#[test]
fn the_log_s_warnings_are_given_beside_its_text() {
    let warning = Issue {
        code: IssueCode::RecordInvalid,
        message: "the transcript cannot be read".to_owned(),
        details: None,
    };
    let first = entry(1, json!({"a": 1}));
    let run = printed(
        &[first.clone(), LogEvent::Warning(warning.clone())],
        ScriptEnd::Exited(0),
    );

    let (result, warnings) = logs(&run);

    assert_eq!(text(&result), log_text(&first).trim_end_matches('\n'));
    assert_eq!(warnings, [warning]);
}
