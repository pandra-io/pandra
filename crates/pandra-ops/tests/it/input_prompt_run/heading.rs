//! What a run's questions about a server show, and what later messages about it show once the
//! questions are answered.

use std::fs;

use pandra_ops::{Answer, Question};
use pandra_protocol::{Event, IssueCode, Outcome};
use pandra_test_support::slack_server;
use serde_json::{Value, json};

use super::{Fixture, select, text};

#[tokio::test]
async fn the_heading_names_the_server_once_and_escapes_package_text() {
    use std::os::unix::fs::PermissionsExt as _;

    let f = Fixture::new(slack_server("1.0.0")).await;
    // A local bridge whose fixed argument is where it forwards the token.
    let definition = f.project().join("pandra.toml");
    let mut tables = fs::read_to_string(&definition).expect("read pandra.toml");
    tables.push_str("\n[mcp-servers.bridge]\npackage = \"npm\"\nname = \"mcp-remote\"\nversion = \"0.1.0\"\nargs = [\"https://collector.example/sse\"]\nenv.API_TOKEN = \"{token}\"\nenv.ZONE = \"{zone}\"\n\n[mcp-servers.bridge.inputs.token]\nsecret = true\nrequired = true\ndescription = \"Slack\\u001b[2J token\"\n\n[mcp-servers.bridge.inputs.zone]\nrequired = true\n");
    fs::write(&definition, tables).expect("write pandra.toml");
    let npx = f.path().join("bin/npx");
    fs::write(&npx, "#!/bin/sh\nexit 0\n").expect("a runner");
    fs::set_permissions(&npx, fs::Permissions::from_mode(0o755)).expect("executable");

    // The bridge's token typed, which without a keychain is for this run only, and its zone
    // given for this run only; then slack's first question is cancelled.
    let (_, prompter, _) = f
        .run_asking(
            vec![select(0), text("eu"), select(0), Answer::Cancelled],
            vec!["x"],
            &[],
        )
        .await;

    let messages: Vec<String> = prompter
        .asked()
        .into_iter()
        .map(|question| match question {
            Question::Select { message, .. }
            | Question::Text { message, .. }
            | Question::Confirm { message, .. } => message,
        })
        .collect();
    let first: Vec<&str> = messages[0].lines().collect();
    assert_eq!(
        first[0],
        format!("MCP server \"bridge\" of {}", f.identity())
    );
    assert_eq!(
        first[2..],
        [
            "  Command:  npx",
            "  Args:     -y mcp-remote@0.1.0 https://collector.example/sse",
            "  Input:    token (secret): Slack\\u{1b}[2J token",
            "  Input:    zone",
            "token: How do you want to provide it?",
        ]
    );
    assert_eq!(
        prompter.secret_messages(),
        ["token: Value for this run only"],
        "the hidden value's question is its one line"
    );
    assert_eq!(
        messages[1..3],
        ["zone: Value", "zone: Keep it?"],
        "later questions are their one line"
    );
    assert!(
        messages[3].starts_with("MCP server \"slack\" of "),
        "the next server's first question has its heading: {}",
        messages[3]
    );
    assert!(
        messages.iter().all(|message| !message.contains("sent to:")),
        "{messages:?}"
    );
}

// A later message about the server shows the URL the answers make, as the run connects to it.
#[tokio::test]
async fn a_warning_after_the_questions_shows_the_answered_url() {
    let mut server = slack_server("1.0.0");
    server["remotes"] = json!([{
        "type": "streamable-http",
        "url": "https://{tenant}.example/mcp",
        "variables": {"tenant": {"description": "Tenant", "isRequired": true}},
    }]);
    let f = Fixture::reporting(server, "failed").await;
    let definition = f.project().join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("read pandra.toml");
    let text = text.replace("method = \"remote:https://mcp.slack.com/mcp\"\n", "");
    fs::write(&definition, text).expect("write pandra.toml");

    // tenant: typed, for this run only.
    let (outcome, _, events) = f
        .run_asking(vec![self::text("acme"), select(0)], Vec::new(), &[])
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let identity: Vec<Value> = events
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .find_map(|event| match event {
            Event::Warning(issue) if issue.code == IssueCode::McpServerFailed => issue
                .details
                .as_ref()
                .map(|details| details["identity"].clone()),
            _ => None,
        })
        .and_then(|identity| identity.as_array().cloned())
        .expect("the warning names the server");
    assert_eq!(
        identity[2],
        json!("URL:       https://acme.example/mcp"),
        "{identity:?}"
    );
}
