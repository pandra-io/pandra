//! Pandra's answer tool: the handshake, the `submit` tool that checks a call against the run's
//! output schema and records it in the answer file, and the bounds of a run's use of it, which
//! a server started again in the same run goes on from.

use std::fs;
use std::path::{Path, PathBuf};

use pandra_mcp_server::answer::{AnswerToolLimits, serve_answer_tool};
use pandra_ops::{OutputSchema, parse_output_schema};
use pandra_test_support::TempDir;
use serde_json::{Value, json};

const MIB: usize = 1024 * 1024;

/// The schema of the rows: an object whose `count` is an integer of at least 10.
fn schema() -> OutputSchema {
    parse_output_schema(
        Path::new("schema.json"),
        br#"{"type":"object","properties":{"count":{"type":"integer","minimum":10}},"required":["count"]}"#,
    )
    .expect("the schema is valid")
}

/// The answer file of a run, in a directory of its own.
struct Run {
    _dir: TempDir,
    answer: PathBuf,
}

impl Run {
    fn new() -> Self {
        let dir = TempDir::new();
        let answer = dir.path().join("pandra-answer.json");
        Self { _dir: dir, answer }
    }

    /// Serves `lines`, each with its line end, on a server with `limits`: its answers, in order,
    /// and whether it ended without an error.
    fn serve(&self, limits: AnswerToolLimits, lines: &[String]) -> (Vec<Value>, bool) {
        let input: String = lines
            .iter()
            .flat_map(|line| [line.as_str(), "\n"])
            .collect();
        let mut output = Vec::new();
        let ended = serve_answer_tool(
            schema(),
            &self.answer,
            limits,
            input.as_bytes(),
            &mut output,
        );
        let answers = output
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).expect("each answer is JSON"))
            .collect();
        (answers, ended.is_ok())
    }

    /// The answer file.
    fn answer(&self) -> Value {
        let bytes = fs::read(&self.answer).expect("the answer file is written");
        serde_json::from_slice(&bytes).expect("the answer file is JSON")
    }
}

/// The limits of a whole run.
const RUN: AnswerToolLimits = AnswerToolLimits::RUN;

/// A `tools/call` of `submit` with `arguments`.
fn call(id: u64, arguments: &Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {"name": "submit", "arguments": arguments},
    })
    .to_string()
}

/// A `ping` whose line, with its line end, has exactly `size` bytes.
fn ping(id: u64, size: usize) -> String {
    let empty = json!({"jsonrpc": "2.0", "id": id, "method": "ping", "params": {"pad": ""}});
    let pad = size - empty.to_string().len() - 1;
    json!({"jsonrpc": "2.0", "id": id, "method": "ping", "params": {"pad": "x".repeat(pad)}})
        .to_string()
}

/// An `initialize` asking for `version`.
fn initialize(version: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": 0,
        "method": "initialize",
        "params": {
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"},
        },
    })
    .to_string()
}

/// The text of a call's answer.
fn text(answer: &Value) -> &str {
    answer["result"]["content"][0]["text"]
        .as_str()
        .expect("a call's answer has a text")
}

/// Whether a call's answer is an error result.
fn is_error(answer: &Value) -> bool {
    answer["result"]["isError"] == json!(true)
}

const NO_MORE: &str = "No more answers are taken in this run.";

#[test]
fn the_tool_s_input_schema_is_the_output_schema() {
    let run = Run::new();
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
    let (answers, ended) = run.serve(RUN, &[list]);
    assert!(ended);
    let tools = answers[0]["result"]["tools"]
        .as_array()
        .expect("a list of tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "submit");
    assert_eq!(tools[0]["inputSchema"], schema().value);
}

#[test]
fn a_matching_call_is_recorded() {
    let run = Run::new();
    let (answers, _) = run.serve(RUN, &[call(1, &json!({"count": 12}))]);
    assert_eq!(text(&answers[0]), "Answer recorded. End your turn now.");
    assert!(!is_error(&answers[0]), "{}", answers[0]);
    assert_eq!(
        run.answer(),
        json!({"status": "accepted", "answer": {"count": 12}})
    );
}

#[test]
fn a_wrong_call_is_refused_with_its_reasons() {
    let run = Run::new();
    let (answers, _) = run.serve(RUN, &[call(1, &json!({"count": "x"}))]);
    assert!(is_error(&answers[0]), "{}", answers[0]);
    let text = text(&answers[0]);
    assert!(
        text.starts_with("The answer does not match the schema: "),
        "{text}"
    );
    assert!(text.contains("/count"), "{text}");
    assert!(
        text.ends_with("Call submit again with a corrected answer."),
        "{text}"
    );
    let file = run.answer();
    assert_eq!(file["status"], "refused");
    assert_eq!(file["answer"], json!({"count": "x"}));
    let reasons = file["reasons"].as_array().expect("a list of reasons");
    assert!(
        reasons
            .iter()
            .any(|reason| reason.as_str().is_some_and(|r| r.contains("/count"))),
        "{file}"
    );
}

#[test]
fn a_refused_call_keeps_an_accepted_answer() {
    let run = Run::new();
    run.serve(
        RUN,
        &[
            call(1, &json!({"count": 12})),
            call(2, &json!({"count": 3})),
        ],
    );
    assert_eq!(
        run.answer(),
        json!({"status": "accepted", "answer": {"count": 12}})
    );
}

#[test]
fn the_fifth_refused_call_ends_the_answers() {
    let run = Run::new();
    let mut lines = vec![call(1, &json!({"count": 12}))];
    lines.extend((2..=7).map(|id| call(id, &json!({"count": 3}))));
    let (answers, ended) = run.serve(RUN, &lines);
    assert!(ended);
    // The fourth refused call still asks for another.
    assert!(
        text(&answers[4]).ends_with("Call submit again with a corrected answer."),
        "{}",
        answers[4]
    );
    let fifth = text(&answers[5]);
    assert!(fifth.contains("/count"), "{fifth}");
    assert!(fifth.ends_with(NO_MORE), "{fifth}");
    assert_eq!(text(&answers[6]), NO_MORE);
    assert!(is_error(&answers[6]), "{}", answers[6]);
    let file = run.answer();
    assert_eq!(file["status"], "exhausted", "{file}");
}

#[test]
fn arguments_of_more_than_1_mib_are_refused() {
    // `{"count":12,"pad":""}` is 21 bytes.
    let cases = [
        ("at the limit", MIB - 21, "accepted"),
        ("past it", MIB - 20, "refused"),
    ];
    for (name, pad, status) in cases {
        let run = Run::new();
        let arguments = json!({"count": 12, "pad": "x".repeat(pad)});
        run.serve(RUN, &[call(1, &arguments)]);
        assert_eq!(run.answer()["status"], status, "{name}");
    }
}

#[test]
fn a_line_of_more_than_2_mib_ends_the_server() {
    let cases = [
        ("at the limit", 2 * MIB + 1, true),
        ("past it", 2 * MIB + 2, false),
    ];
    for (name, size, answered) in cases {
        let run = Run::new();
        let (answers, ended) = run.serve(RUN, &[ping(1, size)]);
        assert_eq!(ended, answered, "{name}");
        assert_eq!(answers.len(), usize::from(answered), "{name}");
    }
}

#[test]
fn the_calls_of_a_run_are_bounded() {
    let run = Run::new();
    let limits = AnswerToolLimits { calls: 2, ..RUN };
    let lines: Vec<String> = (1..=3).map(|id| call(id, &json!({"count": 12}))).collect();
    let (answers, ended) = run.serve(limits, &lines);
    assert!(!ended);
    assert_eq!(answers.len(), 2);
    assert_eq!(run.answer()["status"], "exhausted");
}

#[test]
fn the_reads_of_a_run_are_bounded() {
    let run = Run::new();
    let limits = AnswerToolLimits { read: 4096, ..RUN };
    let lines: Vec<String> = (1..=50).map(|id| ping(id, 100)).collect();
    let (answers, ended) = run.serve(limits, &lines);
    assert!(!ended);
    assert_eq!(
        answers.len(),
        40,
        "4,000 bytes are answered, the 41st ping is not"
    );
    assert_eq!(run.answer()["status"], "exhausted");
}

#[test]
fn a_server_started_again_goes_on_from_the_reads() {
    let run = Run::new();
    let limits = AnswerToolLimits { read: 4096, ..RUN };
    let first = initialize("2025-11-25");
    let rest = 3000 - first.len() - 1;
    let (_, ended) = run.serve(
        limits,
        &[first, ping(1, rest / 2), ping(2, rest - rest / 2)],
    );
    assert!(ended);
    let (answers, ended) = run.serve(limits, &[ping(3, 1200)]);
    assert!(!ended);
    assert_eq!(answers, Vec::<Value>::new());
    assert_eq!(run.answer()["status"], "exhausted");
}

#[test]
fn a_server_started_again_goes_on_from_the_calls() {
    let run = Run::new();
    let limits = AnswerToolLimits { calls: 2, ..RUN };
    let accepted = call(1, &json!({"count": 12}));
    run.serve(limits, &[accepted.clone(), accepted.clone()]);
    let (answers, ended) = run.serve(limits, &[accepted]);
    assert!(!ended);
    assert_eq!(answers, Vec::<Value>::new());
    assert_eq!(run.answer()["status"], "exhausted");
}

#[test]
fn a_server_started_again_goes_on_from_the_refused_calls() {
    let run = Run::new();
    let refused = call(1, &json!({"count": 3}));
    run.serve(RUN, &vec![refused.clone(); 4]);
    let (answers, _) = run.serve(RUN, &[refused]);
    assert!(text(&answers[0]).ends_with(NO_MORE), "{}", answers[0]);
    assert_eq!(run.answer()["status"], "exhausted");
}

#[test]
fn a_server_started_again_keeps_an_accepted_answer() {
    let run = Run::new();
    run.serve(RUN, &[call(1, &json!({"count": 12}))]);
    run.serve(RUN, &[call(2, &json!({"count": 3}))]);
    assert_eq!(
        run.answer(),
        json!({"status": "accepted", "answer": {"count": 12}})
    );
}

#[test]
fn the_record_that_ends_the_budget_can_always_be_written() {
    let run = Run::new();
    // The written budget's reserve, 2 MiB and 4 KiB, and 1,700 bytes more. A call with 500 bytes
    // of padding is charged 917: 256 for the counts, 552 for the answer file, and 109 for the
    // reply. One call fits and a second does not, but a second would fit (1,616) if replies were
    // not charged.
    let limits = AnswerToolLimits {
        written: 2 * 1024 * 1024 + 4096 + 1700,
        ..RUN
    };
    let first = json!({"count": 12, "pad": "a".repeat(500)});
    let (answers, ended) = run.serve(limits, &[call(1, &first)]);
    assert!(ended);
    assert_eq!(text(&answers[0]), "Answer recorded. End your turn now.");
    let second = json!({"count": 13, "pad": "b".repeat(500)});
    let (answers, ended) = run.serve(limits, &[call(2, &second)]);
    assert!(!ended);
    assert_eq!(answers, Vec::<Value>::new());
    let file = run.answer();
    assert_eq!(file["status"], "exhausted", "{file}");
    assert_ne!(file["answer"], second);
    // The budget is spent whole: a server started again answers nothing.
    let (answers, ended) = run.serve(limits, &[ping(3, 100)]);
    assert!(!ended);
    assert_eq!(answers, Vec::<Value>::new());
}

#[test]
fn counts_that_cannot_be_read_end_the_server() {
    let run = Run::new();
    let mut used = run.answer.clone().into_os_string();
    used.push(".used");
    fs::write(&used, "not JSON").expect("the counts are written");
    let (answers, ended) = run.serve(RUN, &[ping(1, 100)]);
    assert!(!ended);
    assert_eq!(answers, Vec::<Value>::new());
    assert_eq!(run.answer()["status"], "exhausted");
}

#[test]
fn the_protocol_version_is_negotiated() {
    let cases = [
        ("known", "2025-06-18", "2025-06-18"),
        ("unknown", "2099-01-01", "2025-11-25"),
    ];
    for (name, asked, answered) in cases {
        let run = Run::new();
        let (answers, _) = run.serve(RUN, &[initialize(asked)]);
        let result = &answers[0]["result"];
        assert_eq!(result["protocolVersion"], answered, "{name}");
        assert_eq!(result["serverInfo"]["name"], "pandra-answer", "{name}");
        assert_eq!(result["capabilities"], json!({"tools": {}}), "{name}");
    }
}
