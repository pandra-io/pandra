//! A resume reports its own cost: Claude Code counts the cost it restores for the conversation in
//! the total it reports, so the run leaves out the cost of the conversation's record, read from the
//! record's end.

use std::fs;
use std::path::Path;

use pandra_ops::OperationLimits;
use pandra_ops::session::SessionChoice;
use serde_json::{Value, json};

use pandra_test_support::Scenario;

use super::{ANSWER, Fixture, request, resume_request, session_of};

/// The `total_cost_usd` the fake harness reports at the end of a turn.
const REPORTED: f64 = 0.000_035;

/// A `cost-state` line of the conversation `session` that sets `cost`, as Claude Code writes one.
fn cost_state(session: &str, cost: f64) -> Value {
    json!({
        "type": "cost-state",
        "sessionId": session,
        "totalCostUSD": cost,
        "totalAPIDuration": 843,
        "totalAPIDurationWithoutRetries": 829,
        "totalToolDuration": 0,
        "totalLinesAdded": 0,
        "totalLinesRemoved": 0,
        "totalDuration": 3226,
        "startTime": 1_795_285_482_353_u64,
        "modelUsage": {"claude-haiku": {
            "inputTokens": 2,
            "outputTokens": 3,
            "cacheReadInputTokens": 26_774,
            "cacheCreationInputTokens": 16_356,
            "webSearchRequests": 0,
            "costUSD": cost
        }}
    })
}

/// The record of the conversation `native` with two costs of its own, as [`cost_state`] writes
/// them, and lines the read skips. The last of the two wins; a line that sets no cost, and one
/// past the length read, are skipped. The line between the costs is longer than one read of the
/// record, so the cost that wins is past the first.
fn record(native: &str) -> String {
    let mut long = cost_state(native, 0.000_005);
    long["padding"] = json!("x".repeat(64 << 10));
    let lines = [
        cost_state(native, 0.000_02),
        json!({"type": "user", "message": {"role": "user", "content": "x".repeat(64 << 10)}}),
        cost_state(native, 0.000_01),
        long,
    ];
    lines.map(|line| format!("{line}\n")).concat()
}

/// The bytes of the end of the record that the rows with a small bound read.
const TAIL: usize = 4 << 10;

/// A line of `bytes` bytes, its line end included, that sets no cost.
fn filler(bytes: usize) -> String {
    let frame = r#"{"type":"user","padding":""}"#.len() + 1;
    let padding = "x".repeat(bytes - frame);
    format!("{}\n", json!({"type": "user", "padding": padding}))
}

/// A record of the conversation `native` longer than [`TAIL`]: a line that sets another cost
/// before the tail, then a line that sets `last` and starts `early` bytes before the tail, and
/// lines that fill the tail.
fn tailed(native: &str, last: f64, early: usize) -> String {
    let last = format!("{}\n", cost_state(native, last));
    format!(
        "{}\n{}{last}{}",
        cost_state(native, 0.000_02),
        filler(TAIL),
        filler(TAIL + early - last.len())
    )
}

/// What a row puts at the path of the record of the conversation, given its native ID.
type Place = fn(&str, &Path);

#[tokio::test]
async fn a_resume_leaves_out_the_restored_cost() {
    let small = OperationLimits {
        restored_cost_bytes: TAIL,
        ..OperationLimits::default()
    };
    let rows: [(&str, OperationLimits, Place, f64); 7] = [
        (
            "no record of the conversation",
            OperationLimits::default(),
            |_, _| (),
            REPORTED,
        ),
        (
            "a record with costs",
            OperationLimits::default(),
            |native, path| fs::write(path, record(native)).expect("write the record"),
            REPORTED - 0.000_01,
        ),
        (
            // The guest of a VM run can write the home.
            "a link in place of the record",
            OperationLimits::default(),
            |native, path| {
                let target = path.with_extension("target");
                fs::write(&target, record(native)).expect("write the record");
                std::os::unix::fs::symlink(&target, path).expect("link the record");
            },
            REPORTED,
        ),
        (
            "the last cost at the first byte of the tail",
            small,
            |native, path| fs::write(path, tailed(native, 0.000_01, 0)).expect("write the record"),
            REPORTED - 0.000_01,
        ),
        (
            // Claude Code writes the line when a process ends, so it is usually the last.
            "the last cost as the record's last line",
            small,
            |native, path| {
                let record = format!(
                    "{}\n{}{}\n",
                    cost_state(native, 0.000_02),
                    filler(TAIL),
                    cost_state(native, 0.000_01)
                );
                fs::write(path, record).expect("write the record");
            },
            REPORTED - 0.000_01,
        ),
        (
            // The read starts at the record's first byte, so its first line is whole.
            "a record as long as the tail",
            small,
            |native, path| {
                let first = format!("{}\n", cost_state(native, 0.000_01));
                let record = format!("{first}{}", filler(TAIL - first.len()));
                fs::write(path, record).expect("write the record");
            },
            REPORTED - 0.000_01,
        ),
        (
            // The tail cuts the line, so the read starts at the line after it.
            "the last cost one byte before the tail",
            small,
            |native, path| fs::write(path, tailed(native, 0.000_01, 1)).expect("write the record"),
            REPORTED,
        ),
    ];
    for (name, limits, place, want) in rows {
        let f = Fixture::with_limits(&Scenario::answer(ANSWER), limits).await;
        let first = f.run(request()).await;
        let id = session_of(&first);
        let conversation = f.record(&id).conversation.expect("a conversation");
        let path = conversation.path.expect("the record's path");
        let path = Path::new(&path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create its directory");
        place(&conversation.id, path);

        let resumed = f
            .resume(resume_request(SessionChoice::Named(id.to_string())))
            .await;

        assert_eq!(resumed.exit_code(), 0, "{name}: {:?}", resumed.result);
        let cost = resumed.result.usage.cost_usd.expect("a cost");
        assert!((cost - want).abs() < 1e-12, "{name}: {cost}, not {want}");
        let [_, run] = f.record(&id).runs.try_into().expect("two runs");
        let recorded = f.run_record(&run.run_id).usage.cost_usd;
        assert_eq!(recorded, Some(cost), "{name}: the run record's cost");
    }
}
