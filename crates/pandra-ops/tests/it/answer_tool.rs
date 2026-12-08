//! Runs with an output schema on Pi, which answers it through Pandra's answer tool: the fake
//! harness writes the answer file as the tool's server would and ends the tool's call around it,
//! and the run reads the file, reminds the agent once, and fails without an accepted answer.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{OutputSchemaSource, PromptChoice, RunOutcome, RunRequest};
use pandra_protocol::{ErrorCode, Event, HarnessKind, InteractionMode, Outcome, PermissionMode};
use pandra_state::launch_dir;
use pandra_test_support::{Invocation, PROMPT_ACK, Scenario, Step};
use serde_json::{Value, json};

use crate::common::runs::{self, RunFixture, acknowledged};

/// The schema of the rows' answers.
const SCHEMA: &str =
    r#"{"type":"object","properties":{"verdict":{"type":"string"}},"required":["verdict"]}"#;

/// The run's answer tool in Pi's naming, from the run's ID the launch gives the harness.
const TOOL: &str = "mcp__pandra_answer_${head8:env:PANDRA_RUN_ID}__submit";

/// The answer file, in the session's home, which is Pi's agent directory.
const ANSWER_FILE: &str = "${env:PI_CODING_AGENT_DIR}/pandra-answer.json";

/// How long a row waits for the fake to reach a step.
const DEADLINE: Duration = Duration::from_secs(20);

/// A Pi run of the project whose answer must match [`SCHEMA`], written into `f`'s directory.
fn request(f: &RunFixture) -> RunRequest {
    let schema = f.temp.path().join("verdict.schema.json");
    fs::write(&schema, SCHEMA).expect("write the schema");
    RunRequest {
        prompt: PromptChoice::Text("Review it.".to_owned()),
        harness: Some(HarnessKind::Pi),
        output_schema: Some(OutputSchemaSource::File(schema)),
        options: pandra_ops::RunOptions {
            permission: Some(PermissionMode::Bypass),
            ..pandra_ops::RunOptions::default()
        },
        ..runs::request()
    }
}

/// A call `id` of the run's answer tool that writes `record` to the answer file, as the tool's
/// server does, or writes nothing.
fn call(id: &str, record: Option<&Value>) -> Vec<Step> {
    call_writing(id, record.map(Value::to_string))
}

/// A call `id` of the run's answer tool that writes `contents` to the answer file, or nothing.
fn call_writing(id: &str, contents: Option<String>) -> Vec<Step> {
    let mut steps = vec![Step::Emit(json!({
        "type": "tool_execution_start",
        "toolCallId": id,
        "toolName": TOOL,
        "args": {},
    }))];
    if let Some(contents) = contents {
        steps.push(Step::WriteFile {
            path: ANSWER_FILE.to_owned(),
            contents,
        });
    }
    steps.push(Step::Emit(json!({
        "type": "tool_execution_end",
        "toolCallId": id,
        "toolName": TOOL,
        "result": {"content": []},
        "isError": false,
    })));
    steps
}

/// An `accepted` record of `size` bytes, its verdict padded to that size.
fn padded(size: usize) -> String {
    let (head, tail) = (r#"{"status":"accepted","answer":{"verdict":""#, r#""}}"#);
    format!("{head}{}{tail}", "x".repeat(size - head.len() - tail.len()))
}

/// The `accepted` record of `answer`.
fn accepted(answer: &Value) -> Value {
    json!({"status": "accepted", "answer": answer})
}

/// Where the first turn's answer comes in `scenario`.
fn answer_at(scenario: &Scenario) -> usize {
    scenario
        .steps
        .iter()
        .position(|step| {
            matches!(step, Step::Emit(line) if line.pointer("/message/role") == Some(&json!("assistant")))
        })
        .expect("the first turn's answer")
}

/// A new session whose first turn makes the calls `calls` before it answers.
fn first_turn(calls: Vec<Step>) -> Scenario {
    let mut scenario = Scenario::pi_answer("Done.");
    let at = answer_at(&scenario);
    scenario.steps.splice(at..at, calls);
    scenario
}

/// `scenario` taking one more turn, the reminder's, which makes the calls `calls`.
fn reminder_turn(mut scenario: Scenario, calls: Vec<Step>) -> Scenario {
    let mut steps = vec![
        Step::expect(json!({"type": "prompt"}))
            .bind("reminder_id", "/id")
            .bind("reminder_text", "/message"),
        Step::Emit(json!({
            "id": "${reminder_id}",
            "type": "response",
            "command": "prompt",
            "success": true,
            "data": {"disposition": "started"},
        })),
        Step::Emit(json!({
            "type": "message_end",
            "message": {"role": "user", "content": [{"type": "text", "text": "${reminder_text}"}]},
        })),
    ];
    steps.extend(calls);
    steps.extend([
        Step::Emit(json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "content": [{"type": "text", "text": "Done again."}],
                "stopReason": "stop",
                "usage": {"input": 10, "output": 2, "cacheRead": 0, "cacheWrite": 0, "cost": {"total": 0}},
            },
        })),
        Step::Emit(json!({"type": "agent_settled", "aborted": false})),
    ]);
    // Before the end of the input and the exit.
    let end = scenario.steps.len() - 2;
    scenario.steps.splice(end..end, steps);
    scenario
}

/// A new session whose first turn makes the calls `calls`, then stays in its turn until the run
/// aborts it.
fn aborted_turn(calls: Vec<Step>) -> Scenario {
    let mut scenario = Scenario::pi_answer("Done.");
    let at = answer_at(&scenario);
    scenario.steps.truncate(at);
    scenario.steps.extend(calls);
    scenario.steps.extend([
        Step::expect(json!({"type": "abort"})).bind("abort_id", "/id"),
        Step::Emit(json!({
            "id": "${abort_id}",
            "type": "response",
            "command": "abort",
            "success": true,
        })),
        Step::Emit(json!({"type": "agent_settled", "aborted": true})),
        Step::WaitEof,
        Step::Exit(0),
    ]);
    scenario
}

/// The `[Pandra]` messages the fake read.
fn reminders(invocation: &Invocation) -> Vec<String> {
    invocation
        .stdin
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|line| line["message"].as_str().map(str::to_owned))
        .filter(|message| message.starts_with("[Pandra] "))
        .collect()
}

/// The answer server of the run that `invocation` started.
fn server(invocation: &Invocation) -> String {
    let run = invocation.env.get("PANDRA_RUN_ID").expect("the run's ID");
    format!("pandra-answer-{}", &run[..8])
}

/// The argument after `flag`.
fn after<'a>(invocation: &'a Invocation, flag: &str) -> Vec<&'a str> {
    invocation
        .argv
        .windows(2)
        .filter(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_str())
        .collect()
}

/// The data of the run's one answer.
fn answer_data(f: &RunFixture) -> Option<Value> {
    let [answer] = f.answers().try_into().expect("one answer");
    answer.data
}

/// The error of a failed run, which must be `output_schema_mismatch`, with its details.
fn mismatch(f: &RunFixture, outcome: &RunOutcome) -> Value {
    assert_eq!(outcome.result.outcome, Outcome::Failed, "{:?}", f.errors());
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::OutputSchemaMismatch, "{error:?}");
    error.details.unwrap_or(Value::Null)
}

/// Waits for the file `name` of the fake's directory to exist.
fn wait_for(dir: &Path, name: &str) {
    let start = Instant::now();
    while !dir.join(name).exists() {
        assert!(start.elapsed() < DEADLINE, "the fake reaches {name}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn an_accepted_call_answers_the_run() {
    let scenario = first_turn(call("c1", Some(&accepted(&json!({"verdict": "ok"})))))
        .recording_file("${env:PI_CODING_AGENT_DIR}/mcp.json", "mcp.json");
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&scenario)
        .config_file("")
        .build()
        .await;

    let outcome = f.run(request(&f)).await;

    assert_eq!(outcome.exit_code(), 0, "{:?}", f.errors());
    assert_eq!(answer_data(&f), Some(json!({"verdict": "ok"})));
    let [start] = f.conversations().try_into().expect("one start");
    assert_eq!(reminders(&start), Vec::<String>::new());
    let written = fs::read(f.temp.path().join("bin/mcp.json")).expect("Pi's mcp.json");
    let config: Value = serde_json::from_slice(&written).expect("JSON");
    let entry = &config["mcpServers"][server(&start)];
    let args: Vec<&str> = entry["args"]
        .as_array()
        .expect("the server's arguments")
        .iter()
        .map(|arg| arg.as_str().expect("a string"))
        .collect();
    let home = start.env.get("PI_CODING_AGENT_DIR").expect("Pi's home");
    let [tool, schema_flag, schema, answer_flag, answer] = args[..] else {
        panic!("five arguments: {args:?}");
    };
    assert_eq!(
        [tool, schema_flag, answer_flag],
        ["__answer-tool", "--schema", "--answer"]
    );
    assert!(
        schema.ends_with("/output-schema.json") && !schema.starts_with(home.as_str()),
        "the schema in the run's directory: {args:?}"
    );
    assert_eq!(answer, format!("{home}/pandra-answer.json"));
    assert_eq!(entry["exposure"], "direct");
}

/// A refused call is no answer: the run reminds the agent once, and fails when the reminder's turn
/// makes no call either.
#[tokio::test]
async fn a_run_without_an_accepted_call_is_reminded_once_then_fails() {
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&reminder_turn(
            first_turn(call(
                "c1",
                Some(&json!({"status": "refused", "answer": {"verdict": 5}, "reasons": ["/verdict must be a string"]})),
            )),
            Vec::new(),
        ))
        .config_file("")
        .build()
        .await;

    let outcome = f.run(request(&f)).await;

    let details = mismatch(&f, &outcome);
    assert_eq!(details["answer"], Value::Null);
    let [start] = f.conversations().try_into().expect("one start");
    assert_eq!(
        reminders(&start),
        [format!(
            "[Pandra] Your turns ended without an accepted call of the `submit` tool of the `{}` MCP server. Call it now with your final answer.",
            server(&start)
        )]
    );
}

#[tokio::test]
async fn exhausted_answers_fail_the_run_and_stop_its_turn() {
    let calls = [
        call("c1", Some(&accepted(&json!({"verdict": "first"})))),
        call(
            "c2",
            Some(&json!({
                "status": "exhausted",
                "answer": {"verdict": 5},
                "reasons": ["/verdict must be a string"],
            })),
        ),
    ]
    .concat();
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&aborted_turn(calls))
        .config_file("")
        .build()
        .await;

    let outcome = f.run(request(&f)).await;

    let details = mismatch(&f, &outcome);
    assert_eq!(
        details,
        json!({"answer": {"verdict": 5}, "errors": ["/verdict must be a string"]})
    );
    let [start] = f.conversations().try_into().expect("one start");
    assert!(
        start
            .stdin
            .iter()
            .any(|line| line.contains(r#""type":"abort""#)),
        "{:?}",
        start.stdin
    );
}

/// The host checks an accepted value again: one the schema refuses is no answer, so the run
/// reminds the agent and then fails.
#[tokio::test]
async fn an_accepted_value_the_schema_refuses_fails() {
    let scenario = reminder_turn(
        first_turn(call("c1", Some(&accepted(&json!({"verdict": 5}))))),
        Vec::new(),
    );
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&scenario)
        .config_file("")
        .build()
        .await;

    let outcome = f.run(request(&f)).await;

    mismatch(&f, &outcome);
    assert_eq!(outcome.exit_code(), 1);
    let [start] = f.conversations().try_into().expect("one start");
    assert_eq!(reminders(&start).len(), 1, "{:?}", start.stdin);
}

/// A resume is a run of its own: the first run's answer file does not answer it, and its server,
/// instruction, and reminder carry its own run's ID.
#[tokio::test]
async fn a_resume_answers_through_its_own_server() {
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&first_turn(call(
            "c1",
            Some(&accepted(&json!({"verdict": "first"}))),
        )))
        .config_file("")
        .build()
        .await;
    let first = f.run(request(&f)).await;
    assert_eq!(first.exit_code(), 0, "{:?}", f.errors());
    let resumed = reminder_turn(
        Scenario::pi_resumed("Done."),
        call("c2", Some(&accepted(&json!({"verdict": "second"})))),
    )
    .recording_file("${env:PI_CODING_AGENT_DIR}/mcp.json", "mcp.json");
    f.play(&resumed);
    f.forget_events();
    let schema = f.temp.path().join("verdict.schema.json");

    let outcome = f
        .resume(ResumeRequest {
            session: SessionChoice::Named(first.result.session_id.expect("a session").to_string()),
            prompt: ResumePrompt::Text("Again.".to_owned()),
            output_schema: Some(OutputSchemaSource::File(schema)),
            interaction: InteractionMode::Headless,
            options: pandra_ops::RunOptions {
                permission: Some(PermissionMode::Bypass),
                ..pandra_ops::RunOptions::default()
            },
        })
        .await;

    assert_eq!(outcome.exit_code(), 0, "{:?}", f.errors());
    assert_eq!(answer_data(&f), Some(json!({"verdict": "second"})));
    let [before, start] = f.conversations().try_into().expect("two starts");
    let own = server(&start);
    assert_ne!(own, server(&before));
    assert_eq!(
        reminders(&start),
        [format!(
            "[Pandra] Your turns ended without an accepted call of the `submit` tool of the `{own}` MCP server. Call it now with your final answer."
        )]
    );
    let instruction = format!(
        "When your work is done, call the `submit` tool of the `{own}` MCP server once, with your final answer as its arguments. Do not write the answer as text."
    );
    assert!(
        after(&start, "--append-system-prompt").contains(&instruction.as_str()),
        "{:?}",
        start.argv
    );
    let written = fs::read(f.temp.path().join("bin/mcp.json")).expect("Pi's mcp.json");
    let config: Value = serde_json::from_slice(&written).expect("JSON");
    let names: Vec<&String> = config["mcpServers"]
        .as_object()
        .expect("the servers")
        .keys()
        .collect();
    assert_eq!(names, [&own]);
}

/// A FIFO planted at the answer file's path during the run fails the run instead of blocking
/// its read.
#[tokio::test]
async fn a_fifo_at_the_answer_file_fails_without_blocking() {
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&Scenario::pi_answer("Done."))
        .config_file("")
        .build()
        .await;
    let bin = f.harness().path_dir().to_owned();
    let mut steps = vec![
        Step::WriteFile {
            path: bin.join("home").to_str().expect("UTF-8").to_owned(),
            contents: "${env:PI_CODING_AGENT_DIR}".to_owned(),
        },
        Step::WriteFile {
            path: bin.join("home.done").to_str().expect("UTF-8").to_owned(),
            contents: String::new(),
        },
        Step::WaitFile("planted".to_owned()),
    ];
    steps.extend(call("c1", None));
    f.play(&aborted_turn(steps));
    let plant = async {
        tokio::task::spawn_blocking(move || {
            wait_for(&bin, "home.done");
            let home = fs::read_to_string(bin.join("home")).expect("Pi's home");
            let status = Command::new("mkfifo")
                .arg(Path::new(&home).join("pandra-answer.json"))
                .status()
                .expect("run mkfifo");
            assert!(status.success(), "mkfifo");
            fs::write(bin.join("planted"), "").expect("let the fake go on");
        })
        .await
        .expect("the planting thread");
    };

    let (outcome, ()) = tokio::join!(f.run(request(&f)), plant);

    mismatch(&f, &outcome);
}

/// The tool takes 20 calls, so the run reads the file at no more than 21 ends of a call: the
/// 22nd fails the run and stops its turn.
#[tokio::test]
async fn the_22nd_end_of_a_call_fails_the_run() {
    let calls: Vec<Step> = (1..=22)
        .flat_map(|n| call(&format!("c{n}"), None))
        .collect();
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&aborted_turn(calls))
        .config_file("")
        .build()
        .await;

    let outcome = f.run(request(&f)).await;

    mismatch(&f, &outcome);
    let [start] = f.conversations().try_into().expect("one start");
    assert!(
        start
            .stdin
            .iter()
            .any(|line| line.contains(r#""type":"abort""#)),
        "{:?}",
        start.stdin
    );
}

/// An answer file of exactly 2 MiB is read whole.
#[tokio::test]
async fn an_answer_file_at_its_bound_answers() {
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&first_turn(call_writing(
            "c1",
            Some(padded(2 * 1024 * 1024)),
        )))
        .config_file("")
        .build()
        .await;

    let outcome = f.run(request(&f)).await;

    assert_eq!(outcome.exit_code(), 0, "{:?}", f.errors());
}

/// An answer file over 2 MiB, or one that holds no record of the tool, fails the run and stops its
/// turn.
#[tokio::test]
async fn an_unreadable_answer_file_fails_the_run_and_stops_its_turn() {
    let rows = [
        (
            "over 2 MiB",
            padded(2 * 1024 * 1024 + 1),
            "is larger than 2 MiB",
        ),
        (
            "not a record",
            r#"{"verdict":"ok"}"#.to_owned(),
            "does not hold an answer",
        ),
    ];
    for (row, contents, why) in rows {
        let f = RunFixture::builder()
            .program("pi")
            .scenario(&aborted_turn(call_writing("c1", Some(contents))))
            .config_file("")
            .build()
            .await;

        let outcome = f.run(request(&f)).await;

        mismatch(&f, &outcome);
        let message = f.last_error().message;
        assert!(message.contains(why), "{row}: {message}");
        let [start] = f.conversations().try_into().expect("one start");
        assert!(
            start
                .stdin
                .iter()
                .any(|line| line.contains(r#""type":"abort""#)),
            "{row}: {:?}",
            start.stdin
        );
    }
}

/// Only the tool's calls answer: turns that end with the answer as text, the reminder's
/// included, leave the run without an answer.
#[tokio::test]
async fn an_answer_written_as_text_is_no_answer() {
    let mut scenario = reminder_turn(first_turn(Vec::new()), Vec::new());
    for step in &mut scenario.steps {
        if let Step::Emit(line) = step
            && line.pointer("/message/role") == Some(&json!("assistant"))
        {
            line["message"]["content"] = json!([{"type": "text", "text": r#"{"verdict":"ok"}"#}]);
        }
    }
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&scenario)
        .config_file("")
        .build()
        .await;

    let outcome = f.run(request(&f)).await;

    mismatch(&f, &outcome);
    let [start] = f.conversations().try_into().expect("one start");
    assert_eq!(reminders(&start).len(), 1, "{:?}", start.stdin);
}

/// The usage of a reminder's turn that the tool's exhausted answers stop counts in the run's.
#[tokio::test]
async fn a_failed_reminder_s_usage_counts() {
    let mut calls = vec![Step::Emit(json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "content": [{"type": "text", "text": "Working."}],
            "stopReason": "toolUse",
            "usage": {"input": 100, "output": 20, "cacheRead": 0, "cacheWrite": 0, "cost": {"total": 0}},
        },
    }))];
    calls.extend(call(
        "c1",
        Some(&json!({"status": "exhausted", "answer": {"verdict": 5}, "reasons": ["/verdict must be a string"]})),
    ));
    calls.extend([
        Step::expect(json!({"type": "abort"})).bind("abort_id", "/id"),
        Step::Emit(
            json!({"id": "${abort_id}", "type": "response", "command": "abort", "success": true}),
        ),
        Step::Emit(json!({"type": "agent_settled", "aborted": true})),
    ]);
    let mut scenario = reminder_turn(first_turn(Vec::new()), calls);
    // Without the reminder's own answer and settle, which the abort replaced.
    let end = scenario.steps.len() - 2;
    scenario.steps.drain(end - 2..end);
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&scenario)
        .config_file("")
        .build()
        .await;

    let outcome = f.run(request(&f)).await;

    mismatch(&f, &outcome);
    assert_eq!(
        (
            outcome.result.usage.input_tokens,
            outcome.result.usage.output_tokens
        ),
        (Some(110), Some(22))
    );
}

/// The schema the answer tool's server reads is the file the run checked, byte for byte: a file
/// of exactly 1 MiB, whose numbers JSON would write longer, stays within the server's limit.
#[tokio::test]
async fn the_server_reads_the_schema_file_as_checked() {
    let mut scenario = first_turn(call("c1", Some(&accepted(&json!({"verdict": "ok"})))));
    let prompted = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Expect { ack: Some(_), .. }))
        .expect("the prompt's step");
    scenario
        .steps
        .insert(prompted + 1, Step::WaitFile("read".to_owned()));
    let f = RunFixture::builder()
        .program("pi")
        .scenario(&scenario)
        .config_file("")
        .build()
        .await;
    let (head, tail) = (
        r#"{"type":"object","properties":{"verdict":{"type":"string"},"n":{"type":"number","maximum":1e5}},"description":""#,
        r#""}"#,
    );
    let size = 1024 * 1024;
    let schema = format!("{head}{}{tail}", "x".repeat(size - head.len() - tail.len()));
    let path = f.temp.path().join("verdict.schema.json");
    let mut run_request = request(&f);
    fs::write(&path, &schema).expect("write the schema");
    let read = async {
        acknowledged(f.harness(), PROMPT_ACK).await;
        let run = f.with_events(|events| {
            events.iter().find_map(|event| match event {
                Event::Session { started, .. } => started.run_id,
                _ => None,
            })
        });
        let launched = launch_dir(&f.data_dir(), &run.expect("the run's ID"));
        let written = fs::read(launched.join("output-schema.json")).expect("the schema file");
        fs::write(f.harness().path_dir().join("read"), "").expect("let the fake go on");
        written
    };
    run_request.output_schema = Some(OutputSchemaSource::File(path));

    let (outcome, written) = tokio::join!(f.run(run_request), read);

    assert_eq!(outcome.exit_code(), 0, "{:?}", f.errors());
    assert!(
        written == schema.as_bytes(),
        "{} bytes written",
        written.len()
    );
}
