//! The protocol revisions the server answers, what it says of itself, the tools it lists, the
//! longest message it reads, and its end.

use std::time::Duration;

use pandra_mcp_server::{ServeOptions, serve};
use pandra_ops::Context;
use pandra_ops::testing::ContextBuilder;
use pandra_test_support::{AcpClient, TempDir, hermetic_env};
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt as _, DuplexStream, ReadHalf, WriteHalf, duplex, split};
use tokio::task::JoinHandle;

/// How many bytes the in-memory pipes buffer.
const PIPE: usize = 64 * 1024;

/// A new server in `temp` on pipes of `pipe` bytes: its context, the task that serves, and the
/// client's ends of the pipes.
fn start(
    temp: &TempDir,
    pipe: usize,
) -> (
    Context,
    JoinHandle<()>,
    ReadHalf<DuplexStream>,
    WriteHalf<DuplexStream>,
) {
    let cx = ContextBuilder::new(temp.path())
        .vars(hermetic_env(temp.path()))
        .build()
        .expect("HOME is set");
    let (client, server) = duplex(pipe);
    let (input, output) = split(server);
    let context = cx.clone();
    let task =
        tokio::spawn(async move { serve(&context, ServeOptions::default(), input, output).await });
    let (read, write) = split(client);
    (cx, task, read, write)
}

/// A client speaking to a new server in `temp`, which serves until the client is dropped.
fn connect(temp: &TempDir) -> AcpClient {
    let (_, _, read, write) = start(temp, PIPE);
    AcpClient::over_unchecked(read, write)
}

/// The `_meta` of a request of revision `version` whose client declares `capabilities`.
fn meta(version: &str, capabilities: &Value) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": version,
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": capabilities,
    })
}

/// The client capabilities that declare the Tasks extension.
fn with_tasks() -> Value {
    json!({"extensions": {"io.modelcontextprotocol/tasks": {}}})
}

/// The response to `method` with `params`, sent first on a new connection.
async fn answer(method: &str, params: Value) -> Value {
    let temp = TempDir::new();
    let mut client = connect(&temp);
    let id = client.request(method, params).await;
    client.until_response(&id).await.1
}

/// A row: its name, the request's method and parameters, and each field the answer must hold, by
/// its JSON pointer; `null` for a field the answer must not have.
type Row = (
    &'static str,
    &'static str,
    Value,
    Vec<(&'static str, Value)>,
);

#[tokio::test]
async fn the_server_answers_both_eras() {
    let rows: [Row; 5] = [
        (
            "initialize of 2025-11-25 that declares tasks",
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": with_tasks(),
                "clientInfo": {"name": "test", "version": "1"},
            }),
            vec![
                ("/result/protocolVersion", json!("2025-11-25")),
                ("/result/capabilities/tools", json!({})),
                ("/result/capabilities/extensions", Value::Null),
                (
                    "/result/serverInfo",
                    json!({"name": "pandra", "version": env!("CARGO_PKG_VERSION")}),
                ),
            ],
        ),
        (
            "server/discover of 2026-07-28",
            "server/discover",
            json!({"_meta": meta("2026-07-28", &json!({}))}),
            vec![
                (
                    "/result/supportedVersions",
                    json!([
                        "2026-07-28",
                        "2025-11-25",
                        "2025-06-18",
                        "2025-03-26",
                        "2024-11-05"
                    ]),
                ),
                (
                    "/result/capabilities/extensions",
                    json!({"io.modelcontextprotocol/tasks": {}}),
                ),
            ],
        ),
        (
            "tools/list of 2026-07-28",
            "tools/list",
            json!({"_meta": meta("2026-07-28", &json!({}))}),
            vec![
                ("/result/tools/0/name", json!("list_agents")),
                ("/result/tools/1/name", json!("list_sessions")),
                ("/result/tools/2/name", json!("run_agent")),
                ("/result/tools/3/name", json!("resume_session")),
                ("/result/tools/4/name", json!("send_message")),
                ("/result/tools/5/name", json!("wait_sessions")),
                ("/result/tools/6/name", json!("read_logs")),
                ("/result/tools/7/name", json!("stop_sessions")),
                ("/result/tools/8", Value::Null),
            ],
        ),
        (
            "server/discover of 2025-11-25 that declares tasks",
            "server/discover",
            json!({"_meta": meta("2025-11-25", &with_tasks())}),
            vec![
                ("/result/capabilities/tools", json!({})),
                ("/result/capabilities/extensions", Value::Null),
            ],
        ),
        (
            "a request of an unknown revision",
            "tools/list",
            json!({"_meta": meta("2099-01-01", &json!({}))}),
            vec![("/error/code", json!(-32022))],
        ),
    ];
    for (name, method, params, expected) in rows {
        let response = answer(method, params).await;
        for (pointer, value) in expected {
            assert_eq!(
                response.pointer(pointer).cloned().unwrap_or(Value::Null),
                value,
                "{name}: {pointer} of {response}"
            );
        }
    }
}

#[tokio::test]
async fn each_tool_takes_the_spec_arguments() {
    let run_options = [
        "agent",
        "allow_host",
        "backend",
        "cpus",
        "dry_run",
        "effort",
        "env",
        "harness",
        "harness_args",
        "harness_version",
        "instruction_sources",
        "lock_update",
        "member",
        "memory",
        "model",
        "name",
        "network_preset",
        "output_schema",
        "permission_mode",
        "profile",
        "prompt",
        "prompt_append",
        "provider",
        "publish",
        "skill_sources",
        "target",
        "workspace",
        "worktree",
    ];
    let resume_options = [
        "all",
        "allow_host",
        "cpus",
        "dry_run",
        "effort",
        "env",
        "harness_args",
        "harness_version",
        "instruction_sources",
        "last",
        "memory",
        "model",
        "network_preset",
        "output_schema",
        "permission_mode",
        "prompt",
        "publish",
        "session",
        "skill_sources",
    ];
    let expected: [(&str, &[&str]); 8] = [
        ("list_agents", &["profile"]),
        ("list_sessions", &["all"]),
        ("run_agent", &run_options),
        ("resume_session", &resume_options),
        ("send_message", &["prompt", "session"]),
        ("wait_sessions", &["sessions", "timeout"]),
        (
            "read_logs",
            &["failed", "full", "item", "session", "since", "tail"],
        ),
        ("stop_sessions", &["sessions"]),
    ];
    let response = answer(
        "tools/list",
        json!({"_meta": meta("2026-07-28", &json!({}))}),
    )
    .await;
    let tools = response["result"]["tools"].as_array().expect("a tool list");
    assert_eq!(tools.len(), expected.len(), "{response}");
    for (tool, (name, arguments)) in tools.iter().zip(expected) {
        assert_eq!(tool["name"], name, "{tool}");
        let mut keys: Vec<&str> = tool["inputSchema"]["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("{name} has properties: {tool}"))
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        // Equal lists also hold none of the options the tools leave out, such as `detach`.
        assert_eq!(keys, arguments, "{name}");
    }
}

#[tokio::test]
async fn each_tool_says_whether_it_only_reads() {
    let reads = json!({"readOnlyHint": true});
    let acts = json!({"readOnlyHint": false, "destructiveHint": true});
    let expected = [
        ("list_agents", &reads),
        ("list_sessions", &reads),
        ("run_agent", &acts),
        ("resume_session", &acts),
        ("send_message", &acts),
        ("wait_sessions", &reads),
        ("read_logs", &reads),
        ("stop_sessions", &acts),
    ];
    let response = answer(
        "tools/list",
        json!({"_meta": meta("2026-07-28", &json!({}))}),
    )
    .await;
    let tools = response["result"]["tools"].as_array().expect("a tool list");
    let annotations: Vec<(&str, &Value)> = tools
        .iter()
        .map(|tool| (tool["name"].as_str().expect("a name"), &tool["annotations"]))
        .collect();
    assert_eq!(annotations, expected);
}

/// The longest line the server reads, with its newline: `rmcp`'s default.
const MAX_LINE: usize = 16 * 1024 * 1024;

/// A `tools/list` request with the ID `long` whose line is `len` bytes with its newline, padded
/// with spaces before its last brace.
fn long_request(len: usize) -> Vec<u8> {
    let meta = meta("2026-07-28", &json!({}));
    let head = format!(
        r#"{{"jsonrpc":"2.0","id":"long","method":"tools/list","params":{{"_meta":{meta}}}"#
    );
    let mut line = head.into_bytes();
    line.resize(len - 2, b' ');
    line.extend(b"}\n");
    line
}

#[tokio::test]
async fn a_message_is_read_up_to_16_mebibytes() {
    // At the bound, the request is answered.
    let temp = TempDir::new();
    let (_, _, read, mut write) = start(&temp, PIPE);
    write
        .write_all(&long_request(MAX_LINE))
        .await
        .expect("write the request");
    let mut client = AcpClient::over_unchecked(read, write);
    let (_, answer) = client.until_response(&json!("long")).await;
    assert!(answer.get("result").is_some(), "{}", answer["error"]);

    // One byte past it, the line is dropped unanswered, and the next request is answered.
    let temp = TempDir::new();
    let (_, _, read, mut write) = start(&temp, PIPE);
    write
        .write_all(&long_request(MAX_LINE + 1))
        .await
        .expect("write the request");
    let mut client = AcpClient::over_unchecked(read, write);
    let id = client
        .request(
            "tools/list",
            json!({"_meta": meta("2026-07-28", &json!({}))}),
        )
        .await;
    let (before, answer) = client.until_response(&id).await;
    assert!(before.is_empty(), "{before:?}");
    assert!(answer.get("result").is_some(), "{answer}");
}

/// A server whose client sent four requests `method` and reads none of the answers, which fill
/// the pipe, with its context and the task that serves.
async fn stalled(temp: &TempDir, method: &str) -> (Context, JoinHandle<()>, AcpClient) {
    let (cx, task, read, write) = start(temp, 1024);
    let mut client = AcpClient::over_unchecked(read, write);
    for _ in 0..4 {
        client
            .request(method, json!({"_meta": meta("2026-07-28", &json!({}))}))
            .await;
    }
    // The clock moves only once the server has nothing left to do: it has answered while the
    // input was open, and the first answer waits for the pipe.
    tokio::time::sleep(Duration::from_secs(1)).await;
    (cx, task, client)
}

/// Waits for the server's task to end, within a minute of the paused clock.
async fn ends(task: JoinHandle<()>) {
    tokio::time::timeout(Duration::from_secs(60), task)
        .await
        .expect("the server ends")
        .expect("the server's task");
}

#[tokio::test(start_paused = true)]
async fn a_server_whose_client_stops_reading_ends_with_its_input() {
    let temp = TempDir::new();
    let (_cx, task, mut client) = stalled(&temp, "tools/list").await;
    client.close_input().await;
    ends(task).await;
}

#[tokio::test(start_paused = true)]
async fn a_server_whose_client_stops_reading_before_a_connection_starts_ends_with_its_input() {
    // `server/discover` starts no connection, and `rmcp` answers it before it reads on.
    let temp = TempDir::new();
    let (_cx, task, mut client) = stalled(&temp, "server/discover").await;
    client.close_input().await;
    ends(task).await;
}

#[tokio::test(start_paused = true)]
async fn a_server_with_nothing_to_write_ends_with_its_input_at_once() {
    let temp = TempDir::new();
    let (_cx, task, read, write) = start(&temp, PIPE);
    let mut client = AcpClient::over_unchecked(read, write);
    let id = client
        .request(
            "tools/list",
            json!({"_meta": meta("2026-07-28", &json!({}))}),
        )
        .await;
    client.until_response(&id).await;
    let closed = tokio::time::Instant::now();
    client.close_input().await;
    ends(task).await;
    // The paused clock moves only to a timer, such as the wait for a client that stopped reading.
    assert!(
        closed.elapsed() < Duration::from_secs(1),
        "ended after {:?}",
        closed.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn a_server_whose_client_stops_reading_ends_on_a_signal() {
    let temp = TempDir::new();
    let (cx, task, _client) = stalled(&temp, "tools/list").await;
    cx.cancel().cancel();
    ends(task).await;
}
