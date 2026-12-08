//! `pandra __answer-tool`: the built binary serves the answer tool's handshake and a call.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::common::Sandbox;

/// How long the test waits for each answer and for the exit.
const DEADLINE: Duration = Duration::from_secs(10);

#[test]
fn the_answer_tool_answers_a_handshake() {
    let sandbox = Sandbox::new();
    let schema = sandbox.root.path().join("schema.json");
    fs::write(
        &schema,
        br#"{"type":"object","properties":{"verdict":{"const":"ok"}},"required":["verdict"]}"#,
    )
    .expect("the schema is written");
    let answer = sandbox.root.path().join("pandra-answer.json");
    let args = [
        "__answer-tool".as_ref(),
        "--schema".as_ref(),
        schema.as_os_str(),
        "--answer".as_ref(),
        answer.as_os_str(),
    ];
    let mut child = sandbox
        .command(sandbox.root.path(), args, &[])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the answer tool");
    let mut stdin = child.stdin.take().expect("its input");
    let stdout = child.stdout.take().expect("its output");
    let (sender, answers) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            let _ = sender.send(line);
        }
    });
    let mut ask = |request: Value| -> Option<Value> {
        writeln!(stdin, "{request}").expect("write a request");
        // A notification gets no answer.
        request.get("id")?;
        let line = answers.recv_timeout(DEADLINE).expect("an answer in time");
        Some(serde_json::from_str(&line).expect("an answer is JSON"))
    };

    let initialized = ask(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"},
        },
    }))
    .expect("initialize is answered");
    assert_eq!(initialized["id"], 1);
    assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(initialized["result"]["serverInfo"]["name"], "pandra-answer");
    ask(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let list = ask(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .expect("tools/list is answered");
    assert_eq!(list["id"], 2, "the notification got no answer");
    assert_eq!(list["result"]["tools"][0]["name"], "submit");
    let call = ask(json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {"name": "submit", "arguments": {"verdict": "ok"}},
    }))
    .expect("the call is answered");
    assert_eq!(
        call["result"]["content"][0]["text"],
        "Answer recorded. End your turn now."
    );
    drop(stdin);

    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for the answer tool") {
            break status;
        }
        assert!(
            start.elapsed() < DEADLINE,
            "the answer tool ends with its input"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(0));
    let file: Value =
        serde_json::from_slice(&fs::read(&answer).expect("the answer file")).expect("JSON");
    assert_eq!(
        file,
        json!({"status": "accepted", "answer": {"verdict": "ok"}})
    );
}
