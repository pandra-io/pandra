//! Black-box tests of `pandra session logs` and `pandra logs` on a session whose fake harness wrote
//! its record of the conversation as Claude Code does.

use std::io::{BufRead as _, BufReader, Read as _};
use std::process::Stdio;

use pandra_test_support::{PROMPT_ACK, Scenario, Step};
use rustix::process::Signal;
use serde_json::{Value, json};

use crate::common::{assert_valid, schema, text};
use crate::runs::{PATIENCE, RunFixture, insert_before, signal, stream};

/// The prompt the run sends, which the record holds as its first entry.
const PROMPT: &str = "Review it.";

/// A run that answers as [`Scenario::answer`] does and, before its result, appends to its record a
/// prompt, a message with a control character and a tab, a failed call, a call that succeeds, and
/// the answer: 6 entries.
fn recording() -> Scenario {
    let line = |kind: &str, content: Value| record_line(kind, &content);
    let call = |id: &str, name: &str, input: Value| {
        line(
            "assistant",
            json!([{"type": "tool_use", "id": id, "name": name, "input": input}]),
        )
    };
    let result = |id: &str, failed: bool, output: &str| {
        line(
            "user",
            json!([{"type": "tool_result", "tool_use_id": id, "is_error": failed, "content": output}]),
        )
    };
    let says = |text: &str| line("assistant", json!([{"type": "text", "text": text}]));
    let mut scenario = Scenario::answer("Done.");
    insert_before(
        &mut scenario,
        "result",
        [
            line("user", json!(PROMPT)),
            says("Looking.\nIt prints \u{1b}[31mred\tand a tab.\u{202e}\u{7f}"),
            call("toolu_01", "Bash", json!({"command": "ls \u{1b}[2J"})),
            result(
                "toolu_01",
                true,
                "one\ntwo\nthree \u{1b}[2J\nfour\nexit status 2",
            ),
            call("toolu_02", "Read", json!({"file_path": "pandra.toml"})),
            result("toolu_02", false, "[agent]"),
            says("Done."),
        ],
    );
    scenario
}

/// The step that appends to the run's record a line of `kind` with `content`, as Claude Code
/// records a message.
fn record_line(kind: &str, content: &Value) -> Step {
    Step::AppendFile {
        path: "${env:CLAUDE_CONFIG_DIR}/projects/pandra/${arg:--session-id|--resume}.jsonl"
            .to_owned(),
        text: json!({
            "type": kind,
            "timestamp": "${now}",
            "message": {"role": kind, "content": content},
        })
        .to_string(),
    }
}

/// A fixture whose one session has run [`recording`] once, and the session's ID.
fn recorded() -> (RunFixture, String) {
    let fixture = RunFixture::new(&recording());
    let out = fixture.pandra(["run", ".", "--prompt", PROMPT]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();
    (fixture, id)
}

#[test]
fn session_logs_shows_each_entry_and_logs_prints_the_same() {
    let (fixture, id) = recorded();
    let out = fixture.pandra(["session", "logs", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "");
    let shown = text(&out.stdout);
    let (header, entries) = shown.split_once('\n').expect("a header line");
    assert!(header.starts_with("── run "), "{header}");
    assert!(
        header.ends_with("  headless  completed  $0.0000"),
        "{header}"
    );
    assert_eq!(
        entries,
        concat!(
            " #1 > Review it.\n",
            " #2 Looking.\n",
            "    It prints \\u{1b}[31mred\tand a tab.\\u{202e}\\u{7f}\n",
            " #3 ✗ Bash: ls \\u{1b}[2J\n",
            "      three \\u{1b}[2J\n",
            "      four\n",
            "      exit status 2\n",
            " #4 ✓ Read: pandra.toml\n",
            " #5 Done.\n",
        )
    );
    let short = fixture.pandra(["logs", &id]);
    assert_eq!(short.status.code(), Some(0), "{}", text(&short.stderr));
    assert_eq!(text(&short.stdout), shown);
}

#[test]
fn logs_json_follows_the_schema_line_by_line() {
    let (fixture, id) = recorded();
    let out = fixture.pandra(["logs", &id, "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let lines = stream(&out.stdout);
    let validator = schema("session-logs-event.schema.json");
    for line in &lines {
        assert!(validator.is_valid(line), "{line}");
    }
    let types: Vec<&str> = lines
        .iter()
        .map(|line| line["type"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        types,
        [
            "version", "run", "activity", "activity", "activity", "activity", "activity"
        ]
    );
    assert_eq!(
        lines[3]["text"],
        "Looking.\nIt prints \u{1b}[31mred\tand a tab.\u{202e}\u{7f}"
    );
    assert_eq!(lines[4]["error"], "three \u{1b}[2J\nfour\nexit status 2");
    let raw = text(&out.stdout);
    assert!(raw.contains(r"\u202e\u007f"), "{raw}");
    for c in ['\u{1b}', '\u{202e}', '\u{7f}'] {
        assert!(!raw.contains(c), "{c:?} in {raw:?}");
    }
}

#[test]
fn a_warning_goes_to_standard_error_and_with_json_to_standard_output() {
    let mut scenario = Scenario::answer("Done.");
    let garbage = Step::AppendFile {
        path: "${env:CLAUDE_CONFIG_DIR}/projects/pandra/${arg:--session-id|--resume}.jsonl"
            .to_owned(),
        text: "not a line of the record".to_owned(),
    };
    insert_before(&mut scenario, "result", [garbage]);
    let fixture = RunFixture::new(&scenario);
    let out = fixture.pandra(["run", ".", "--prompt", PROMPT]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();

    let out = fixture.pandra(["logs", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    assert!(shown.starts_with("── run "), "{shown}");
    assert_eq!(shown.lines().count(), 1, "{shown}");
    assert_eq!(
        text(&out.stderr),
        "warning: 1 line of the harness's record was longer than 16 MiB or not in a form Pandra \
         reads, so the log leaves it out\n"
    );

    let out = fixture.pandra(["logs", &id, "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "");
    let lines = stream(&out.stdout);
    let types: Vec<&str> = lines
        .iter()
        .map(|line| line["type"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(types, ["version", "run", "warning"]);
    assert_eq!(lines[2]["code"], "log_entries_skipped");
}

#[test]
fn an_item_past_the_last_fails_with_log_entry_not_found() {
    let (fixture, id) = recorded();
    let out = fixture.pandra(["logs", &id, "--item", "4..99"]);
    assert_eq!(out.status.code(), Some(1));
    let shown = text(&out.stdout);
    assert!(shown.contains(" #4 ") && shown.contains(" #5 "), "{shown}");
    assert!(text(&out.stderr).contains("#5"), "{}", text(&out.stderr));
    let out = fixture.pandra(["logs", &id, "--item", "4..99", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let lines = stream(&out.stdout);
    let types: Vec<&str> = lines
        .iter()
        .map(|line| line["type"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(types, ["version", "run", "activity", "activity", "error"]);
    let last = lines.last().expect("an error line");
    assert_eq!(last["code"], "log_entry_not_found");
    assert_valid("session-logs-event.schema.json", last);
}

#[test]
fn a_refused_item_is_a_usage_error() {
    let fixture = RunFixture::new(&Scenario::answer("Done."));
    for extra in [&["--item", "0"][..], &["--item", "5..3"]] {
        let out = fixture.pandra(["logs", "s"].iter().chain(extra));
        assert_eq!(
            out.status.code(),
            Some(2),
            "{extra:?}: {}",
            text(&out.stderr)
        );
    }
}

#[test]
fn a_bad_since_is_named_escaped() {
    let fixture = RunFixture::new(&Scenario::answer("Done."));
    let out = fixture.pandra(["logs", "s", "--since", "\u{1b}[31m"]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = text(&out.stderr);
    assert!(stderr.contains(r"'\u{1b}[31m'"), "{stderr}");
    assert!(!stderr.contains('\u{1b}'), "{stderr:?}");
}

#[test]
fn a_closed_standard_output_ends_the_command_quietly() {
    let (fixture, id) = recorded();
    for args in [&["logs", id.as_str()][..], &["logs", &id, "--json"]] {
        let mut child = fixture
            .command(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start pandra");
        drop(child.stdout.take());
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .expect("piped")
            .read_to_string(&mut stderr)
            .expect("read stderr");
        let status = child.wait().expect("wait for pandra");
        assert_eq!(status.code(), Some(0), "{args:?}: {stderr}");
        assert_eq!(stderr, "", "{args:?}");
    }
}

#[test]
fn sigint_ends_a_followed_log_with_130() {
    // A run that records its prompt, then waits until it is interrupted.
    let mut scenario = Scenario::slow_until_interrupt().with_transcript();
    let acked = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Expect { ack: Some(ack), .. } if ack == PROMPT_ACK))
        .expect("the scenario takes the prompt");
    scenario
        .steps
        .insert(acked + 1, record_line("user", &json!(PROMPT)));
    let fixture = RunFixture::new(&scenario);
    let run = fixture.spawn(["run", ".", "--prompt", PROMPT]);
    fixture.harness.wait_for(PROMPT_ACK, PATIENCE);
    let mut logs = fixture.spawn(["logs", &fixture.session_id(), "--follow"]);
    let mut stdout = BufReader::new(logs.stdout.take().expect("the log's output"));
    // The run's header and its first entry show before the log waits for more.
    let mut shown = String::new();
    while !shown.contains("#1 > ") {
        let read = stdout.read_line(&mut shown).expect("the log's lines");
        assert_ne!(read, 0, "the log ended before its first entry: {shown}");
    }

    signal(&logs, Signal::INT);
    let out = logs.wait_with_output().expect("wait for the log");
    let mut rest = String::new();
    stdout
        .read_to_string(&mut rest)
        .expect("the rest of the log");

    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "");
    assert!(!rest.contains("── run "), "nothing more: {rest}");
    signal(&run, Signal::INT);
    run.wait_with_output().expect("wait for the run");
}
