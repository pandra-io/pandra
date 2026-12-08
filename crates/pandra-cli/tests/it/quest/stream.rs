//! A quest's `--json` stream line by line: valid lines, the quest's own line, each run's lines in
//! order, the quest's answer, and the usage of every run.

use serde_json::{Value, json};

use super::{fixture, quest};
use crate::common::{schema, text};
use crate::runs::stream;

/// A quest's `--json` stream gives valid lines without times: its own line once after the
/// preflight's progress, then each run's lines in order, each naming its run's step, then the
/// quest's answer and its result with the usage of every run.
#[test]
fn the_json_stream_gives_each_run_s_lines_in_order() {
    let fixture = fixture();

    let out = quest(
        &fixture,
        &[
            "quest",
            "run",
            "change",
            "--prompt",
            "Add a flag.",
            "--json",
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "");
    let events = stream(&out.stdout);
    let validator = schema("quest-event.schema.json");
    for event in &events {
        assert!(validator.is_valid(event), "{event}");
        assert!(event.get("recorded_at").is_none(), "no times: {event}");
    }
    let kind = |event: &Value| event["type"].as_str().unwrap_or_default().to_owned();
    // The quest's line comes once the preflight's progress ends, before the first run.
    let at = events.iter().position(|event| event["type"] == "quest");
    let before: Vec<String> = events[..at.unwrap_or_default()].iter().map(kind).collect();
    assert_eq!(before, ["version", "progress"], "{events:?}");
    // A run's progress and answers carry the step its `step` line started, until its
    // `step_result`.
    let mut running: Option<&Value> = None;
    for event in &events {
        match event["type"].as_str().unwrap_or_default() {
            "step" => running = Some(&event["step"]),
            "progress" | "answer" if running.is_some() => {
                assert_eq!(Some(&event["step"]), running, "{event}");
            }
            "step_result" => running = None,
            _ => {}
        }
    }
    // Every line but progress and a run's answers, in order: a step line with the step its check
    // checks and its turn, and the quest's own answer, once, with no step.
    let lines: Vec<(String, &str, Option<&str>, Option<u64>)> = events
        .iter()
        .filter(|event| event["type"] != "progress")
        .filter(|event| event["type"] != "answer" || event["step"].is_null())
        .map(|event| {
            (
                kind(event),
                event["step"].as_str().unwrap_or_default(),
                event["check_of"].as_str(),
                event["turn"].as_u64(),
            )
        })
        .collect();
    let row = |kind: &str, step, check_of, turn| (kind.to_owned(), step, check_of, turn);
    assert_eq!(
        lines,
        [
            row("version", "", None, None),
            row("quest", "", None, None),
            row("step", "implement", None, Some(1)),
            row("session", "implement", None, None),
            row("step_result", "implement", None, None),
            row("step", "code", Some("implement"), Some(1)),
            row("session", "code", None, None),
            row("step_result", "code", None, None),
            row("step", "implement", None, Some(2)),
            row("session", "implement", None, None),
            row("step_result", "implement", None, None),
            row("step", "code", Some("implement"), Some(2)),
            row("session", "code", None, None),
            row("step_result", "code", None, None),
            row("step", "note", None, Some(1)),
            row("session", "note", None, None),
            row("step_result", "note", None, None),
            row("answer", "", None, None),
            row("result", "", None, None),
        ]
    );
    let quest = &events[at.unwrap_or_default()];
    let result = &events[events.len() - 1];
    assert_eq!(
        (&quest["name"], &quest["attempt"], &quest["id"]),
        (&json!("change"), &json!(1), &result["quest_id"])
    );
    assert_eq!(events[events.len() - 2]["text"], "Released.");
    // The quest's usage sums its five runs, in three sessions, of 10 input and 5 output tokens.
    assert_eq!(
        (
            &result["usage"]["input_tokens"],
            &result["usage"]["output_tokens"]
        ),
        (&json!(50), &json!(25))
    );
}
