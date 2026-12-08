//! The method switches and replacements a run applies, and the inputs planning refuses.

use pandra_protocol::{ErrorObject, IssueCode, Outcome};
use pandra_state::McpUse;
use pandra_test_support::{Scenario, assert_secret_absent};
use serde_json::json;

use super::{ANSWER, Asking, Fixture, TOKEN, codes, connected, slack_with_package};

#[tokio::test]
async fn method_switches_and_replacements() {
    // method_switch
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    f.serve(slack_with_package());
    f.with_slack("method = \"remote\"");
    let npx = f.program("npx");
    f.write_config(&format!(
        "{}{}",
        f.slack_config(
            "x",
            "method = \"npm\"\ninputs.token = { secret = \"slack-token\" }"
        ),
        f.record(
            "inputs = { token = { secret = \"slack-token\" } }\nmethod = \"npm:@acme/slack-mcp\"\nargs = []\n"
        )
    ));

    let outcome = f.run().await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "method_switch: {:?}",
        f.errors()
    );
    let entry = &f.mcp_json()["mcpServers"]["slack"];
    assert_eq!(
        entry["command"],
        npx.to_str().expect("UTF-8"),
        "method_switch"
    );
    assert_secret_absent(f.cx.dirs().data_dir(), TOKEN);
    assert_eq!(
        entry["env"]["SLACK_TOKEN"], "${PANDRA_MCP_S1}",
        "method_switch"
    );
    assert_eq!(
        f.mcp_use(&outcome)["slack"].method,
        "npm:@acme/slack-mcp",
        "method_switch"
    );

    // replacement_keeps_required; the transcript keeps the failed run's session and record.
    let failing = Scenario::answer(ANSWER)
        .with_mcp_status(vec![vec![
            json!({"name": "slack", "status": "failed", "error": "no"}),
        ]])
        .with_transcript();
    let f = Fixture::new(&failing, Asking::No, &[]).await;
    f.with_slack("required = true");
    f.program("npx");
    f.write_config(&format!(
        "{}{}",
        f.slack_config(
            "corp-slack",
            "package = \"npm\"\nname = \"@acme/slack-mcp\"\nversion = \"2.1.0\"\nenv.SLACK_TOKEN = \"{token}\"\ninputs.token = { secret = \"slack-token\" }"
        ),
        f.record("inputs = { token = { secret = \"slack-token\" } }\nmethod = \"npm:@acme/slack-mcp\"\nargs = []\n")
    ));

    let outcome = f.run().await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Failed,
        "replacement_keeps_required: a required server that failed fails the run"
    );
    assert_eq!(
        f.mcp_use(&outcome)["slack"],
        McpUse {
            configuration: Some("corp-slack".to_owned()),
            method: "npm:@acme/slack-mcp".to_owned(),
            replaced: true,
        },
        "replacement_keeps_required"
    );
    assert_secret_absent(f.cx.dirs().data_dir(), TOKEN);

    // command_replacement
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    f.with_slack("");
    let program = f.program("myserver");
    f.write_config(&format!(
        "{}{}",
        f.slack_config(
            "gh",
            "command = \"myserver\"\nargs = [\"stdio\"]\nenv.GITHUB_PERSONAL_ACCESS_TOKEN = \"{token}\"\ninputs.token = { secret = \"slack-token\" }"
        ),
        f.record("inputs = { token = { secret = \"slack-token\" } }\nmethod = \"command:myserver\"\nargs = [\"stdio\"]\n")
    ));

    let outcome = f.run().await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "command_replacement: {:?}",
        f.errors()
    );
    let entry = &f.mcp_json()["mcpServers"]["slack"];
    assert_eq!(
        entry["command"],
        program.to_str().expect("UTF-8"),
        "command_replacement"
    );
    assert_eq!(entry["args"], json!(["stdio"]), "command_replacement");
    assert_eq!(
        entry["env"]["GITHUB_PERSONAL_ACCESS_TOKEN"], "${PANDRA_MCP_S1}",
        "command_replacement"
    );
    assert_secret_absent(f.cx.dirs().data_dir(), TOKEN);
}

/// Runs with the slack configuration's inputs `mcp` written by hand, and returns the error after
/// checking that the run read no secret and started nothing.
async fn refused_by_planning(mcp: &str) -> (Fixture, ErrorObject) {
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    f.with_slack("");
    f.write_config(&f.slack_config("slack-work", mcp));

    let outcome = f.run().await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Failed,
        "planning refuses the run"
    );
    assert!(!f.secret_was_read(), "no secret was read");
    assert!(!f.started(), "nothing started");
    let error = f.error();
    (f, error)
}

#[tokio::test]
async fn a_secret_on_a_non_secret_input_is_refused() {
    let (f, error) = refused_by_planning(
        "inputs.token = { secret = \"slack-token\" }\ninputs.tenant-id = { secret = \"slack-token\" }",
    )
    .await;

    assert_eq!(codes(&error), [IssueCode::InputNotSecret], "{error:?}");
    assert_eq!(
        error.remediation[0].command.as_deref().unwrap_or_default(),
        format!(
            "pandra config mcp set slack-work --agent {} --server slack --value tenant-id=VALUE",
            f.identity()
        )
    );
}

#[tokio::test]
async fn a_literal_on_a_secret_input_is_refused() {
    let (_f, error) =
        refused_by_planning("inputs.token = \"tok\"\ninputs.tenant-id = \"T0123\"").await;

    assert_eq!(codes(&error), [IssueCode::InputInvalid], "{error:?}");
    assert!(
        error.issues[0]
            .message
            .ends_with("input token is secret; give it with --secret"),
        "{}",
        error.issues[0].message
    );
}
