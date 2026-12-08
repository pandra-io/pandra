//! The fake harness's `StartMcpServer` step starts the stdio server its `--mcp-config` names as
//! Claude Code does, with `${NAME}` expanded from the harness's own environment, so a verification
//! run can show that a local server receives the values Pandra routed to it.

use std::fs;
use std::process::{Command, Stdio};

use pandra_test_support::{
    FakeTool, HarnessFixture, Scenario, Step, TempDir, ToolAnswer, ToolScenario,
};
use serde_json::json;

/// Runs the fake harness with `-p` and `--mcp-config FILE`, as Pandra starts Claude Code, and
/// with `SECRET` in its environment; returns its exit status and standard error.
fn run(dir: &std::path::Path, config: &std::path::Path) -> (Option<i32>, String) {
    let out = Command::new(dir.join("claude"))
        .args(["-p", "--mcp-config"])
        .arg(config)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("SECRET", "canary-7b21")
        .stdin(Stdio::null())
        .output()
        .expect("run the fake harness");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn the_server_gets_its_env_with_the_harness_variables_expanded() {
    let dir = TempDir::new();
    HarnessFixture::install(
        dir.path(),
        &Scenario {
            version: "2.1.285 (Claude Code)".to_owned(),
            steps: vec![Step::StartMcpServer {
                server: "notes".to_owned(),
            }],
        },
    );
    let tool = FakeTool::install(
        dir.path(),
        "notes-server",
        &ToolScenario::new([ToolAnswer::ok(&[], "")]),
    );
    let config = dir.path().join("mcp.json");
    let write = |env: serde_json::Value| {
        let entry = json!({"mcpServers": {"notes": {
            "type": "stdio",
            "command": dir.path().join("notes-server"),
            "args": ["--stdio"],
            "env": env,
        }}});
        fs::write(&config, entry.to_string()).expect("write the MCP configuration");
    };

    write(json!({"NOTES_TOKEN": "${SECRET}", "NOTES_MODE": "fast"}));
    let (status, stderr) = run(dir.path(), &config);
    assert_eq!(status, Some(0), "{stderr}");
    let calls = tool.calls();
    let [call] = calls.as_slice() else {
        panic!("one start: {calls:?}");
    };
    assert_eq!(call.argv[1..], ["--stdio"]);
    assert_eq!(
        call.env.get("NOTES_TOKEN").map(String::as_str),
        Some("canary-7b21")
    );
    assert_eq!(call.env.get("NOTES_MODE").map(String::as_str), Some("fast"));
    assert!(
        !call.env.contains_key("SECRET"),
        "only the server's own env: {:?}",
        call.env
    );

    // A variable the harness lacks fails the step, as a test of a wrong name should.
    write(json!({"NOTES_TOKEN": "${MISSING}"}));
    let (status, stderr) = run(dir.path(), &config);
    assert_eq!(status, Some(97), "{stderr}");
    assert!(stderr.contains("MISSING"), "{stderr}");
}
