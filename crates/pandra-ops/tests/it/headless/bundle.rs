//! A bundled MCP server in a run: the command line each harness receives, with the server's
//! directory in the run's generation, and the runner the run checks.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use pandra_ops::RunOutcome;
use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
use pandra_protocol::{ErrorCode, InteractionMode, IssueCode, Outcome};
use pandra_test_support::Scenario;
use serde_json::{Value, json};

use super::ANSWER;
use crate::common::bundle;
use crate::common::runs::{RunFixture, request};

/// A run of the project whose bundled server `notes` is of `runtime`, with `node-lts` and `uv`
/// in the fixture's `bin` and `[runners] node` naming the first, and the harness recording the
/// MCP configuration it receives.
async fn fixture(runtime: &str) -> RunFixture {
    let scenario = Scenario::answer(ANSWER)
        .with_mcp_status(vec![vec![json!({"name": "notes", "status": "connected"})]])
        .recording_file("--mcp-config", "mcp.json");
    let f = RunFixture::builder()
        .scenario(&scenario)
        .runners(&["node-lts", "uv"])
        .build()
        .await;
    f.configure(&format!(
        "[runners]\nnode = \"{}\"\n",
        f.bin().join("node-lts").display()
    ));
    f.define(&bundle::notes(&f.project(), runtime));
    f
}

/// The server `notes` of the MCP configuration the harness received last.
fn received(f: &RunFixture) -> Value {
    let recorded: Value =
        serde_json::from_slice(&fs::read(f.bin().join("mcp.json")).expect("the recorded mcp.json"))
            .expect("JSON");
    recorded["mcpServers"]["notes"].clone()
}

/// The server's directory, which its last argument names.
fn root_of(server: &Value) -> String {
    server["args"]
        .as_array()
        .and_then(|args| args.last())
        .and_then(Value::as_str)
        .expect("the last argument")
        .to_owned()
}

fn assert_completed(f: &RunFixture, outcome: &RunOutcome) {
    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
}

/// A row of [`starts_a_bundled_server_of_each_runtime`]: the command and arguments with `BIN`
/// for the fixture's `bin` and `ROOT` for the server's directory.
struct Row {
    runtime: &'static str,
    command: &'static str,
    args: &'static [&'static str],
    uv_environment: bool,
}

#[tokio::test]
async fn starts_a_bundled_server_of_each_runtime() {
    let rows = [
        Row {
            runtime: "node",
            command: "BIN/node-lts",
            args: &["ROOT/index.js", "--root", "ROOT"],
            uv_environment: false,
        },
        Row {
            runtime: "uv",
            command: "BIN/uv",
            args: &[
                "run",
                "--project",
                "ROOT",
                "--locked",
                "ROOT/main.py",
                "--root",
                "ROOT",
            ],
            uv_environment: true,
        },
        Row {
            runtime: "binary",
            command: "ROOT/bin/notes",
            args: &["--root", "ROOT"],
            uv_environment: false,
        },
    ];
    for row in rows {
        let f = fixture(row.runtime).await;

        let outcome = f.run(request()).await;

        assert_completed(&f, &outcome);
        let server = received(&f);
        let root = root_of(&server);
        let bin = f.bin().display().to_string();
        let filled = |text: &str| text.replace("BIN", &bin).replace("ROOT", &root);
        assert_eq!(server["type"], "stdio", "{}", row.runtime);
        assert_eq!(server["command"], filled(row.command), "{}", row.runtime);
        let args: Vec<String> = row.args.iter().map(|arg| filled(arg)).collect();
        assert_eq!(server["args"], json!(args), "{}", row.runtime);
        let environments = f.data_dir().join("environments");
        assert!(
            Path::new(&root).starts_with(&environments) && root.ends_with("/mcp/notes"),
            "the server's directory in the run's generation: {root}"
        );
        let entry = Path::new(&root).join(bundle::entry(row.runtime));
        assert_eq!(
            fs::read_to_string(&entry).expect("the entry point"),
            format!("{} server\n", row.runtime)
        );
        let mode = fs::metadata(&entry)
            .expect("its metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o222, 0, "{}: read-only, mode {mode:o}", row.runtime);
        let uv_environment = server["env"]["UV_PROJECT_ENVIRONMENT"].as_str();
        assert_eq!(uv_environment.is_some(), row.uv_environment, "{server}");
        if let Some(environment) = uv_environment {
            let cache = f.context(&[]).dirs().cache_dir().join("mcp-uv");
            let digest = Path::new(environment)
                .strip_prefix(&cache)
                .expect("in the cache")
                .to_str()
                .expect("UTF-8");
            assert!(
                digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
                "named by a digest: {environment}"
            );
        }
    }
}

#[tokio::test]
async fn a_missing_runtime_is_a_problem() {
    let f = RunFixture::new().await;
    f.define(&bundle::notes(&f.project(), "node"));

    let outcome = f.run(request()).await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    let issues: Vec<(IssueCode, Value)> = error
        .issues
        .iter()
        .map(|issue| {
            let details = issue.details.clone().unwrap_or_default();
            (issue.code, details["runner"].clone())
        })
        .collect();
    assert_eq!(issues, [(IssueCode::RunnerMissing, json!("node"))]);
}

#[tokio::test]
async fn only_the_same_code_shares_a_uv_environment() {
    let f = fixture("uv").await;
    let environment = || received(&f)["env"]["UV_PROJECT_ENVIRONMENT"].clone();
    let outcome = f.run(request()).await;
    assert_completed(&f, &outcome);
    let first = environment();
    // Another package, whose bundled server's code is the same.
    let definition = f.project().join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("read pandra.toml");
    fs::write(
        &definition,
        text.replace("version = \"0.1.0\"", "version = \"0.2.0\""),
    )
    .expect("write pandra.toml");

    let outcome = f.run(request()).await;
    assert_completed(&f, &outcome);
    let same_code = environment();
    fs::write(f.project().join("servers/notes/main.py"), "changed\n").expect("change the code");
    let outcome = f.run(request()).await;
    assert_completed(&f, &outcome);
    let changed_code = environment();

    assert!(first.is_string(), "{first}");
    assert_eq!(same_code, first);
    assert!(changed_code.is_string(), "{changed_code}");
    assert_ne!(changed_code, first);
}

/// A data or cache directory whose path Claude Code would expand fails the run's preflight, before
/// the run records the server's allowance, prepares a generation, or starts the harness.
#[tokio::test]
async fn a_bundle_path_the_harness_would_expand_fails_before_the_run() {
    struct Row {
        name: &'static str,
        runtime: &'static str,
        variable: &'static str,
        place: Value,
    }
    let rows = [
        Row {
            name: "the server's directory, below the data directory",
            runtime: "binary",
            variable: "XDG_DATA_HOME",
            place: Value::Null,
        },
        Row {
            name: "the uv environment, below the cache directory",
            runtime: "uv",
            variable: "XDG_CACHE_HOME",
            place: json!("env.UV_PROJECT_ENVIRONMENT"),
        },
    ];
    for row in rows {
        let f = fixture(row.runtime).await;
        // An assignment written by hand, which a run that goes on records as allowed.
        let config = f.context(&[]).dirs().config_dir().join("config.toml");
        let assigned = format!(
            "{}\n[mcp.notes-work]\n\n[agents.\"{}\"]\nmcp.notes = \"notes-work\"\n",
            fs::read_to_string(&config).expect("the configuration"),
            f.identity()
        );
        f.configure(&assigned);
        let dir = f.project().with_file_name("x${HOME}");
        let cx = f.context(&[(row.variable, dir.to_str().expect("UTF-8").to_owned())]);

        let outcome = f.run_in(&cx, request()).await;

        assert_eq!(outcome.result.outcome, Outcome::Failed, "{}", row.name);
        let error = f.last_error();
        assert_eq!(
            error.code,
            ErrorCode::PreflightFailed,
            "{}: {error:?}",
            row.name
        );
        let issues: Vec<(IssueCode, Value)> = error
            .issues
            .iter()
            .map(|issue| {
                let details = issue.details.clone().unwrap_or_default();
                (issue.code, details["place"].clone())
            })
            .collect();
        assert_eq!(
            issues,
            [(IssueCode::McpValueUnsupported, row.place)],
            "{}",
            row.name
        );
        assert_eq!(
            fs::read_to_string(&config).expect("the configuration"),
            assigned,
            "{}: no allowance",
            row.name
        );
        let environments = cx.dirs().data_dir().join("environments/agents");
        assert!(!environments.exists(), "{}: no generation", row.name);
        assert!(
            !f.bin().join("mcp.json").exists(),
            "{}: no harness",
            row.name
        );
    }
}

/// A resumed session starts the server as its first run did.
#[tokio::test]
async fn a_resumed_session_gets_the_same_command_line() {
    let f = fixture("binary").await;
    let outcome = f.run(request()).await;
    assert_completed(&f, &outcome);
    let first = received(&f);
    fs::remove_file(f.bin().join("mcp.json")).expect("remove the first record");
    let session = outcome.result.session_id.expect("a session");

    let outcome = f
        .resume(ResumeRequest {
            session: SessionChoice::Named(session.to_string()),
            prompt: ResumePrompt::Text("Again.".to_owned()),
            output_schema: None,
            interaction: InteractionMode::Headless,
            options: pandra_ops::RunOptions::default(),
        })
        .await;

    assert_completed(&f, &outcome);
    assert_eq!(received(&f), first);
}
