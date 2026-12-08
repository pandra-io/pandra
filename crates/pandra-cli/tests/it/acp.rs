//! Black-box tests of `pandra run --acp`: the options it refuses, an endpoint that cannot start,
//! one session through the binary, its dry run, and the client's values on standard error.

use std::process::Stdio;

use pandra_test_support::{AcpClient, Scenario};
use serde_json::{Value, json};

use crate::common::{json, text};
use crate::runs::{PATIENCE, RunFixture};

/// A token the client gives its MCP servers, which must never be printed.
const TOKEN: &str = "canary-acp-cli-5e1d";

/// Starts the endpoint of the fixture's project with `extra` arguments, and initializes it.
async fn endpoint(fixture: &RunFixture, extra: &[&str]) -> (AcpClient, tokio::process::Child) {
    let mut args = vec!["run", ".", "--acp"];
    args.extend_from_slice(extra);
    endpoint_of(fixture, &args).await
}

/// Starts the endpoint that `args` start in the fixture's project, and initializes it.
async fn endpoint_of(fixture: &RunFixture, args: &[&str]) -> (AcpClient, tokio::process::Child) {
    let mut command = fixture.command(args);
    command.stderr(Stdio::piped());
    let (mut client, child) = AcpClient::spawn(command);
    let id = client
        .request(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
        )
        .await;
    let (_, answer) = client.until_response(&id).await;
    assert_eq!(answer["result"]["protocolVersion"], 1, "{answer}");
    (client, child)
}

/// Opens a session in the fixture's project with the client's `servers`, and returns the
/// answer.
async fn new_session(client: &mut AcpClient, fixture: &RunFixture, servers: Value) -> Value {
    let cwd = fixture.project.to_str().expect("UTF-8").to_owned();
    let id = client
        .request("session/new", json!({"cwd": cwd, "mcpServers": servers}))
        .await;
    client.until_response(&id).await.1
}

/// Ends the client's input and waits for the endpoint to exit; returns its standard error.
async fn finish(mut client: AcpClient, child: tokio::process::Child) -> String {
    client.close_input().await;
    while client.next().await.is_some() {}
    let out = tokio::time::timeout(PATIENCE, child.wait_with_output())
        .await
        .expect("the endpoint exits in time")
        .expect("the endpoint's output");
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    stderr
}

#[test]
fn acp_rejects_prompt_options() {
    let fixture = RunFixture::new(&Scenario::answers(&[]));
    // The options `--acp` declares as conflicts share one clap conflict, which `--prompt` stands
    // for; a `--json` before the subcommand escapes it, so it has rows of its own.
    let out = fixture.pandra(["run", ".", "--acp", "--prompt", "hi"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    // A `--json` before the subcommand.
    let out = fixture.pandra(["--json", "run", ".", "--acp"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stdout));
    // Also in a dry run, whose own --json does not conflict with a TUI plan.
    let out = fixture.pandra(["--json", "run", ".", "--acp", "--dry-run"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stdout));
}

#[test]
fn an_endpoint_that_cannot_resolve_exits_before_serving() {
    let fixture = RunFixture::new(&Scenario::answers(&[]));
    let out = fixture
        .command(["run", "no-such-agent", "--acp"])
        .stdin(Stdio::null())
        .output()
        .expect("pandra runs");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(
        out.stdout.is_empty(),
        "nothing served: {}",
        text(&out.stdout)
    );
    assert!(
        text(&out.stderr).contains("no-such-agent"),
        "{}",
        text(&out.stderr)
    );
}

#[tokio::test]
async fn an_endpoint_serves_a_session() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let (mut client, child) = endpoint(&fixture, &[]).await;

    let answer = new_session(&mut client, &fixture, json!([])).await;
    let session = answer["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("a session: {answer}"))
        .to_owned();
    let prompt = client
        .request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "Say OK."}]}),
        )
        .await;
    let (updates, answer) = client.until_response(&prompt).await;
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    assert!(
        updates
            .iter()
            .any(|update| update["params"]["update"]["content"]["text"] == "OK"),
        "{updates:?}"
    );
    finish(client, child).await;

    assert_eq!(fixture.session_id(), session, "a Pandra session");
}

/// A session that a member's endpoint opens records the guild and the member, which `guild ps`
/// shows.
#[tokio::test]
async fn a_member_s_endpoint_labels_its_sessions() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    std::fs::write(
        fixture.project.join("pandra-guild.toml"),
        "[members.coder]\npath = \".\"\n",
    )
    .expect("write the guild file");
    let (mut client, child) = endpoint_of(&fixture, &["guild", "run", "coder", "--acp"]).await;

    let answer = new_session(&mut client, &fixture, json!([])).await;
    let session = answer["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("a session: {answer}"))
        .to_owned();
    // A prompt gives the session a conversation, so it stays to be listed.
    let prompt = client
        .request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "Say OK."}]}),
        )
        .await;
    let (_, answer) = client.until_response(&prompt).await;
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    finish(client, child).await;

    let out = fixture.pandra(["guild", "ps", "-a", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let listed = json(&out);
    let sessions = listed["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1, "{listed}");
    assert_eq!(sessions[0]["session_id"], session.as_str(), "{listed}");
    assert_eq!(sessions[0]["member"], "coder", "{listed}");
    assert_eq!(sessions[0]["quest"], Value::Null, "{listed}");
}

#[test]
fn acp_dry_run_prints_the_acp_plan() {
    let fixture = RunFixture::new(&Scenario::answers(&[]));
    let out = fixture.pandra(["run", ".", "--acp", "--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    let row = |name: &str, value: &str| {
        shown
            .lines()
            .any(|line| line.trim_start().starts_with(name) && line.contains(value))
    };
    assert!(row("Mode", "acp"), "{shown}");
    assert!(
        row("Prompt", "none"),
        "the client sends the prompts: {shown}"
    );
    assert!(
        row("Workspace", "the client's directory"),
        "each session names its own: {shown}"
    );
    assert!(!shown.contains("jsonrpc"), "no ACP message: {shown}");
    assert!(fixture.harness.invocations().is_empty(), "nothing started");
}

#[tokio::test]
async fn client_values_never_reach_standard_error() {
    let fixture = RunFixture::new(&Scenario::answers(&[]));
    let (mut client, child) = endpoint(&fixture, &["-v"]).await;

    let servers = json!([
        {"name": "notes", "command": "/usr/bin/notes-mcp", "args": [], "env": [{"name": "TOKEN", "value": TOKEN}]},
        {"type": "http", "name": "search", "url": "https://mcp.example.com/mcp", "headers": [{"name": "Authorization", "value": format!("Bearer {TOKEN}")}]},
    ]);
    let answer = new_session(&mut client, &fixture, servers).await;
    assert!(answer["result"]["sessionId"].is_string(), "{answer}");
    let refused = json!([
        {"type": "sse", "name": "events", "url": "https://mcp.example.com/sse", "headers": [{"name": "Authorization", "value": TOKEN}]},
    ]);
    let answer = new_session(&mut client, &fixture, refused).await;
    assert_eq!(answer["error"]["code"], -32602, "{answer}");
    let written: Vec<String> = client
        .transcript(&[])
        .iter()
        .map(Value::to_string)
        .collect();
    let stderr = finish(client, child).await;

    assert!(!stderr.contains(TOKEN), "standard error: {stderr}");
    for line in written {
        assert!(!line.contains(TOKEN), "standard output: {line}");
    }
}

#[tokio::test]
async fn sigterm_ends_the_endpoint_with_its_input_open() {
    let fixture = RunFixture::new(&Scenario::answers(&[]));
    let (mut client, child) = endpoint(&fixture, &[]).await;
    let answer = new_session(&mut client, &fixture, json!([])).await;
    assert!(answer["result"]["sessionId"].is_string(), "{answer}");

    let pid = child.id().expect("running");
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("a process ID"))
        .expect("a process ID");
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).expect("signal");
    // The client keeps its input open: the endpoint still exits.
    while client.next().await.is_some() {}
    let out = tokio::time::timeout(PATIENCE, child.wait_with_output())
        .await
        .expect("the endpoint exits in time")
        .expect("the endpoint's output");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    // The endpoint closed the session as it ended: one without a conversation is removed.
    assert_eq!(fixture.sessions(), Vec::<Value>::new());
}

/// `guild run --acp --target` chooses where the member's runs go, so a session the endpoint
/// resumes on the profile's own harness gets the profile's effort and not its model, though the
/// endpoint's resumes take no destination flags of their own.
#[tokio::test]
async fn a_member_s_endpoint_with_a_target_resumes_without_the_profile_s_model() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    std::fs::write(
        fixture.project.join("pandra-guild.toml"),
        "[members.coder]\npath = \".\"\n\n[profiles.p.members.coder]\nharness = \"claude-code\"\nmodel = \"profile-model\"\neffort = \"high\"\n",
    )
    .expect("write the guild file");
    let set = fixture.pandra(["config", "target", "set", "t", "--harness", "claude-code"]);
    assert_eq!(set.status.code(), Some(0), "{}", text(&set.stderr));
    let created = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert_eq!(created.status.code(), Some(0), "{}", text(&created.stderr));
    let session = fixture.session_id();
    // The resume asks for an effort, which the fake harness answers from here on.
    std::fs::write(
        fixture
            .harness
            .path_dir()
            .join(format!("claude{}", pandra_test_support::SCENARIO_SUFFIX)),
        serde_json::to_vec(&Scenario::answer("OK").with_effort(Some("high"))).expect("JSON"),
    )
    .expect("write the scenario");
    let (mut client, child) = endpoint_of(
        &fixture,
        &[
            "guild",
            "run",
            "coder",
            "--acp",
            "--profile",
            "p",
            "--target",
            "t",
        ],
    )
    .await;

    let cwd = fixture.project.to_str().expect("UTF-8").to_owned();
    let resume = client
        .request(
            "session/resume",
            json!({"sessionId": session, "cwd": cwd, "mcpServers": []}),
        )
        .await;
    let (_, answer) = client.until_response(&resume).await;
    assert!(answer.get("error").is_none(), "{answer}");
    let prompt = client
        .request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "Say OK."}]}),
        )
        .await;
    let (_, answer) = client.until_response(&prompt).await;
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    finish(client, child).await;

    let resumed = fixture
        .harness
        .invocations()
        .into_iter()
        .rfind(|invocation| {
            invocation
                .argv
                .iter()
                .any(|arg| arg.starts_with("--resume="))
        })
        .expect("the resumed start");
    assert!(
        resumed
            .argv
            .windows(2)
            .any(|pair| pair == ["--effort", "high"]),
        "{:?}",
        resumed.argv
    );
    assert!(
        !resumed.argv.iter().any(|arg| arg.starts_with("--model")),
        "{:?}",
        resumed.argv
    );
}

/// The VM's options reach the endpoint's sessions: `--cpus` alone is a VM option on the host,
/// and with `--backend vm` the endpoint checks the VM backend, which this machine cannot run.
#[cfg(target_os = "linux")]
#[test]
fn acp_passes_the_vm_flags() {
    let fixture = RunFixture::new(&Scenario::answers(&[]));
    let rows: [(&[&str], i32, &str); 2] = [
        (&["run", ".", "--acp", "--cpus", "2"], 2, "--cpus"),
        (
            &["run", ".", "--acp", "--cpus", "2", "--backend", "vm"],
            1,
            "the vm backend needs macOS",
        ),
    ];
    for (args, code, named) in rows {
        let out = fixture
            .command(args)
            .stdin(Stdio::null())
            .output()
            .expect("pandra runs");
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {stderr}");
        assert!(out.stdout.is_empty(), "{args:?}: nothing served");
        assert!(stderr.contains(named), "{args:?}: {stderr}");
    }
}
