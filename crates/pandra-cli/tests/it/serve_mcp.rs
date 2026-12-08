//! Black-box tests of `pandra serve mcp`: it answers on standard output only, and exits 0 when its
//! input ends and on a signal.

use pandra_test_support::{AcpClient, Scenario};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::json;

use crate::common::text;
use crate::runs::{PATIENCE, RunFixture};

/// Starts `pandra serve mcp` in the fixture's project and initializes it as a client of
/// 2025-11-25.
async fn server(fixture: &RunFixture) -> (AcpClient, tokio::process::Child) {
    let (mut client, child) = AcpClient::spawn_unchecked(fixture.command(["serve", "mcp"]));
    let id = client
        .request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"},
            }),
        )
        .await;
    let (before, answer) = client.until_response(&id).await;
    assert!(before.is_empty(), "{before:?}");
    assert_eq!(
        answer["result"]["protocolVersion"], "2025-11-25",
        "{answer}"
    );
    (client, child)
}

/// The exit code of `child` once it has exited.
async fn exit_code(mut child: tokio::process::Child) -> Option<i32> {
    tokio::time::timeout(PATIENCE, child.wait())
        .await
        .expect("the server exits in time")
        .expect("the server's status")
        .code()
}

#[test]
fn a_server_that_cannot_start_leaves_its_output_to_the_protocol() {
    let fixture = RunFixture::new(&Scenario::answers(&[]));
    let out = fixture.pandra([
        "--json",
        "--no-config",
        "--config-file",
        "config.toml",
        "serve",
        "mcp",
    ]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("--no-config"),
        "{}",
        text(&out.stderr)
    );
}

#[tokio::test]
async fn serve_mcp_answers_and_exits_when_its_input_ends() {
    let fixture = RunFixture::new(&Scenario::answers(&[]));
    let (mut client, child) = server(&fixture).await;
    client.close_input().await;
    assert_eq!(client.next().await, None, "nothing but the answer");
    assert_eq!(exit_code(child).await, Some(0));
}

#[tokio::test]
async fn a_signal_ends_the_server_with_0() {
    let fixture = RunFixture::new(&Scenario::answers(&[]));
    let (_client, child) = server(&fixture).await;
    let pid = child
        .id()
        .and_then(|id| Pid::from_raw(i32::try_from(id).ok()?));
    kill_process(pid.expect("a running server"), Signal::TERM).expect("signal the server");
    assert_eq!(exit_code(child).await, Some(0));
}

/// The command lines of the processes that name `text`, read from `ps`.
fn processes_naming(text: &str) -> Vec<String> {
    let processes = std::process::Command::new("ps")
        .args(["-eo", "args="])
        .output()
        .expect("run ps");
    crate::common::text(&processes.stdout)
        .lines()
        .filter(|line| line.contains(text))
        .map(str::to_owned)
        .collect()
}

/// How a test cancels a call.
#[derive(Debug, Clone, Copy)]
enum Cancel {
    Notification,
    ClosedInput,
}

/// A call of `run_agent` cancelled while the run is prepared, by `cancel`, ends the command and
/// the run's owner, which share a process group until the hand-over, and leaves no session.
async fn a_cancelled_run(cancel: Cancel) {
    let fixture = RunFixture::new(&Scenario::answers(&[]));
    let bin = fixture.sandbox.root.path().join("bin");
    pandra_test_support::link_git(&bin);
    let (asked, seen) = std::sync::mpsc::channel();
    let asked = std::sync::Mutex::new(asked);
    let releases = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let server = {
        let releases = std::sync::Arc::clone(&releases);
        pandra_test_support::TlsServer::start(move |_| {
            let (release, wait) = std::sync::mpsc::channel::<()>();
            releases.lock().expect("not poisoned").push(release);
            let _ = asked.lock().expect("not poisoned").send(());
            pandra_test_support::HttpResponse::stalled(Vec::new(), wait)
        })
    };
    let ca = server.ca_file().to_string_lossy().into_owned();
    let path = bin.to_string_lossy().into_owned();
    let env = [
        ("PATH", path.as_str()),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_SSL_CAINFO", ca.as_str()),
        ("SSL_CERT_FILE", ca.as_str()),
    ];
    let command = fixture
        .sandbox
        .command(&fixture.project, ["serve", "mcp"], &env);
    let (mut client, child) = AcpClient::spawn_unchecked(command);
    let id = client
        .request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"},
            }),
        )
        .await;
    client.until_response(&id).await;
    client.notify("notifications/initialized", json!({})).await;
    let agent = format!("git+{}", server.url("/agent.git"));
    let call = client
        .request(
            "tools/call",
            json!({"name": "run_agent", "arguments": {"agent": agent, "prompt": "hi"}}),
        )
        .await;
    tokio::task::spawn_blocking(move || seen.recv_timeout(PATIENCE))
        .await
        .expect("the wait for the fetch")
        .expect("the agent's fetch reaches the server");
    let address = server.url("").trim_start_matches("https://").to_owned();
    assert_ne!(
        processes_naming(&address),
        Vec::<String>::new(),
        "the command runs"
    );

    match cancel {
        Cancel::Notification => {
            client
                .notify("notifications/cancelled", json!({"requestId": call}))
                .await;
            let start = std::time::Instant::now();
            while !processes_naming(&address).is_empty() {
                assert!(
                    start.elapsed() < std::time::Duration::from_secs(20),
                    "{:?}",
                    processes_naming(&address)
                );
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            client.close_input().await;
            assert_eq!(exit_code(child).await, Some(0), "the server's exit");
        }
        Cancel::ClosedInput => {
            client.close_input().await;
            assert_eq!(exit_code(child).await, Some(0), "the server's exit");
            assert_eq!(
                processes_naming(&address),
                Vec::<String>::new(),
                "the server exited only once its command and the run's owner had ended"
            );
        }
    }
    let listed = fixture.pandra(["ps", "-a", "-q"]);
    assert_eq!(text(&listed.stdout), "", "{}", text(&listed.stderr));
    drop(releases);
}

#[tokio::test]
async fn a_cancelled_run_leaves_no_owner_and_no_run() {
    a_cancelled_run(Cancel::Notification).await;
    a_cancelled_run(Cancel::ClosedInput).await;
}

/// The `_meta` of a request of 2026-07-28 whose client declares the Tasks extension.
fn tasks_meta() -> serde_json::Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {
            "extensions": {"io.modelcontextprotocol/tasks": {}},
        },
    })
}

/// The answer to `method` with `params` on `client`.
async fn answer(
    client: &mut AcpClient,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let id = client.request(method, params).await;
    client.until_response(&id).await.1
}

/// The task a `run_agent` of the project with tasks answers with, its ID.
async fn started_task(client: &mut AcpClient) -> String {
    let started = answer(
        client,
        "tools/call",
        json!({
            "name": "run_agent",
            "arguments": {"agent": ".", "prompt": "Review"},
            "_meta": tasks_meta(),
        }),
    )
    .await;
    assert_eq!(started["result"]["resultType"], "task", "{started}");
    started["result"]["taskId"]
        .as_str()
        .unwrap_or_else(|| panic!("a task ID: {started}"))
        .to_owned()
}

/// `tasks/get` of `task` until it is no longer working, within the fixture's patience.
async fn ended_task(client: &mut AcpClient, task: &str) -> serde_json::Value {
    let start = std::time::Instant::now();
    loop {
        let got = answer(
            client,
            "tasks/get",
            json!({"taskId": task, "_meta": tasks_meta()}),
        )
        .await;
        if got["result"]["status"] != "working" {
            return got;
        }
        assert!(start.elapsed() < PATIENCE, "the task ends: {got}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn a_task_through_the_binary() {
    let fixture = RunFixture::new(&Scenario::answer("VERIFY-PANDRA-OK"));
    let (mut client, child) = AcpClient::spawn_unchecked(fixture.command(["serve", "mcp"]));
    let task = started_task(&mut client).await;

    let got = ended_task(&mut client, &task).await;

    assert_eq!(got["result"]["status"], "completed", "{got}");
    let result = &got["result"]["result"];
    assert_eq!(result["isError"], false, "{got}");
    let report = result["content"][0]["text"].as_str().expect("a text");
    assert!(report.contains(r#""text":"VERIFY-PANDRA-OK""#), "{report}");
    client.close_input().await;
    assert_eq!(exit_code(child).await, Some(0), "the first server's exit");

    // Another server process answers the same task from the run's records.
    let (mut client, child) = AcpClient::spawn_unchecked(fixture.command(["serve", "mcp"]));
    let again = ended_task(&mut client, &task).await;
    assert_eq!(
        again["result"], got["result"],
        "the same answer from another process"
    );
    client.close_input().await;
    assert_eq!(exit_code(child).await, Some(0), "the second server's exit");
}

#[tokio::test]
async fn tasks_cancel_stops_the_run() {
    let fixture = RunFixture::new(&Scenario::slow_until_interrupt());
    let (mut client, child) = AcpClient::spawn_unchecked(fixture.command(["serve", "mcp"]));
    let task = started_task(&mut client).await;

    let cancelled = answer(
        &mut client,
        "tasks/cancel",
        json!({"taskId": task, "_meta": tasks_meta()}),
    )
    .await;

    assert!(cancelled.get("error").is_none(), "{cancelled}");
    let session = fixture.session_id();
    let waited = fixture.pandra(["session", "wait", "--json", &session]);
    let document: serde_json::Value =
        serde_json::from_slice(&waited.stdout).expect("a wait document");
    assert_eq!(document["outcome"], "interrupted", "{document}");
    assert_eq!(document["run_id"], task.as_str());
    client.close_input().await;
    assert_eq!(exit_code(child).await, Some(0));
}

/// The result of a call of `tool` with `arguments` on `client`.
async fn call(
    client: &mut AcpClient,
    tool: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let answered = answer(
        client,
        "tools/call",
        json!({"name": tool, "arguments": arguments}),
    )
    .await;
    answered["result"].clone()
}

/// The text of a tool's result.
fn result_text(result: &serde_json::Value) -> &str {
    result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("a text block: {result}"))
}

/// The document a tool's result holds.
fn document(result: &serde_json::Value) -> serde_json::Value {
    serde_json::from_str(result_text(result))
        .unwrap_or_else(|error| panic!("a document ({error}): {result}"))
}

#[tokio::test]
async fn a_client_without_tasks_runs_waits_and_reads() {
    let fixture = RunFixture::new(&Scenario::answer("VERIFY-PANDRA-OK"));
    let (mut client, child) = server(&fixture).await;

    let listed = call(&mut client, "list_agents", json!({})).await;
    assert_eq!(listed["isError"], false, "{listed}");
    assert!(document(&listed)["agents"].is_array(), "{listed}");

    let started = call(
        &mut client,
        "run_agent",
        json!({"agent": ".", "prompt": "Review"}),
    )
    .await;
    assert_eq!(started["isError"], false, "{started}");
    let session = document(&started)["session"]["session_id"]
        .as_str()
        .expect("a session")
        .to_owned();

    let waited = call(&mut client, "wait_sessions", json!({"sessions": [session]})).await;
    assert_eq!(waited["isError"], false, "{waited}");
    let report = document(&waited);
    assert_eq!(report["running"], false, "{report}");
    assert_eq!(report["answer"]["text"], "VERIFY-PANDRA-OK");

    let sessions = call(&mut client, "list_sessions", json!({"all": true})).await;
    assert_eq!(sessions["isError"], false, "{sessions}");
    let listed = document(&sessions);
    assert_eq!(listed["sessions"][0]["session_id"], session.as_str());
    assert_eq!(listed["sessions"][1], serde_json::Value::Null, "{listed}");

    let logs = call(&mut client, "read_logs", json!({"session": session})).await;
    assert_eq!(logs["isError"], false, "{logs}");
    assert!(result_text(&logs).starts_with("── run "), "{logs}");

    let stopped = call(&mut client, "stop_sessions", json!({"sessions": [session]})).await;
    assert_eq!(stopped["isError"], false, "{stopped}");
    assert_eq!(
        document(&stopped)["stopped"][0]["session_id"],
        session.as_str()
    );
    client.close_input().await;
    assert_eq!(exit_code(child).await, Some(0));
}

#[tokio::test]
async fn wait_sessions_reports_a_live_run_running() {
    let fixture = RunFixture::new(&Scenario::slow_until_interrupt());
    let (mut client, child) = server(&fixture).await;
    let started = call(
        &mut client,
        "run_agent",
        json!({"agent": ".", "prompt": "x"}),
    )
    .await;
    let session = document(&started)["session"]["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("a session: {started}"))
        .to_owned();

    let asked = std::time::Instant::now();
    let waited = call(
        &mut client,
        "wait_sessions",
        json!({"sessions": [session], "timeout": "2s"}),
    )
    .await;

    assert!(
        asked.elapsed() < std::time::Duration::from_secs(4),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(waited["isError"], false, "{waited}");
    assert_eq!(document(&waited)["running"], true, "{waited}");
    let stopped = call(&mut client, "stop_sessions", json!({"sessions": [session]})).await;
    assert_eq!(stopped["isError"], false, "{stopped}");
    client.close_input().await;
    assert_eq!(exit_code(child).await, Some(0));
}

#[tokio::test]
async fn a_run_outlives_its_server() {
    let fixture = RunFixture::new(&Scenario::slow_until_interrupt());
    let (mut client, child) = server(&fixture).await;
    let started = call(
        &mut client,
        "run_agent",
        json!({"agent": ".", "prompt": "x"}),
    )
    .await;
    let session = document(&started)["session"]["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("a session: {started}"))
        .to_owned();

    client.close_input().await;
    assert_eq!(exit_code(child).await, Some(0));

    let waited = fixture.pandra(["session", "wait", "--timeout", "1s", &session]);
    let stopped = fixture.pandra(["session", "stop", &session]);
    assert_eq!(waited.status.code(), Some(124), "{}", text(&waited.stderr));
    assert_eq!(
        text(&stopped.stdout),
        format!("Stopped session {session}\n")
    );
}

#[tokio::test]
async fn global_options_reach_every_command() {
    let fixture = RunFixture::new(&Scenario::answers(&[]));
    let config = fixture.sandbox.root.path().join("pinned.toml");
    std::fs::write(
        &config,
        "[defaults]\ntarget = \"pinned\"\n\n[targets.pinned]\nharness = \"claude-code\"\nmodel = \"pinned-model\"\n",
    )
    .expect("write the configuration");
    let config = config.to_str().expect("a UTF-8 path");
    let command = fixture.command(["--config-file", config, "serve", "mcp"]);
    let (mut client, child) = AcpClient::spawn_unchecked(command);
    let id = client
        .request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"},
            }),
        )
        .await;
    client.until_response(&id).await;

    let planned = call(
        &mut client,
        "run_agent",
        json!({"agent": ".", "prompt": "x", "dry_run": true}),
    )
    .await;

    assert_eq!(planned["isError"], false, "{planned}");
    assert_eq!(
        document(&planned)["plan"]["model"]["value"],
        "pinned-model",
        "{planned}"
    );
    client.close_input().await;
    assert_eq!(exit_code(child).await, Some(0));
}
