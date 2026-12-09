//! What `config setup`'s questions show of a server: its rows before the values are given, and
//! the destination the answers make before `Allow it?`.

use std::sync::Arc;

use pandra_ops::{
    AllowanceView, Answer, Confirmations, Framing, Interaction, ItemFraming, ItemKind, LoadRequest,
    PartFraming, Question, Row, RowLabel, SetupScope, agent_load, ask_setup, config_setup,
};
use pandra_package::Digest;
use pandra_protocol::LocalName;

use super::{Fixture, ScriptedPrompter, select, text};
use crate::common::write_package;

#[tokio::test]
async fn a_setup_question_carries_its_framing() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    // New values; tenant-id typed; the token's source asked, then the walk cancelled at its kind.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(0), text("T0123"), select(0), Answer::Cancelled],
        Vec::new(),
    ));

    config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect_err("cancelled");

    let part = Arc::new(PartFraming {
        label: "MCP server".to_owned(),
        name: "slack".to_owned(),
        of: None,
        details: vec![
            "com.slack/slack-mcp 1.0.0".to_owned(),
            "https://mcp.slack.com/mcp".to_owned(),
        ],
        rows: vec![
            Row::one(RowLabel::Server, "com.slack/slack-mcp 1.0.0".to_owned()),
            Row::one(
                RowLabel::Registry,
                format!("MCP Registry, {}", fixture.registry_host()),
            ),
            Row::one(RowLabel::Url, "https://mcp.slack.com/mcp".to_owned()),
        ],
        server: Some("slack".to_owned()),
    });
    let token = |question: &str| {
        Some(Framing {
            part: Some(Arc::clone(&part)),
            item: Some(ItemFraming {
                kind: ItemKind::Input,
                name: "token".to_owned(),
                hint: Some("Slack bot token · required · secret".to_owned()),
                key: "token".to_owned(),
            }),
            question: question.to_owned(),
            refused: None,
            allowance: None,
            placeholder: None,
        })
    };
    assert_eq!(
        prompter.framings(),
        [
            Some(Framing {
                part: Some(Arc::clone(&part)),
                item: None,
                question: "Which values does it use?".to_owned(),
                refused: None,
                allowance: None,
                placeholder: None,
            }),
            Some(Framing {
                part: Some(Arc::clone(&part)),
                item: Some(ItemFraming {
                    kind: ItemKind::Input,
                    name: "tenant-id".to_owned(),
                    hint: Some("Slack workspace ID · required".to_owned()),
                    key: "tenant-id".to_owned(),
                }),
                question: "Value".to_owned(),
                refused: None,
                allowance: None,
                placeholder: None,
            }),
            token("How do you want to provide it?"),
            token("Where is the value?"),
        ]
    );
    // The command line's prompter, which keeps the default, gets the message as before.
    let Some(Question::Select { message, .. }) = prompter.asked().pop() else {
        panic!("the source's kind is a list: {:?}", prompter.asked());
    };
    assert_eq!(message, "token: Where is the value?");
}

#[tokio::test]
async fn the_setup_confirmation_shows_the_answered_url() {
    let mut server = pandra_test_support::slack_server("1.0.0");
    server["remotes"] = serde_json::json!([{
        "type": "streamable-http",
        "url": "https://{tenant}.example/mcp",
        "variables": {"tenant": {"description": "Tenant", "isRequired": true}},
    }]);
    let fixture = Fixture::serving(server, "").await;
    fixture.configure("");
    // New values; tenant typed; allowed.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(0), text("acme"), Answer::Yes, select(0)],
        Vec::new(),
    ));

    config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect("set up");

    let asked = prompter.asked();
    // The allowance, then the target question.
    let Some(Question::Confirm { message, .. }) = asked.iter().rev().nth(1) else {
        panic!("the allowance is asked before the target: {asked:?}");
    };
    assert!(
        message.contains("\n  URL:       https://acme.example/mcp\n"),
        "{message}"
    );
    let text = fixture.text();
    assert!(
        text.contains("url = \"https://acme.example/mcp\""),
        "the record allows the URL the question showed: {text}"
    );
}

#[tokio::test]
async fn the_setup_question_shows_the_url_its_defaults_make() {
    // The URL's default decides where it connects, though its required headers have no value.
    let mut server = pandra_test_support::slack_server("1.0.0");
    server["remotes"][0]["url"] = serde_json::json!("https://{region}.slack.example/mcp");
    server["remotes"][0]["variables"] =
        serde_json::json!({"region": {"description": "Region", "default": "us"}});
    let fixture = Fixture::serving(server, "").await;
    fixture.configure("");
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Cancelled], Vec::new()));

    config_setup(
        &fixture.cx(
            Interaction::Terminal,
            Confirmations::Ask,
            Some(Arc::<ScriptedPrompter>::clone(&prompter)),
        ),
        "notifier".to_owned(),
    )
    .await
    .expect_err("cancelled");

    let framings = prompter.framings();
    let rows = framings
        .first()
        .and_then(|framing| framing.as_ref()?.part.as_ref())
        .map(|part| part.rows.clone());
    assert_eq!(
        rows.as_deref().and_then(|rows| rows.last()),
        Some(&Row::one(
            RowLabel::Url,
            "https://us.slack.example/mcp".to_owned()
        ))
    );
}

// A server whose default method cannot run here is named by its registry name alone: its
// method gives no rows to show. `pandra build` chooses a method that runs, so only a stored
// package, such as one a later Pandra refuses, holds such a default.
#[tokio::test]
async fn the_setup_question_of_an_unsupported_server_names_it_alone() {
    let fixture = Fixture::new("").await;
    fixture.configure("");
    let method = serde_json::json!({
        "registryType": "npm", "identifier": "@acme/notes", "version": "2.1.0",
        "transport": {"type": "stdio"},
        "environmentVariables": [{"name": "NODE_OPTIONS", "value": "--x"}],
    });
    let entry = serde_json::json!({
        "name": "io.example/notes", "version": "2.1.0", "packages": [method],
    })
    .to_string();
    let file = fixture.project().join("notes.agent.tar");
    write_package(
        &file,
        &serde_json::json!({
            "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
            "name": "notes",
            "mcpServers": {"notes": {
                "default": "npm:@acme/notes",
                "methods": [{"id": "npm:@acme/notes", "package": method}],
                "registry": {
                    "digest": Digest::sha256(entry.as_bytes()).to_string(),
                    "name": "io.example/notes",
                    "url": "https://registry.example.com",
                    "version": "2.1.0",
                },
            }},
        }),
        &[("mcp/notes/server.json", &entry)],
    );
    let cx = fixture.cx(Interaction::NonInteractive, Confirmations::Ask, None);
    agent_load(
        &cx,
        LoadRequest {
            file,
            name: Some(LocalName::try_new("notes").expect("a name")),
        },
    )
    .await
    .expect("load");
    // Skip.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(1), select(0)],
        Vec::new(),
    ));

    config_setup(&fixture.terminal(&prompter, &[]), "notes".to_owned())
        .await
        .expect("set up");

    let Some(Question::Select { message, .. }) = prompter.asked().first().cloned() else {
        panic!("a choice first");
    };
    assert_eq!(
        message,
        "MCP server \"notes\" of notes (io.example/notes)\nWhich values does it use?"
    );
}

#[tokio::test]
async fn allow_it_is_asked_framed() {
    let mut templated = pandra_test_support::slack_server("1.0.0");
    templated["remotes"] = serde_json::json!([{
        "type": "streamable-http",
        "url": "https://{tenant}.example/mcp",
        "variables": {"tenant": {"description": "Tenant", "isRequired": true}},
    }]);
    // (row, the served server, the configuration file, the answers, the URL, the inputs)
    let rows = [
        (
            "a saved configuration",
            pandra_test_support::slack_server("1.0.0"),
            super::SAVED,
            vec![select(0), Answer::Yes, select(0)],
            "https://mcp.slack.com/mcp",
            vec![
                "tenant-id  <- \"T0123\"".to_owned(),
                "token      <- secret slack-token (env SLACK_TOKEN)".to_owned(),
            ],
        ),
        (
            "new values",
            templated,
            "",
            vec![select(0), text("acme"), Answer::Yes, select(0)],
            "https://acme.example/mcp",
            vec!["tenant  <- \"acme\"".to_owned()],
        ),
    ];
    for (row, server, config, answers, url, inputs) in rows {
        let fixture = Fixture::serving(server, "").await;
        fixture.configure(config);
        let prompter = Arc::new(ScriptedPrompter::new(answers, Vec::new()));

        config_setup(
            &fixture.terminal(&prompter, &[("SLACK_TOKEN", "tok")]),
            "notifier".to_owned(),
        )
        .await
        .expect("set up");

        let at = prompter
            .asked()
            .iter()
            .position(|question| matches!(question, Question::Confirm { .. }))
            .expect("Allow it? is asked");
        let framing = prompter.framings()[at].clone().expect("a framing");
        let part = framing.part.as_deref().expect("the server's part");
        let allowance = framing.allowance.as_ref().expect("an allowance");
        assert_eq!(
            (
                (part.label.as_str(), part.name.as_str(), part.of),
                framing.item.as_ref(),
                framing.question.as_str()
            ),
            (("MCP server", "slack", None), None, "Allow it?"),
            "{row}"
        );
        // The part is the one the server's first question is framed with.
        assert_eq!(
            prompter.framings()[0]
                .as_ref()
                .and_then(|first| first.part.clone()),
            framing.part,
            "{row}"
        );
        assert_eq!(
            (
                allowance.server.as_str(),
                allowance.agent.as_str(),
                allowance.rows.shown(),
                allowance.replaces.as_deref(),
            ),
            (
                "slack",
                "notifier",
                vec![
                    Row::one(RowLabel::Server, "com.slack/slack-mcp 1.0.0".to_owned()),
                    Row::one(
                        RowLabel::Registry,
                        format!("MCP Registry, {}", fixture.registry_host()),
                    ),
                    Row::one(RowLabel::Url, url.to_owned()),
                    Row {
                        label: RowLabel::Inputs,
                        items: inputs,
                    },
                ],
                None,
            ),
            "{row}"
        );
    }
}

#[tokio::test]
async fn allow_it_says_which_server_a_saved_replacement_replaces() {
    let fixture = Fixture::serving(pandra_test_support::slack_server("1.0.0"), "").await;
    fixture.configure("[mcp.slack-corp]\nurl = \"https://slack.corp.example/mcp\"\n");
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(0), Answer::Yes, select(0)],
        Vec::new(),
    ));

    config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect("set up");

    let at = prompter
        .asked()
        .iter()
        .position(|question| matches!(question, Question::Confirm { .. }))
        .expect("Allow it? is asked");
    let framing = prompter.framings()[at].clone().expect("a framing");
    assert_eq!(
        framing
            .allowance
            .as_ref()
            .and_then(AllowanceView::replacement)
            .as_deref(),
        Some("Replaces the agent's server with the remote https://slack.corp.example/mcp.")
    );
}

#[tokio::test]
async fn a_walk_counts_the_servers_it_asks() {
    // Three servers of the agent's own beside the package's `slack`, each with a required input
    // that has no value.
    let server = |name: &str| {
        format!(
            "\n[mcp-servers.{name}]\npackage = \"npm\"\nname = \"{name}-mcp\"\nversion = \"0.1.0\"\nenv.TENANT = \"{{tenant}}\"\n\n[mcp-servers.{name}.inputs.tenant]\nrequired = true\n"
        )
    };
    let fixture = Fixture::new(&["alpha", "beta", "gamma"].map(server).concat()).await;
    fixture.configure("");
    // (row, the scope, each server's count, in the manifest's order)
    let rows = [
        (
            "two gaps of four servers",
            SetupScope::Gaps {
                servers: ["alpha".to_owned(), "gamma".to_owned()].into(),
                variables: std::collections::BTreeSet::new(),
            },
            vec![Some((1, 2)), Some((2, 2))],
        ),
        (
            "every server",
            SetupScope::All,
            vec![Some((1, 4)), Some((2, 4)), Some((3, 4)), Some((4, 4))],
        ),
        (
            "one server",
            SetupScope::Gaps {
                servers: ["beta".to_owned()].into(),
                variables: std::collections::BTreeSet::new(),
            },
            vec![None],
        ),
    ];
    for (row, scope, want) in rows {
        // Each server skipped; the target's question, which only the whole walk asks, cancelled.
        let mut answers = vec![select(1); want.len()];
        answers.push(Answer::Cancelled);
        let prompter = Arc::new(ScriptedPrompter::new(answers, Vec::new()));
        let cx = fixture.terminal(&prompter, &[]);

        let _ = ask_setup(&cx, "notifier".to_owned(), scope).await;

        let counts: Vec<_> = prompter
            .framings()
            .into_iter()
            .flatten()
            .filter(|framing| framing.question == "Which values does it use?")
            .map(|framing| framing.part.expect("a server's part").of)
            .collect();
        assert_eq!(counts, want, "{row}");
    }
}
