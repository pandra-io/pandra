use std::time::{Duration, UNIX_EPOCH};

use pandra_protocol::{
    ActivityEvent, ActivityKind, InteractionMode, LogActivity, LogEvent, LogRun, Outcome,
    PlanEntry, PlanPriority, PlanStatus, RunId, Timestamp, ToolKind, ToolStatus, Usage,
};
use serde_json::json;

use super::log_text;

/// 2026-11-17T06:10:03Z.
const STARTED: u64 = 1_794_895_803;

fn activity(seq: u64, update: ActivityKind) -> LogActivity {
    LogActivity {
        activity: ActivityEvent {
            update,
            text: None,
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
    }
}

fn message(seq: u64, update: ActivityKind, text: &str) -> String {
    let mut entry = activity(seq, update);
    entry.activity.text = Some(text.to_owned());
    log_text(&LogEvent::Activity(entry))
}

fn call(status: ToolStatus) -> LogActivity {
    let mut entry = activity(3, ActivityKind::ToolCall);
    entry.activity.title = Some("Bash: cargo test".to_owned());
    entry.activity.kind = Some(ToolKind::Execute);
    entry.activity.status = Some(status);
    entry
}

fn run(cost: Option<f64>, outcome: Option<Outcome>) -> String {
    log_text(&LogEvent::Run(LogRun {
        run_id: "5ab43a2c9d1e4f60a7b8c9d0e1f2a3b4"
            .parse::<RunId>()
            .expect("a run ID"),
        mode: InteractionMode::Headless,
        started_at: Timestamp::from_system_time(UNIX_EPOCH + Duration::from_secs(STARTED)),
        ended_at: None,
        outcome,
        usage: Usage {
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: None,
            cost_usd: cost,
        },
    }))
}

#[test]
fn a_run_s_header_names_it_and_its_cost_when_known() {
    assert_eq!(
        run(Some(0.0012), Some(Outcome::Completed)),
        "── run 5ab43a2c  2026-11-17T06:10:03Z  headless  completed  $0.0012\n"
    );
    assert_eq!(
        run(None, None),
        "── run 5ab43a2c  2026-11-17T06:10:03Z  headless  running\n"
    );
}

#[test]
fn each_entry_takes_its_line_after_its_number() {
    assert_eq!(
        message(1, ActivityKind::UserMessage, "Review it."),
        " #1 > Review it.\n"
    );
    assert_eq!(
        message(9, ActivityKind::AgentMessage, "Done."),
        " #9 Done.\n"
    );
    assert_eq!(
        message(10, ActivityKind::AgentMessage, "Done."),
        "#10 Done.\n"
    );
    let shown = |status| log_text(&LogEvent::Activity(call(status)));
    assert_eq!(shown(ToolStatus::Completed), " #3 ✓ Bash: cargo test\n");
    assert_eq!(shown(ToolStatus::InProgress), " #3 … Bash: cargo test\n");
    let mut failed = call(ToolStatus::Failed);
    failed.error = Some("failures:\n    auth::compare\ntest result: FAILED".to_owned());
    assert_eq!(
        log_text(&LogEvent::Activity(failed)),
        " #3 ✗ Bash: cargo test\n      failures:\n          auth::compare\n      test result: FAILED\n"
    );
}

#[test]
fn a_message_s_later_lines_are_indented() {
    assert_eq!(
        message(2, ActivityKind::AgentMessage, "First.\n\nThird.\n"),
        " #2 First.\n\n    Third.\n"
    );
}

#[test]
fn a_plan_counts_its_done_entries_and_names_the_one_in_progress() {
    let entry = |content: &str, status| PlanEntry {
        content: content.to_owned(),
        priority: PlanPriority::Medium,
        status,
    };
    let mut plan = activity(4, ActivityKind::Plan);
    plan.activity.entries = Some(vec![
        entry("Read", PlanStatus::Completed),
        entry("Test \u{1B}[2J", PlanStatus::InProgress),
        entry("Fix", PlanStatus::Pending),
    ]);
    assert_eq!(
        log_text(&LogEvent::Activity(plan.clone())),
        " #4 Plan: 1 of 3 done; now: Test \\u{1b}[2J\n"
    );
    plan.activity.entries = Some(vec![entry("Read", PlanStatus::Completed)]);
    assert_eq!(
        log_text(&LogEvent::Activity(plan)),
        " #4 Plan: 1 of 1 done\n"
    );
}

#[test]
fn an_entry_in_full_adds_its_blocks_and_a_failed_call_its_whole_output() {
    let mut full = call(ToolStatus::Failed);
    full.error = Some("last".to_owned());
    full.thought = Some("Run the tests.".to_owned());
    full.input = Some(json!({"command": "cargo test"}));
    full.output = Some("first\nlast".to_owned());
    assert_eq!(
        log_text(&LogEvent::Activity(full)),
        concat!(
            " #3 ✗ Bash: cargo test\n",
            "    thinking:\n      Run the tests.\n",
            "    input:\n      {\n        \"command\": \"cargo test\"\n      }\n",
            "    output:\n      first\n      last\n",
        )
    );
}

#[test]
fn an_input_is_cut_at_1_mib_once_indented() {
    // About 20 KB as JSON; indented 128 levels deep, each zero takes a line of 259 bytes.
    let mut input = json!(vec![0; 10_000]);
    for _ in 0..127 {
        input = json!([input]);
    }
    let with_input = |input| {
        let mut full = call(ToolStatus::Completed);
        full.input = Some(input);
        log_text(&LogEvent::Activity(full))
    };
    let shown = with_input(input);
    assert!(
        shown.starts_with(" #3 ✓ Bash: cargo test\n    input:\n      [\n        [\n"),
        "{}",
        shown.chars().take(80).collect::<String>()
    );
    assert!(
        shown.ends_with("\n      … input cut at 1 MiB; --json shows it whole\n"),
        "{} bytes",
        shown.len()
    );
    // 1 MiB of indented JSON, plus the block's indent on each line and the last line.
    assert!(
        (1_048_576..1_100_000).contains(&shown.len()),
        "{} bytes",
        shown.len()
    );
    // A string is its text and two quotes: 1 MiB of JSON is shown whole, one byte more is cut.
    assert!(!with_input(json!("a".repeat(1_048_574))).contains("input cut"));
    assert!(with_input(json!("a".repeat(1_048_575))).ends_with("--json shows it whole\n"));
}
