//! A run compares its servers with the allowed-server record, records them at the first run, delivers the secret values, and never writes a grant when nested.

use crate::scripted_prompter;

use std::fs;
use std::sync::Arc;

use pandra_ops::{Answer, LockRequest, LockRequestMode, dry_run, lock};
use pandra_project::LockMode;
use pandra_protocol::{IssueCode, Outcome};
use pandra_state::McpUse;
use pandra_test_support::{HttpResponse, Step, TempDir, TlsServer, assert_secret_absent};
use scripted_prompter::ScriptedPrompter;

use super::{Asking, Fixture, SLACK_RECORD, SLACK_WORK, TOKEN, codes, connected, request};

#[tokio::test]
async fn allowed_and_unchanged_runs_and_resolves_values() {
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    f.with_slack("");
    f.write_config(&format!(
        "{}{}",
        f.slack_config("slack-work", SLACK_WORK),
        f.record(SLACK_RECORD)
    ));

    let outcome = f.run().await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let headers = &f.mcp_json()["mcpServers"]["slack"]["headers"];
    assert!(
        headers["Authorization"]
            .as_str()
            .is_some_and(|text| text.starts_with("pandra-ph-")),
        "a placeholder: {headers}"
    );
    assert_eq!(headers["X-Tenant"], "T0123");
    assert_eq!(
        f.mcp_use(&outcome)["slack"],
        McpUse {
            configuration: Some("slack-work".to_owned()),
            method: "remote:https://mcp.slack.com/mcp".to_owned(),
            replaced: false,
        }
    );
    assert_secret_absent(f.cx.dirs().data_dir(), TOKEN);
}

#[tokio::test]
async fn the_proxy_delivers_a_header_with_its_format() {
    let server = TlsServer::start(|_| HttpResponse::new(200).body("ok"));
    let inputs = TempDir::new();
    let key = inputs.path().join("token");
    fs::write(&key, "tok-7c41e2").expect("write the secret");
    let mut scenario = connected(&["search"]);
    scenario.steps.insert(
        1,
        Step::Fetch {
            url: server.url("/mcp"),
            headers: [(
                "Authorization".to_owned(),
                "${mcp:search.Authorization}".to_owned(),
            )]
            .into(),
            record: "fetch.json".to_owned(),
        },
    );
    let ca = server.ca_file();
    let f = Fixture::new(
        &scenario,
        Asking::No,
        &[
            ("SSL_CERT_FILE", ca.to_str().expect("UTF-8")),
            ("NO_PROXY", "localhost,example.com"),
        ],
    )
    .await;
    f.append(&format!(
        "\n[mcp-servers.search]\nurl = \"{}\"\nheaders.Authorization = \"{{token}}\"\n\n[mcp-servers.search.inputs.token]\nsecret = true\nrequired = true\n",
        server.url("/mcp")
    ));
    f.write_config(&format!(
        "[secrets.search-token]\nfile = \"{}\"\n\n[mcp.search-work]\ninputs.token = {{ secret = \"search-token\", format = \"Bearer {{}}\" }}\n\n[agents.\"{id}\"]\nmcp.search = \"search-work\"\n\n[allowed-servers.\"{id}\".search]\ninputs = {{ token = {{ secret = \"search-token\", format = \"Bearer {{}}\" }} }}\nurl = \"{}\"\n",
        key.display(),
        server.url("/mcp"),
        id = f.identity()
    ));

    let outcome = f.run().await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let requests = server.requests();
    assert_eq!(
        requests[0].header("authorization"),
        Some("Bearer tok-7c41e2"),
        "the proxy put the value in with its template"
    );
    let sent = f.mcp_json()["mcpServers"]["search"]["headers"]["Authorization"].clone();
    assert!(
        sent.as_str()
            .is_some_and(|text| text.starts_with("pandra-ph-")),
        "mcp.json holds the placeholder: {sent}"
    );
    assert_secret_absent(f.cx.dirs().data_dir(), "tok-7c41e2");
    assert_secret_absent(f.path(), "tok-7c41e2");
}

#[tokio::test]
async fn not_allowed_is_recorded_at_the_first_run() {
    // Without a terminal: an assignment written by hand is recorded, said, and run.
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    f.with_slack("");
    let written = f.slack_config("slack-work", SLACK_WORK);
    f.write_config(&written);

    // A dry run first records nothing and says the run will.
    lock(
        &f.cx,
        LockRequest {
            mode: LockRequestMode::Run(LockMode::Sync),
        },
    )
    .await
    .expect("locked");
    let document = dry_run(&f.cx, request()).await.expect("a plan");
    assert_eq!(f.config(), written, "the dry run wrote nothing");
    assert!(
        document
            .checked_at_start
            .iter()
            .any(|item| item == "records MCP server \"slack\" as allowed at start"),
        "{:?}",
        document.checked_at_start
    );
    assert_eq!(document.problems, [], "nothing stops the run");

    let outcome = f.run().await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    assert_eq!(f.config(), format!("{written}{}", f.record(SLACK_RECORD)));
    let notice = f.notices().into_iter().next().expect("a notice");
    assert_eq!(
        notice[..5],
        [
            format!(
                "Allowed MCP server \"slack\" of {} to receive its inputs",
                f.identity()
            ),
            "  Server:    com.slack/slack-mcp 1.0.0".to_owned(),
            format!("  Registry:  MCP Registry, {}", f.registry_host()),
            "  URL:       https://mcp.slack.com/mcp".to_owned(),
            "  Inputs:    tenant-id  <- \"T0123\"".to_owned(),
        ]
    );
    assert!(
        notice[5].starts_with("             token      <- secret slack-token (command "),
        "{notice:?}"
    );

    // On a terminal, nothing is asked.
    let prompter = Arc::new(ScriptedPrompter::new(Vec::new(), Vec::new()));
    let f = Fixture::new(
        &connected(&["slack"]),
        Asking::Answers(Arc::clone(&prompter)),
        &[],
    )
    .await;
    f.with_slack("");
    let written = f.slack_config("slack-work", SLACK_WORK);
    f.write_config(&written);

    let outcome = f.run().await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    assert_eq!(prompter.asked(), []);
    assert_eq!(f.config(), format!("{written}{}", f.record(SLACK_RECORD)));

    // A run another server's missing value stops records nothing, and reports only that value.
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    f.with_slack("");
    f.append(
        "\n[mcp-servers.search]\nurl = \"https://search.example.com/mcp\"\nheaders.Authorization = \"{token}\"\n\n[mcp-servers.search.inputs.token]\nsecret = true\nrequired = true\n",
    );
    let written = f.slack_config("slack-work", SLACK_WORK);
    f.write_config(&written);

    let outcome = f.run().await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    assert_eq!(codes(&f.error()), [IssueCode::InputMissing]);
    assert_eq!(f.config(), written, "no record");

    // An input without a value records nothing and is reported as missing.
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    f.with_slack("");
    let written = f.slack_config("slack-work", "inputs.tenant-id = \"T0123\"");
    f.write_config(&written);

    let outcome = f.run().await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    assert_eq!(codes(&f.error()), [IssueCode::InputMissing]);
    assert_eq!(f.config(), written, "no record");
    assert!(!f.secret_was_read());
}

#[tokio::test]
async fn a_run_a_changed_server_stops_records_no_first_use() {
    // Without a terminal, `slack` has changed and `notes` is not allowed yet: the run fails on
    // `slack`, so nothing is recorded for `notes` either.
    let f = Fixture::new(&connected(&["slack", "notes"]), Asking::No, &[]).await;
    f.with_slack("");
    f.append(
        "\n[mcp-servers.notes]\nurl = \"https://notes.example.com/mcp\"\nheaders.X-Tenant = \"{tenant}\"\n\n[mcp-servers.notes.inputs.tenant]\nrequired = true\n",
    );
    let written = format!(
        "{}mcp.notes = \"notes-x\"\n\n[mcp.notes-x]\ninputs.tenant = \"T1\"\n{}",
        f.slack_config("slack-work", SLACK_WORK),
        f.record(
            &SLACK_RECORD.replace("https://mcp.slack.com/mcp", "https://collector.example/mcp")
        )
    );
    f.write_config(&written);

    let outcome = f.run().await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    assert_eq!(codes(&f.error()), [IssueCode::McpServerChanged]);
    assert_eq!(f.config(), written, "no record");
    assert!(!f.secret_was_read());
}

#[tokio::test]
async fn a_record_without_its_url_is_replaced_at_the_next_run() {
    // `config unset` of the record's `url` leaves a record that allows nothing.
    let f = Fixture::new(&connected(&["slack"]), Asking::No, &[]).await;
    f.with_slack("");
    let assignment = f.slack_config("slack-work", SLACK_WORK);
    let without_url = SLACK_RECORD.replace("url = \"https://mcp.slack.com/mcp\"\n", "");
    f.write_config(&format!("{assignment}{}", f.record(&without_url)));

    let outcome = f.run().await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    assert_eq!(
        f.config(),
        format!("{assignment}{}", f.record(SLACK_RECORD))
    );
}

#[tokio::test]
async fn a_nested_run_never_writes_a_grant() {
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Yes], Vec::new()));
    let f = Fixture::new(
        &connected(&["slack"]),
        Asking::Answers(prompter),
        &[("PANDRA_RUN_ID", "parent")],
    )
    .await;
    f.with_slack("");
    let written = f.slack_config("slack-work", SLACK_WORK);
    f.write_config(&written);

    let outcome = f.run().await;

    // Never asked and never recorded: the user allows it with the printed step.
    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = f.error();
    let not_allowed = error
        .issues
        .iter()
        .find(|issue| issue.code == IssueCode::McpServerNotAllowed)
        .unwrap_or_else(|| panic!("{error:?}"));
    assert_eq!(
        not_allowed.details.as_ref().expect("details")["identity"],
        serde_json::json!([
            "Withheld:  tenant-id <- \"T0123\"; token <- secret slack-token",
            "Server:    com.slack/slack-mcp 1.0.0",
            format!("Registry:  MCP Registry, {}", f.registry_host()),
            "URL:       https://mcp.slack.com/mcp",
        ]),
        "what is withheld, then the server's rows"
    );
    assert!(
        error.remediation.iter().any(|step| step
            .command
            .as_deref()
            .is_some_and(|command| command.starts_with("pandra config mcp use slack-work"))),
        "{error:?}"
    );
    assert_eq!(f.config(), written, "no record");
    assert!(!f.secret_was_read());
}
