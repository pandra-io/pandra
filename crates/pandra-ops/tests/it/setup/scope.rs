//! A setup limited to an agent's gaps: the servers and variables its blockers name, and nothing
//! else, the target included.

use std::collections::BTreeSet;
use std::sync::Arc;

use pandra_ops::{Answer, SetupScope, ask_setup, check_setup, finish_setup, setup_scope};
use pandra_protocol::{Issue, IssueCode, SetupTarget, ValueOriginKind};
use serde_json::json;

use super::SAVED;
use crate::scripted_prompter::ScriptedPrompter;
use crate::setup_common::Fixture;

/// A blocker of `code` with `details`.
fn blocker(code: IssueCode, details: serde_json::Value) -> Issue {
    Issue {
        code,
        message: String::new(),
        details: Some(details),
    }
}

/// The scope that names `servers` and `variables`.
fn gaps(servers: &[&str], variables: &[&str]) -> SetupScope {
    let set = |names: &[&str]| -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    };
    SetupScope::Gaps {
        servers: set(servers),
        variables: set(variables),
    }
}

#[test]
fn a_scope_names_the_gaps() {
    let server = |code, name: &str| blocker(code, json!({ "server": name, "input": "token" }));
    let rows = [
        (
            "an input missing",
            server(IssueCode::InputMissing, "slack"),
            gaps(&["slack"], &[]),
        ),
        (
            "an input refused",
            server(IssueCode::InputInvalid, "slack"),
            gaps(&["slack"], &[]),
        ),
        (
            "an input not secret",
            server(IssueCode::InputNotSecret, "slack"),
            gaps(&["slack"], &[]),
        ),
        (
            "a server not allowed",
            server(IssueCode::McpServerNotAllowed, "time"),
            gaps(&["time"], &[]),
        ),
        (
            "a server changed",
            server(IssueCode::McpServerChanged, "time"),
            gaps(&["time"], &[]),
        ),
        (
            "a variable not set",
            blocker(
                IssueCode::EnvMissing,
                json!({ "name": "CHANNEL", "secret": false }),
            ),
            gaps(&[], &["CHANNEL"]),
        ),
        (
            "a secret variable not set",
            blocker(
                IssueCode::EnvMissing,
                json!({ "name": "TOKEN", "secret": true }),
            ),
            gaps(&[], &[]),
        ),
        (
            "a method that cannot run here",
            server(IssueCode::McpMethodUnsupported, "slack"),
            gaps(&[], &[]),
        ),
        (
            "an approval",
            blocker(IssueCode::PackageNotApproved, json!({})),
            gaps(&[], &[]),
        ),
    ];
    for (row, issue, want) in rows {
        assert_eq!(setup_scope(&[issue]), want, "{row}");
    }
}

#[tokio::test]
async fn a_scoped_setup_asks_only_the_gaps() {
    let fixture = Fixture::new(
        "\n[mcp-servers.time]\nurl = \"https://time.example/mcp\"\n\n[env.CHANNEL]\ndescription = \"channel to post to\"\n\n[env.REGION]\ndescription = \"region\"\n",
    )
    .await;
    fixture.configure(&format!(
        "{SAVED}\n[targets.work]\nharness = \"claude-code\"\n\n[agents.\"notifier\"]\ntarget = \"work\"\nenv.REGION = \"eu\"\n"
    ));
    // `slack`'s saved configuration and its allowance, then `CHANNEL`'s value; any other
    // question, `time`'s, `REGION`'s, or the target's, finds no answer and fails.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            Answer::Selected(vec![0]),
            Answer::Yes,
            Answer::Text("alerts".to_owned()),
        ],
        Vec::new(),
    ));
    let cx = fixture.terminal(&prompter, &[("SLACK_TOKEN", "tok")]);

    let answers = ask_setup(&cx, "notifier".to_owned(), gaps(&["slack"], &["CHANNEL"]))
        .await
        .expect("asked");

    assert_eq!(prompter.asked().len(), 3, "{:#?}", prompter.asked());
    let preview = check_setup(&cx, &answers)
        .await
        .expect("checked")
        .preview
        .expect("a check has a preview");
    assert_eq!(
        super::headed(&preview.changes),
        [(
            "Agent notifier".to_owned(),
            vec!["MCP server slack", "variable CHANNEL"]
        )]
    );
    let document = finish_setup(&cx, &answers, Some(preview.reviewed))
        .await
        .expect("saved");
    // The target kept is reported as the agent's own.
    assert_eq!(
        document.target,
        Some(SetupTarget {
            name: "work".to_owned(),
            origin: ValueOriginKind::Agent,
        })
    );
    let text = fixture.text();
    assert!(
        text.contains("target = \"work\"") && text.contains("env.REGION = \"eu\""),
        "{text}"
    );
}
