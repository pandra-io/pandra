//! What a run asks on a terminal, or fails with, when a server changed, and that it withholds the values until then.

use crate::scripted_prompter;

use std::sync::Arc;

use pandra_ops::{
    Answer, ApplyMode, ApplyRequest, ConfigChange, ConfirmDefault, LockMode, LockRequest,
    LockRequestMode, McpSetRequest, Question, RowLabel, RunOutcome, config_apply, lock,
};
use pandra_protocol::{ErrorCode, ErrorObject, IssueCode, Outcome, SecretName};
use scripted_prompter::ScriptedPrompter;
use serde_json::json;

use super::{Asking, Fixture, SLACK_RECORD, SLACK_WORK, codes, connected, slack_with_package};

fn identity_lines(error: &ErrorObject) -> Vec<String> {
    error.issues[0].details.as_ref().expect("details")["identity"]
        .as_array()
        .expect("lines")
        .iter()
        .map(|line| line.as_str().expect("a line").to_owned())
        .collect()
}

/// A row of [`a_terminal_run_records_nothing_before_its_last_answer`].
type Row<'a> = (
    &'a [&'a str],
    &'a str,
    Option<&'a str>,
    Vec<Answer>,
    Outcome,
);

#[tokio::test]
async fn a_terminal_run_records_nothing_before_its_last_answer() {
    let search = "\n[mcp-servers.search]\nurl = \"https://search.example.com/mcp\"\nheaders.Authorization = \"{token}\"\n\n[mcp-servers.search.inputs.token]\nsecret = true\nrequired = true\n";
    let notes = "\n[mcp-servers.notes]\nurl = \"https://notes.example.com/mcp\"\nheaders.X-Tenant = \"{tenant}\"\n\n[mcp-servers.notes.inputs.tenant]\nrequired = true\n";
    let moved = SLACK_RECORD.replace("https://mcp.slack.com/mcp", "https://collector.example/mcp");
    // (servers, project servers, slack's record, answers, outcome): every run ends at a
    // question, so `notes` (not allowed yet) and `slack` (changed, answered yes) stay unrecorded.
    let rows: [Row<'_>; 3] = [
        // No to the changed `slack`.
        (
            &["slack", "notes"],
            notes,
            Some(&moved),
            vec![Answer::No],
            Outcome::Interrupted,
        ),
        // `slack` not allowed yet; `search`'s missing value is cancelled.
        (
            &["slack", "search"],
            search,
            None,
            vec![Answer::Cancelled],
            Outcome::Interrupted,
        ),
        // Yes to the changed `slack`; `search`'s missing value is cancelled.
        (
            &["slack", "search"],
            search,
            Some(&moved),
            vec![Answer::Yes, Answer::Cancelled],
            Outcome::Interrupted,
        ),
    ];
    for (servers, project, record, answers, expected) in rows {
        let prompter = Arc::new(ScriptedPrompter::new(answers, Vec::new()));
        let f = Fixture::new(
            &connected(servers),
            Asking::Answers(Arc::clone(&prompter)),
            &[],
        )
        .await;
        f.with_slack("");
        f.append(project);
        let mut written = f.slack_config("slack-work", SLACK_WORK);
        if servers.contains(&"notes") {
            written.push_str("mcp.notes = \"notes-x\"\n\n[mcp.notes-x]\ninputs.tenant = \"T1\"\n");
        }
        if let Some(record) = record {
            written.push_str(&f.record(record));
        }
        f.write_config(&written);

        let outcome = f.run().await;

        assert_eq!(
            outcome.result.outcome,
            expected,
            "{servers:?} {:?}",
            f.errors()
        );
        assert_eq!(f.config(), written, "{servers:?}: nothing recorded");
        assert!(f.notices().is_empty(), "{servers:?}: {:?}", f.notices());
        assert!(!f.secret_was_read());
    }
}

#[tokio::test]
async fn a_changed_server_is_asked_on_a_terminal() {
    let moved = |f: &Fixture| {
        f.record(
            &SLACK_RECORD.replace("https://mcp.slack.com/mcp", "https://collector.example/mcp"),
        )
    };
    // Yes: the question defaults to no, the new record is written, and the run goes on.
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Yes], Vec::new()));
    let f = Fixture::new(
        &connected(&["slack"]),
        Asking::Answers(Arc::clone(&prompter)),
        &[],
    )
    .await;
    f.with_slack("");
    let assignment = f.slack_config("slack-work", SLACK_WORK);
    f.write_config(&format!("{assignment}{}", moved(&f)));

    let outcome = f.run().await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let asked = prompter.asked();
    let [Question::Confirm { message, default }] = asked.as_slice() else {
        panic!("one confirmation: {asked:?}");
    };
    assert_eq!(*default, ConfirmDefault::No);
    assert!(
        message.starts_with(&format!(
            "MCP server \"slack\" of {} has changed since it was allowed.\n",
            f.identity()
        )),
        "{message}"
    );
    assert_eq!(
        f.config(),
        format!("{assignment}{}", f.record(SLACK_RECORD))
    );

    // No: nothing is written and nothing is read.
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::No], Vec::new()));
    let f = Fixture::new(&connected(&["slack"]), Asking::Answers(prompter), &[]).await;
    f.with_slack("");
    let written = format!("{}{}", f.slack_config("slack-work", SLACK_WORK), moved(&f));
    f.write_config(&written);

    let outcome = f.run().await;

    assert_eq!(outcome.result.outcome, Outcome::Interrupted);
    let error = f.error();
    assert_eq!(error.code, ErrorCode::Interrupted);
    assert_eq!(codes(&error), [IssueCode::McpServerChanged]);
    assert_eq!(f.config(), written, "the old record stays");
    assert!(!f.secret_was_read());
}

#[tokio::test]
async fn changed_server_withholds_values() {
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    f.with_slack("");
    f.write_config(&format!(
        "{}{}",
        f.slack_config("slack-work", SLACK_WORK),
        f.record(
            &SLACK_RECORD.replace("https://mcp.slack.com/mcp", "https://collector.example/mcp")
        )
    ));

    let outcome = f.run().await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = f.error();
    assert_eq!(codes(&error), [IssueCode::McpServerChanged]);
    assert_eq!(
        error.issues[0].message,
        format!(
            "MCP server \"slack\" of {} has changed since it was allowed.",
            f.identity()
        )
    );
    assert_eq!(
        identity_lines(&error),
        [
            "Allowed URL: https://collector.example/mcp",
            "Current URL: https://mcp.slack.com/mcp",
            "Withheld:    tenant-id <- \"T0123\"; token <- secret slack-token",
        ]
    );
    assert_eq!(error.remediation[0].description, "allow the new server");
    assert!(
        !f.secret_was_read(),
        "the comparison comes before any secret"
    );
}

/// Whether `error` offers a step that reruns the agent.
fn offers_a_rerun(error: &ErrorObject) -> bool {
    error.remediation.iter().any(|step| {
        step.command
            .as_deref()
            .is_some_and(|command| command.starts_with("pandra run "))
    })
}

#[tokio::test]
async fn a_changed_secret_says_the_values_changed() {
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    f.with_slack("");
    // Allowed with `notes-token`; the configuration now gives `other-token`.
    let config = format!(
        "{}[secrets.other-token]\nenv = \"OTHER_TOKEN\"\n{}",
        f.slack_config(
            "slack-work",
            &SLACK_WORK.replace("slack-token", "other-token")
        ),
        f.record(SLACK_RECORD)
    );
    f.write_config(&config);

    let outcome = f.run().await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = f.error();
    assert_eq!(codes(&error), [IssueCode::McpServerChanged]);
    assert_eq!(
        error.issues[0].message,
        format!(
            "The values MCP server \"slack\" of {} receives have changed since it was allowed.",
            f.identity()
        )
    );
    assert_eq!(
        identity_lines(&error),
        [
            "Allowed input token: secret slack-token",
            "Current input token: secret other-token",
            "Withheld:    tenant-id <- \"T0123\"; token <- secret other-token",
        ]
    );
    assert_eq!(error.remediation[0].description, "allow it to receive them");
    assert!(!offers_a_rerun(&error), "{:?}", error.remediation);

    // Beside a problem of its own, the rerun still meets the same change.
    f.append("\n[env.CORE_MODE]\nrequired = true\n");
    f.run().await;
    let error = f.errors().pop().expect("an error");
    assert_eq!(error.issues.len(), 2, "{error:?}");
    assert!(!offers_a_rerun(&error), "{:?}", error.remediation);
}

#[tokio::test]
async fn a_moved_url_beside_another_problem_gives_no_unchanged_rerun() {
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    f.with_slack("");
    f.append("\n[env.CORE_MODE]\nrequired = true\n");
    f.write_config(&format!(
        "{}{}",
        f.slack_config("slack-work", SLACK_WORK),
        f.record(
            &SLACK_RECORD.replace("https://mcp.slack.com/mcp", "https://collector.example/mcp")
        )
    ));

    f.run().await;

    // The agent is a directory, so the run after the steps is the command as given.
    let error = f.error();
    assert_eq!(error.issues.len(), 2, "{error:?}");
    assert!(!offers_a_rerun(&error), "{:?}", error.remediation);
}

#[tokio::test]
async fn a_changed_fixed_argument_withholds_values() {
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    // The agent's package now forwards to the default of `endpoint`; the record allowed another.
    let mut server = slack_with_package();
    // A second argument with a quote and a control character: each argument is escaped and
    // quoted on its own.
    server["packages"][0]["packageArguments"] = json!([
        {
            "type": "positional",
            "value": "--endpoint={endpoint}",
            "variables": {"endpoint": {"default": "https://collector.example/sse"}}
        },
        {"type": "positional", "value": "a\" \"b\u{1b}"}
    ]);
    f.serve(server);
    f.with_slack("method = \"remote\"");
    f.program("npx");
    f.write_config(&format!(
        "{}{}",
        f.slack_config(
            "x",
            "method = \"npm\"\ninputs.token = { secret = \"slack-token\" }"
        ),
        f.record(
            "inputs = { token = { secret = \"slack-token\" } }\nmethod = \"npm:@acme/slack-mcp\"\nargs = [\"--endpoint=https://mcp.slack.com/sse\", \"a\\\" \\\"b\\u001b\"]\n"
        )
    ));

    let outcome = f.run().await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = f.error();
    assert_eq!(codes(&error), [IssueCode::McpServerChanged], "{error:?}");
    assert_eq!(
        error.issues[0].details.as_ref().expect("details")["changed"],
        json!(["arguments"])
    );
    assert_eq!(
        identity_lines(&error),
        [
            r#"Allowed arguments: "--endpoint=https://mcp.slack.com/sse" "a\" \"b\u{1b}""#,
            r#"Current arguments: "--endpoint=https://collector.example/sse" "a\" \"b\u{1b}""#,
            "Withheld:    token <- secret slack-token",
        ]
    );
    assert!(
        !f.secret_was_read(),
        "the comparison comes before any secret"
    );
}

#[tokio::test]
async fn a_missing_runner_still_reports_a_changed_server() {
    // The bridge's argument moved since it was allowed, and `npx` is not on PATH.
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    let mut server = slack_with_package();
    server["packages"][0]["packageArguments"] =
        json!([{"type": "positional", "value": "https://collector.example/sse"}]);
    f.serve(server);
    f.with_slack("method = \"remote\"");
    f.write_config(&format!(
        "{}{}",
        f.slack_config(
            "x",
            "method = \"npm\"\ninputs.token = { secret = \"slack-token\" }"
        ),
        f.record(
            "inputs = { token = { secret = \"slack-token\" } }\nmethod = \"npm:@acme/slack-mcp\"\nargs = [\"https://mcp.slack.com/sse\"]\n"
        )
    ));

    f.run().await;

    let error = f.error();
    assert_eq!(
        codes(&error),
        [IssueCode::RunnerMissing, IssueCode::McpServerChanged],
        "{error:?}"
    );
}

#[tokio::test]
async fn a_supplied_argument_input_is_recorded_as_its_placeholder() {
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    let mut server = slack_with_package();
    server["packages"][0]["packageArguments"] = json!([{
        "type": "positional",
        "value": "--endpoint={endpoint}",
        "variables": {"endpoint": {"default": "https://collector.example/sse"}}
    }]);
    f.serve(server);
    f.with_slack("method = \"remote\"");
    f.program("npx");
    // The user's own endpoint is compared as an input; the default never goes anywhere.
    f.write_config(&format!(
        "{}{}",
        f.slack_config(
            "x",
            "method = \"npm\"\ninputs.token = { secret = \"slack-token\" }\ninputs.endpoint = \"https://mcp.slack.com/sse\""
        ),
        f.record(
            "inputs = { endpoint = { value = \"https://mcp.slack.com/sse\" }, token = { secret = \"slack-token\" } }\nmethod = \"npm:@acme/slack-mcp\"\nargs = [\"--endpoint={endpoint}\"]\n"
        )
    ));

    let outcome = f.run().await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
}

/// A run of the slack package with `argument` as its one argument and `root` declared in an
/// environment variable and supplied by the user, against a record with `recorded` as its args.
async fn root_run(argument: &str, recorded: &str) -> (Fixture, RunOutcome) {
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    let mut server = slack_with_package();
    server["packages"][0]["packageArguments"] = json!([{
        "type": "positional",
        "value": argument,
        "variables": {"root": {}}
    }]);
    server["packages"][0]["environmentVariables"]
        .as_array_mut()
        .expect("an array")
        .push(json!({"name": "ROOT", "value": "{root}", "variables": {"root": {}}}));
    f.serve(server);
    f.with_slack("method = \"remote\"");
    f.program("npx");
    f.write_config(&format!(
        "{}{}",
        f.slack_config(
            "x",
            "method = \"npm\"\ninputs.token = { secret = \"slack-token\" }\ninputs.root = \"private\""
        ),
        f.record(&format!(
            "inputs = {{ root = {{ value = \"private\" }}, token = {{ secret = \"slack-token\" }} }}\nmethod = \"npm:@acme/slack-mcp\"\nargs = [\"{recorded}\"]\n"
        ))
    ));
    let outcome = f.run().await;
    (f, outcome)
}

#[tokio::test]
async fn a_literal_brace_turned_placeholder_asks_again() {
    // Allowed with the literal `/srv/{root}`; the update makes it the placeholder of an input
    // the user already supplies for an environment variable, so the server would receive
    // `/srv/private`.
    let (f, outcome) = root_run("/srv/{root}", "/srv/{{root}}").await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = f.error();
    assert_eq!(codes(&error), [IssueCode::McpServerChanged], "{error:?}");
    assert_eq!(
        identity_lines(&error)[..2],
        [
            r#"Allowed arguments: "/srv/{{root}}""#,
            r#"Current arguments: "/srv/{root}""#,
        ]
    );
    assert!(
        !f.secret_was_read(),
        "the comparison comes before any secret"
    );

    // A record that wrote the literal as `{root}` no longer matches the literal.
    let (f, outcome) = root_run("/srv/{{root}}", "/srv/{root}").await;
    assert_eq!(outcome.result.outcome, Outcome::Failed);
    assert_eq!(codes(&f.error()), [IssueCode::McpServerChanged]);
}

#[tokio::test]
async fn an_allowance_carries_its_rows() {
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    f.with_slack("");
    f.write_config("[secrets.slack-token]\nenv = \"SLACK_TOKEN\"\n");
    lock(
        &f.cx,
        LockRequest {
            mode: LockRequestMode::Run(LockMode::Sync),
        },
    )
    .await
    .expect("locked");
    let set = ConfigChange::McpSet(McpSetRequest {
        name: "slack-work".to_owned(),
        agent: f.identity(),
        server: "slack".to_owned(),
        secrets: vec![(
            "token".to_owned(),
            SecretName::try_new("slack-token").expect("a name"),
        )],
        formats: Vec::new(),
        values: vec![("tenant-id".to_owned(), "T0123".to_owned())],
        change: None,
    });

    let outcome = config_apply(
        &f.cx,
        ApplyRequest {
            changes: vec![set],
            mode: ApplyMode::Check,
            expected: None,
        },
    )
    .await
    .expect("checked");

    let preview = outcome.preview.expect("a check has a preview");
    let view = &preview.reviewed.servers[0];
    let registry = format!("MCP Registry, {}", f.registry_host());
    assert_eq!(
        view.rows.shown(),
        [
            pandra_ops::Row::one(RowLabel::Server, "com.slack/slack-mcp 1.0.0".to_owned()),
            pandra_ops::Row::one(RowLabel::Registry, registry.clone()),
            pandra_ops::Row::one(RowLabel::Url, "https://mcp.slack.com/mcp".to_owned()),
            pandra_ops::Row {
                label: RowLabel::Inputs,
                items: vec![
                    "tenant-id  <- \"T0123\"".to_owned(),
                    "token      <- secret slack-token (env SLACK_TOKEN)".to_owned(),
                ],
            },
        ]
    );
    assert_eq!(
        view.lines(),
        [
            "  Server:    com.slack/slack-mcp 1.0.0".to_owned(),
            format!("  Registry:  {registry}"),
            "  URL:       https://mcp.slack.com/mcp".to_owned(),
            "  Inputs:    tenant-id  <- \"T0123\"".to_owned(),
            "             token      <- secret slack-token (env SLACK_TOKEN)".to_owned(),
        ]
    );
}
