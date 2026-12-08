//! `pandra add --mcp` with a value that is not a full MCP Registry name: the search, the picker
//! on a terminal, and the error that lists the matches off one.

use crate::common;
use crate::scripted_prompter::ScriptedPrompter;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    AddRequest, AddSource, Answer, Context, ContextOptions, Interaction, McpAdd, OpError, Question,
    Selection, add, parse_mcp_input,
};
use pandra_protocol::{AddDocument, ErrorCode, ErrorObject, IssueCode};
use pandra_test_support::{ScenarioEntry, github_server};
use serde_json::json;

/// The latest `io.github.upstash/context7`, whose methods are a remote and an npm package.
fn context7() -> ScenarioEntry {
    let name = "io.github.upstash/context7";
    ScenarioEntry {
        name: name.to_owned(),
        version: "1.0.0".to_owned(),
        status: "active",
        is_latest: true,
        server: json!({
            "name": name,
            "version": "1.0.0",
            "description": "Up-to-date docs for AI agents",
            "packages": [{
                "registryType": "npm",
                "identifier": "@upstash/context7-mcp",
                "version": "1.0.0",
                "transport": {"type": "stdio"}
            }],
            "remotes": [{"type": "streamable-http", "url": "https://mcp.context7.com/mcp"}]
        }),
    }
}

/// The latest entry `name` with one remote.
fn remote_entry(name: &str) -> ScenarioEntry {
    ScenarioEntry {
        name: name.to_owned(),
        version: "1.0.0".to_owned(),
        status: "active",
        is_latest: true,
        server: json!({
            "name": name,
            "version": "1.0.0",
            "remotes": [{"type": "streamable-http", "url": "https://mcp.example.com/mcp"}]
        }),
    }
}

/// A fixture whose registry holds context7, the GitHub server, and 11 `notes-*` servers, and
/// whose project is empty.
fn fixture() -> Fixture {
    let fixture = Fixture::new();
    let mut entries = vec![
        context7(),
        ScenarioEntry {
            name: "io.github.github/github-mcp-server".to_owned(),
            version: "1.4.0".to_owned(),
            status: "active",
            is_latest: true,
            server: github_server("1.4.0"),
        },
    ];
    entries
        .extend(('a'..='k').map(|letter| remote_entry(&format!("io.github.acme/notes-{letter}"))));
    entries[2].status = "deprecated";
    // Two `quote` servers whose names and methods differ in length, one with a description
    // that holds characters the terminal escapes.
    let mut quoted = ScenarioEntry {
        name: "com.q/quote".to_owned(),
        ..context7()
    };
    quoted.server["name"] = json!("com.q/quote");
    quoted.server["description"] = json!(r#"Search "docs" in C:\repo"#);
    entries.push(quoted);
    entries.push(remote_entry("io.github.acme/quote-board"));
    fixture.serve_registry(entries);
    fixture.define("");
    fixture
}

/// A context on the fixture's registry, on a terminal when `prompter` is given.
fn context(
    fixture: &Fixture,
    prompter: Option<Arc<ScriptedPrompter>>,
    config_file: Option<PathBuf>,
) -> Context {
    context_on(fixture, fixture.registry_url(), prompter, config_file)
}

/// [`context`] on the registry at `base`.
fn context_on(
    fixture: &Fixture,
    base: String,
    prompter: Option<Arc<ScriptedPrompter>>,
    config_file: Option<PathBuf>,
) -> Context {
    let cx = ContextBuilder::new(fixture.project())
        .vars(fixture.env())
        .options(ContextOptions {
            network: NetworkMode::Online,
            interaction: if prompter.is_some() {
                Interaction::Terminal
            } else {
                ContextOptions::default().interaction
            },
            config_file,
            mcp_registry_base: Some(base),
            ..ContextOptions::default()
        })
        .build()
        .expect("a context");
    match prompter {
        Some(prompter) => cx.with_prompter(prompter),
        None => cx,
    }
}

fn mcp(text: &str, method: Option<&str>, name: Option<&str>) -> AddRequest {
    AddRequest {
        source: AddSource::Mcp(McpAdd {
            input: parse_mcp_input(text).expect("a valid input"),
            method: method.map(str::to_owned),
            name: name.map(|name| name.parse().expect("a server name")),
        }),
        kind: pandra_protocol::ComponentKind::McpServer,
        skills: Vec::new(),
        exclude_skills: Vec::new(),
        no_hooks: false,
    }
}

async fn add_off_terminal(fixture: &Fixture, request: AddRequest) -> Result<AddDocument, OpError> {
    add(&context(fixture, None, None), request).await
}

fn definition(fixture: &Fixture) -> String {
    fs::read_to_string(fixture.project().join("pandra.toml")).expect("read pandra.toml")
}

/// The `search=` values the registry was asked for, in order.
fn searches(fixture: &Fixture) -> Vec<String> {
    fixture
        .registry
        .requests()
        .iter()
        .filter_map(|request| {
            request
                .path
                .split_once("search=")
                .map(|(_, rest)| rest.split('&').next().unwrap_or_default().to_owned())
        })
        .collect()
}

/// The commands of an error's steps.
fn commands(object: &ErrorObject) -> Vec<String> {
    object
        .remediation
        .iter()
        .map(|step| step.command.clone().unwrap_or_default())
        .collect()
}

/// The rows of the one `Select` the prompter was asked.
fn picker_rows(prompter: &ScriptedPrompter) -> Vec<Vec<String>> {
    let asked = prompter.asked();
    let [
        Question::Select {
            message, choices, ..
        },
    ] = asked.as_slice()
    else {
        panic!("one select question: {asked:?}");
    };
    assert!(
        message.starts_with("Which MCP server do you want to add?"),
        "the picker's question: {message}"
    );
    choices.iter().map(|choice| choice.cells.clone()).collect()
}

#[tokio::test]
async fn term_rows() {
    let fixture = fixture();
    let _ = add_off_terminal(&fixture, mcp("context7", None, None)).await;
    assert!(searches(&fixture).contains(&"context7".to_owned()));
    // A value with `/` is a name, even one the registry's rules refuse: it is never searched.
    let searched = searches(&fixture).len();
    let error = add_off_terminal(&fixture, mcp("@upstash/context7-mcp", None, None))
        .await
        .expect_err("not a registry name");
    assert_eq!(searches(&fixture).len(), searched, "{error:?}");

    let fixture = self::fixture();
    let error = add_off_terminal(&fixture, mcp("context7@1.2.0", None, None))
        .await
        .expect_err("a term with a version");
    assert_eq!(error.code(), ErrorCode::UsageError);
    let message = error.to_error_object().message;
    assert!(message.contains("namespace/name@1.2.0"), "{message}");
    assert_eq!(fixture.registry.requests().len(), 0);

    // Outside a project nothing is searched.
    let fixture = Fixture::new();
    fixture.serve_registry(vec![context7()]);
    let error = add_off_terminal(&fixture, mcp("context7", None, None))
        .await
        .expect_err("no project");
    assert_eq!(error.code(), ErrorCode::ProjectNotFound);
    assert_eq!(fixture.registry.requests().len(), 0);
}

#[tokio::test]
async fn picker_rows_on_a_terminal() {
    // One match is still shown, and the chosen server is added under its derived name.
    let fixture = fixture();
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Selected(vec![0]), Answer::Selected(vec![0])],
        Vec::new(),
    ));
    add(
        &context(&fixture, Some(Arc::clone(&prompter)), None),
        mcp("context7", None, None),
    )
    .await
    .expect("added");
    let asked = prompter.asked();
    let Question::Select { choices, .. } = &asked[0] else {
        panic!("a select first: {asked:?}");
    };
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].cells[0], "io.github.upstash/context7");
    let text = definition(&fixture);
    assert!(
        text.contains("[mcp-servers.context7]")
            && text.contains("registry = \"io.github.upstash/context7\""),
        "{text}"
    );

    // Every match is listed, in a list typing narrows, and the eleventh can be chosen.
    let fixture = self::fixture();
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Selected(vec![10])],
        Vec::new(),
    ));
    add(
        &context(&fixture, Some(Arc::clone(&prompter)), None),
        mcp("notes", None, None),
    )
    .await
    .expect("added");
    let rows = picker_rows(&prompter);
    assert_eq!(rows.len(), 11);
    assert_eq!(
        rows[0][..2],
        ["io.github.acme/notes-a", "1.0.0 (deprecated)"]
    );
    let asked = prompter.asked();
    let Question::Select {
        message, selection, ..
    } = &asked[0]
    else {
        panic!("a select: {asked:?}");
    };
    assert_eq!(*selection, Selection::Narrowed);
    assert_eq!(message, "Which MCP server do you want to add?");
    assert!(
        definition(&fixture).contains("registry = \"io.github.acme/notes-k\""),
        "{}",
        definition(&fixture)
    );

    // A query with another page is said in the question.
    let fixture = self::fixture();
    let before = definition(&fixture);
    fixture.scenario.lock().expect("not poisoned").page_size = 1;
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Cancelled], Vec::new()));
    let _ = add(
        &context(&fixture, Some(Arc::clone(&prompter)), None),
        mcp("notes", None, None),
    )
    .await;
    let Question::Select { message, .. } = &prompter.asked()[0] else {
        panic!("a select");
    };
    assert!(message.contains("More servers match"), "{message}");
    fixture.scenario.lock().expect("not poisoned").page_size = 0;

    // Cancelling writes nothing.
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Cancelled], Vec::new()));
    let error = add(
        &context(&fixture, Some(prompter), None),
        mcp("notes", None, None),
    )
    .await
    .expect_err("cancelled");
    assert_eq!(error.code(), ErrorCode::Interrupted);
    assert_eq!(definition(&fixture), before);

    // --method and --name apply to the chosen server, and no method question is asked.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Selected(vec![0])],
        Vec::new(),
    ));
    add(
        &context(&fixture, Some(Arc::clone(&prompter)), None),
        mcp("context7", Some("npm"), Some("docs")),
    )
    .await
    .expect("added");
    assert_eq!(prompter.asked().len(), 1);
    let text = definition(&fixture);
    assert!(
        text.contains("[mcp-servers.docs]") && text.contains("method = \"npm\""),
        "{text}"
    );
}

#[tokio::test]
async fn not_named_rows() {
    let fixture = fixture();
    let before = definition(&fixture);
    let error = add_off_terminal(&fixture, mcp("context7", None, None))
        .await
        .expect_err("not a full name");
    assert_eq!(error.code(), ErrorCode::McpServerNotNamed);
    assert_eq!(error.exit_code(), 1);
    let object = error.to_error_object();
    assert_eq!(
        object.message,
        "\"context7\" is not a full MCP Registry name; 1 server matches"
    );
    let codes: Vec<IssueCode> = object.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::McpRegistryMatch]);
    assert_eq!(
        commands(&object),
        ["pandra add --mcp io.github.upstash/context7"]
    );
    assert!(!object.remediation[0].needs_user);
    assert_eq!(object.remediation[0].description, "add it");

    let error = add_off_terminal(&fixture, mcp("context7", Some("npm"), Some("docs")))
        .await
        .expect_err("not a full name");
    assert_eq!(
        commands(&error.to_error_object()),
        ["pandra add --mcp io.github.upstash/context7 --method npm --name docs"]
    );

    let error = add_off_terminal(&fixture, mcp("notes", None, None))
        .await
        .expect_err("not a full name");
    let object = error.to_error_object();
    assert_eq!(object.issues.len(), 10);
    assert_eq!(commands(&object), ["pandra search --mcp notes"]);
    assert_eq!(object.details.expect("details")["truncated"], true);

    // One server listed on a page that says more remain is not offered as the one to add.
    fixture.scenario.lock().expect("not poisoned").page_size = 1;
    let error = add_off_terminal(&fixture, mcp("notes", None, None))
        .await
        .expect_err("not a full name");
    let object = error.to_error_object();
    assert_eq!(object.issues.len(), 1);
    assert_eq!(commands(&object), ["pandra search --mcp notes"]);
    fixture.scenario.lock().expect("not poisoned").page_size = 0;

    // The add step uses the configuration file the command used.
    let file = fixture.project().join("other.toml");
    fs::write(&file, "").expect("write the configuration file");
    let error = add(
        &context(&fixture, None, Some(file.clone())),
        mcp("context7", None, None),
    )
    .await
    .expect_err("not a full name");
    let command = commands(&error.to_error_object()).remove(0);
    assert!(
        command.contains(&format!("--config-file {}", file.display())),
        "{command}"
    );
    assert_eq!(definition(&fixture), before);
}

#[tokio::test]
async fn a_name_the_registry_lacks_is_not_searched() {
    // A value with `/` is a name: missing, it fails with the search for its last part as the step.
    let fixture = fixture();
    let error = add_off_terminal(&fixture, mcp("upstash/context7", None, None))
        .await
        .expect_err("the registry lacks it");
    assert_eq!(error.code(), ErrorCode::McpRegistryEntryNotFound);
    assert_eq!(
        commands(&error.to_error_object()),
        ["pandra search --mcp context7"]
    );
    assert_eq!(searches(&fixture), Vec::<String>::new());

    // A last part too short to search gives no step.
    let error = add_off_terminal(&fixture, mcp("io.github.foo/ab", None, None))
        .await
        .expect_err("the registry lacks it");
    assert_eq!(error.code(), ErrorCode::McpRegistryEntryNotFound);
    assert_eq!(commands(&error.to_error_object()), Vec::<String>::new());

    // A name with a version the registry lacks gets no search step either.
    let error = add_off_terminal(&fixture, mcp("upstash/context7@9.9.9", None, None))
        .await
        .expect_err("the registry lacks it");
    assert_eq!(commands(&error.to_error_object()), Vec::<String>::new());
    assert_eq!(searches(&fixture), Vec::<String>::new());

    // A term with no match ends without asking, on a terminal too.
    let prompter = Arc::new(ScriptedPrompter::new(Vec::new(), Vec::new()));
    let error = add(
        &context(&fixture, Some(Arc::clone(&prompter)), None),
        mcp("nothingxyz", None, None),
    )
    .await
    .expect_err("no match");
    assert_eq!(error.code(), ErrorCode::McpRegistryEntryNotFound);
    assert_eq!(
        error.to_error_object().message,
        "No MCP Registry server name contains \"nothingxyz\"."
    );
    assert_eq!(prompter.asked().len(), 0);

    // Another table's missing pin keeps its own error, and nothing is searched.
    let fixture = self::fixture();
    fixture.define(&fixture.registry_server(
        "gone",
        "io.github.acme/notes-a",
        "version = \"9.9.9\"",
    ));
    let error = add_off_terminal(&fixture, mcp("io.github.acme/notes-b", None, None))
        .await
        .expect_err("the other table");
    assert_eq!(error.code(), ErrorCode::McpRegistryEntryNotFound);
    let message = error.to_error_object().message;
    assert!(message.contains("io.github.acme/notes-a"), "{message}");
    assert_eq!(searches(&fixture), Vec::<String>::new());
}

#[tokio::test]
async fn full_name_with_a_missing_version_does_not_search() {
    let fixture = fixture();
    let error = add_off_terminal(
        &fixture,
        mcp("io.github.github/github-mcp-server@9.9.9", None, None),
    )
    .await
    .expect_err("a missing version");
    assert_eq!(error.code(), ErrorCode::McpRegistryEntryNotFound);
    let message = error.to_error_object().message;
    assert!(
        message
            .contains("the MCP Registry does not serve io.github.github/github-mcp-server 9.9.9"),
        "{message}"
    );
    assert_eq!(searches(&fixture), Vec::<String>::new());
}

#[tokio::test]
async fn picker_cells_are_raw_and_issue_lines_aligned() {
    // The picker escapes its cells itself, so they arrive as the registry wrote them.
    let fixture = fixture();
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Cancelled], Vec::new()));
    let _ = add(
        &context(&fixture, Some(Arc::clone(&prompter)), None),
        mcp("quote", None, None),
    )
    .await;
    let rows = picker_rows(&prompter);
    let quoted = rows
        .iter()
        .find(|row| row[0] == "com.q/quote")
        .expect("the quoted row");
    assert_eq!(quoted[3], r#"Search "docs" in C:\repo"#);

    // The error's lines put each column at one offset.
    let error = add_off_terminal(&fixture, mcp("quote", None, None))
        .await
        .expect_err("two matches");
    let lines: Vec<String> = error
        .to_error_object()
        .issues
        .iter()
        .map(|issue| issue.message.clone())
        .collect();
    assert_eq!(
        lines,
        [
            format!(
                "{:26}  npm, remote  {}",
                "com.q/quote", r#"Search \"docs\" in C:\\repo"#
            ),
            "io.github.acme/quote-board  remote".to_owned(),
        ]
    );
}

#[tokio::test]
async fn a_chosen_server_the_registry_lacks_is_not_searched_again() {
    // The list names notes-a, and its versions are gone.
    let fixture = fixture();
    let registry = pandra_test_support::FakeRegistry::new(
        fixture.scenario.lock().expect("not poisoned").clone(),
    )
    .handler();
    let failing = pandra_test_support::PlainServer::start(move |request| {
        if request.path.contains("notes-a/versions") {
            pandra_test_support::HttpResponse::new(404)
        } else {
            registry(request)
        }
    });
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Selected(vec![0])],
        Vec::new(),
    ));
    let error = add(
        &context_on(&fixture, failing.url(""), Some(Arc::clone(&prompter)), None),
        mcp("notes-a", None, None),
    )
    .await
    .expect_err("the versions are gone");
    assert_eq!(error.code(), ErrorCode::McpRegistryEntryNotFound);
    assert_eq!(prompter.asked().len(), 1);
}

#[tokio::test]
async fn a_table_of_the_missing_name_keeps_its_error() {
    let fixture = fixture();
    fixture.define(&fixture.registry_server("gone", "io.github.acme/vanished", ""));
    let error = add_off_terminal(&fixture, mcp("io.github.acme/vanished", None, None))
        .await
        .expect_err("the registry lacks it");
    assert_eq!(error.code(), ErrorCode::McpRegistryEntryNotFound);
    assert_eq!(searches(&fixture), Vec::<String>::new());
}

#[tokio::test]
async fn a_declared_method_without_a_pin_is_the_previous_method() {
    let fixture = fixture();
    fixture.define(&fixture.registry_server(
        "context7",
        "io.github.upstash/context7",
        "method = \"remote\"",
    ));

    let document = add_off_terminal(
        &fixture,
        mcp("io.github.upstash/context7", Some("npm"), None),
    )
    .await
    .expect("updated");

    let added = document.mcp.as_ref().expect("the server's report");
    assert_eq!(
        (added.previous_method.as_deref(), added.method.as_deref()),
        (Some("remote"), Some("npm:@upstash/context7-mcp"))
    );
    let [update] = document.updated.as_slice() else {
        panic!("one table updated: {document:?}");
    };
    assert_eq!(
        (update.old_method.as_deref(), update.new_method.as_deref()),
        (Some("remote"), Some("npm:@upstash/context7-mcp"))
    );
}
