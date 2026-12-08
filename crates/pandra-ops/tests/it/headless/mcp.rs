//! The MCP configuration a run writes, and what a run does while its servers start or fail.

use std::fs;
use std::path::PathBuf;

use pandra_protocol::{ErrorCode, Event, Outcome};
use pandra_test_support::{Invocation, Scenario};
use serde_json::{Value, json};

use super::{ANSWER, entries, error_event, kinds};
use crate::common::runs::{RunFixture, request};

/// mcp.md's `time` package and a remote `search` with a fixed header, appended to the project's
/// `pandra.toml`. Returns the `npx` the fixture puts on `PATH`.
fn with_mcp_servers(f: &RunFixture) -> PathBuf {
    f.define(
        r#"
[mcp-servers.time]
package = "npm"
name = "@modelcontextprotocol/server-time"
version = "1.0.0"
args = ["--local-timezone={timezone}"]

[mcp-servers.time.inputs.timezone]
default = "UTC"

[mcp-servers.search]
url = "https://search.example.com/mcp"
headers.X-Region = "eu"
"#,
    );
    f.bin().join("npx")
}

#[tokio::test]
async fn a_run_writes_mcp_json() {
    let scenario = Scenario::answer(ANSWER)
        .with_mcp_status(vec![vec![
            json!({"name": "time", "status": "connected"}),
            json!({"name": "search", "status": "connected"}),
        ]])
        .recording_file("--mcp-config", "mcp.json");
    let f = RunFixture::builder()
        .scenario(&scenario)
        .vars(&[("HTTPS_PROXY", "http://127.0.0.1:9")])
        .runners(&["npx"])
        .build()
        .await;
    let npx = with_mcp_servers(&f);

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [invocation] = f.conversations().try_into().expect("one conversation");
    let at = invocation
        .argv
        .iter()
        .position(|arg| arg == "--strict-mcp-config")
        .expect("--strict-mcp-config");
    assert_eq!(invocation.argv[at + 1], "--mcp-config", "right after it");
    assert!(
        invocation.argv[at + 2].ends_with("/mcp.json"),
        "in the run's private directory: {}",
        invocation.argv[at + 2]
    );
    let recorded: Value =
        serde_json::from_slice(&fs::read(f.bin().join("mcp.json")).expect("the recorded mcp.json"))
            .expect("JSON");
    assert_eq!(
        recorded,
        json!({
            "mcpServers": {
                "search": {
                    "headers": {"X-Pandra-Run": "1", "X-Region": "eu"},
                    "type": "http",
                    "url": "https://search.example.com/mcp"
                },
                "time": {
                    "args": ["-y", "@modelcontextprotocol/server-time@1.0.0", "--local-timezone=UTC"],
                    "command": npx.to_str().expect("UTF-8"),
                    "env": {"HTTPS_PROXY": "${HTTPS_PROXY}"},
                    "type": "stdio"
                }
            }
        }),
        "planning, the adapter, and the backend agree"
    );
    assert_eq!(
        invocation
            .env
            .get("CLAUDE_CODE_MCP_ALLOWLIST_ENV")
            .map(String::as_str),
        Some("1"),
        "a stdio server gets the baseline"
    );
    assert_eq!(
        invocation.env.get("MCP_TIMEOUT").map(String::as_str),
        Some("120000"),
        "a package server's wait"
    );
    let launch_dirs: Vec<String> = entries(&f, "tmp")
        .into_iter()
        .filter(|name| name.starts_with("launch-"))
        .collect();
    assert_eq!(
        launch_dirs,
        Vec::<String>::new(),
        "the private directory is gone"
    );
}

/// The lines the fake harness read that are prompts.
fn prompts(invocation: &Invocation) -> Vec<&String> {
    invocation
        .stdin
        .iter()
        .filter(|line| line.contains(r#""type":"user""#))
        .collect()
}

#[tokio::test]
async fn required_server_failure_keeps_the_prompt_unsent() {
    let scenario = Scenario::answer(ANSWER).with_mcp_status(vec![vec![
        json!({"name": "notes", "status": "failed"}),
        json!({"name": "github", "status": "failed"}),
    ]]);
    let f = RunFixture::with_scenario(&scenario).await;
    f.define(
        r#"
[mcp-servers.notes]
url = "https://notes.example/mcp"

[mcp-servers.github]
url = "https://api.githubcopilot.com/mcp/"
required = true
"#,
    );

    let outcome = f.run(request()).await;

    assert_eq!(outcome.exit_code(), 1, "the run failed");
    let error = error_event(&f);
    assert_eq!(error.code, ErrorCode::McpServerFailed, "{error:?}");
    let project = fs::canonicalize(f.temp.path().join("reviewer")).expect("the project");
    assert_eq!(
        error.message,
        format!(
            "required MCP server \"github\" of {} did not connect (Claude Code reported: failed); the prompt was not sent, so running again is safe.",
            project.display()
        ),
        "the required server, of the agent's identity rather than `.`"
    );
    let [invocation] = f.conversations().try_into().expect("one conversation");
    assert_eq!(
        prompts(&invocation),
        Vec::<&String>::new(),
        "no prompt was handed over"
    );
    let warnings: Vec<String> = f
        .recorded()
        .iter()
        .filter_map(|event| match event {
            Event::Warning(issue) => Some(issue.message.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        warnings,
        [format!(
            "MCP server \"notes\" of {} did not connect (Claude Code reported: failed); continuing without it.",
            project.display()
        )],
        "the optional server warns before the error"
    );
    let kinds = kinds(&f);
    let warned = kinds
        .iter()
        .position(|kind| kind == "warning mcp_server_failed");
    let failed = kinds.iter().position(|kind| kind == "error");
    assert!(warned < failed, "{kinds:?}");
}

/// A run on Claude Code says that a local server that did not connect gets only a baseline of
/// variables.
#[tokio::test]
async fn a_local_server_that_did_not_connect_names_the_baseline() {
    let scenario = Scenario::answer(ANSWER).with_mcp_status(vec![vec![
        json!({"name": "time", "status": "failed"}),
        json!({"name": "search", "status": "connected"}),
    ]]);
    let f = RunFixture::builder()
        .scenario(&scenario)
        .vars(&[("HTTPS_PROXY", "http://127.0.0.1:9")])
        .runners(&["npx"])
        .build()
        .await;
    with_mcp_servers(&f);

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let project = fs::canonicalize(f.temp.path().join("reviewer")).expect("the project");
    let warnings: Vec<String> = f
        .recorded()
        .iter()
        .filter_map(|event| match event {
            Event::Warning(issue) => Some(issue.message.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        warnings,
        [format!(
            "MCP server \"time\" of {} did not connect (Claude Code reported: failed); a local server gets only a baseline of environment variables, not your shell's; continuing without it.",
            project.display()
        )]
    );
}

#[tokio::test]
async fn pending_servers_are_polled_until_connected() {
    let scenario = Scenario::answer(ANSWER).with_mcp_status(vec![
        vec![json!({"name": "notes", "status": "pending"})],
        vec![json!({"name": "notes", "status": "connected"})],
    ]);
    let f = RunFixture::with_scenario(&scenario).await;
    f.define("\n[mcp-servers.notes]\nurl = \"https://notes.example/mcp\"\n");

    let outcome = f.run(request()).await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [invocation] = f.conversations().try_into().expect("one conversation");
    let queries = invocation
        .stdin
        .iter()
        .filter(|line| line.contains(r#""subtype":"mcp_status""#))
        .count();
    assert_eq!(queries, 2, "asked again while the server was starting");
    assert!(
        !kinds(&f).iter().any(|kind| kind.starts_with("warning")),
        "{:?}",
        kinds(&f)
    );
}
