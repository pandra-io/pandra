//! `pandra add --mcp`, `remove --mcp`, and `lock --upgrade --mcp NAME` against the fake MCP
//! Registry.

use crate::common;

use std::fs;
use std::sync::{Arc, Mutex};

use common::{Fixture, notes_entry};
use pandra_fs::{CancelToken, NetworkMode};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    AddRequest, AddSource, Answer, ComponentSelector, Context, ContextOptions, Interaction,
    LockMode, McpAdd, McpInput, OpError, PromptError, Prompter, Question, RemoveComponentsRequest,
    add, derive_name, parse_mcp_input, remove,
};
use pandra_protocol::{
    AddDocument, CommandLine, ComponentKind, ErrorCode, IssueCode, McpMethodSource, McpUnsupported,
};
use pandra_test_support::{
    HttpResponse, MissingPackages, PlainServer, ScenarioEntry, github_server,
};

mod budget;

/// Answers every question with the second row and keeps what it was asked.
#[derive(Debug, Default)]
struct SecondRow(Mutex<Vec<Question>>);

impl Prompter for SecondRow {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        self.0.lock().expect("not poisoned").push(question.clone());
        Ok(Answer::Selected(vec![1]))
    }
}

fn github_entry(version: &str) -> ScenarioEntry {
    ScenarioEntry {
        name: "io.github.github/github-mcp-server".to_owned(),
        version: version.to_owned(),
        status: "active",
        is_latest: false,
        server: github_server(version),
    }
}

fn mcp(text: &str, method: Option<&str>, name: Option<&str>) -> AddRequest {
    AddRequest {
        source: AddSource::Mcp(McpAdd {
            input: parse_mcp_input(text).expect("a valid input"),
            method: method.map(str::to_owned),
            name: name.map(|name| name.parse().expect("a server name")),
        }),
        kind: ComponentKind::McpServer,
        skills: Vec::new(),
        exclude_skills: Vec::new(),
        no_hooks: false,
    }
}

async fn add_in(fixture: &Fixture, request: AddRequest) -> Result<AddDocument, OpError> {
    add(&fixture.context(NetworkMode::Online), request).await
}

fn definition(fixture: &Fixture) -> String {
    fs::read_to_string(fixture.project().join("pandra.toml")).expect("read pandra.toml")
}

/// The project with a table of the GitHub server in the fake registry, never pinned.
fn seeded(fixture: &Fixture) {
    fixture.define(&fixture.registry_server("github", "io.github.github/github-mcp-server", ""));
}

fn terminal(fixture: &Fixture, prompter: Arc<SecondRow>) -> Context {
    ContextBuilder::new(fixture.project())
        .vars(fixture.env())
        .options(ContextOptions {
            interaction: Interaction::Terminal,
            ..ContextOptions::default()
        })
        .build()
        .expect("a context")
        .with_prompter(prompter)
}

#[tokio::test]
async fn adds_the_github_entry_choosing_the_only_method() {
    let fixture = Fixture::new();
    fixture.serve_registry(vec![github_entry("1.2.0"), github_entry("1.4.0")]);
    seeded(&fixture);
    let document = add_in(
        &fixture,
        mcp("io.github.github/github-mcp-server", None, None),
    )
    .await
    .expect("added");
    let text = definition(&fixture);
    assert!(
        text.contains("registry = \"io.github.github/github-mcp-server\"")
            && text.contains("version = \"1.4.0\"")
            && text.contains("method = \"remote\""),
        "{text}"
    );
    let lockfile = fixture.lockfile();
    assert!(
        lockfile.contains("method = \"remote:https://api.githubcopilot.com/mcp/\""),
        "{lockfile}"
    );
    let added = document.mcp.expect("the MCP section");
    assert_eq!(
        added.method.as_deref(),
        Some("remote:https://api.githubcopilot.com/mcp/")
    );
    assert_eq!(added.method_source, Some(McpMethodSource::Only));
    assert_eq!(
        added.unsupported,
        [McpUnsupported {
            method: "oci:ghcr.io/github/github-mcp-server".to_owned(),
            reasons: vec!["a secret input in an environment variable of an oci package".to_owned()],
        }]
    );
    // The hand-written table is updated in place with the version it pins.
    assert_eq!(document.updated.len(), 1);
    assert_eq!(document.updated[0].name.as_deref(), Some("github"));
    assert_eq!(document.warnings, []);

    let deprecated = Fixture::new();
    deprecated.serve_registry(vec![ScenarioEntry {
        status: "deprecated",
        ..github_entry("1.4.0")
    }]);
    seeded(&deprecated);
    let document = add_in(
        &deprecated,
        mcp("io.github.github/github-mcp-server", None, None),
    )
    .await
    .expect("a deprecated version is added");
    let codes: Vec<IssueCode> = document.warnings.iter().map(|w| w.code).collect();
    assert_eq!(codes, [IssueCode::McpRegistryVersionDeprecated]);
}

#[tokio::test]
async fn method_choice_rows() {
    let fixture = Fixture::new();
    fixture.serve_registry(vec![notes_entry(
        "1.0.0",
        "active",
        &["https://a/mcp", "https://b/mcp"],
    )]);
    let seed = || fixture.define(&fixture.registry_server("notes", "io.github.acme/notes", ""));
    seed();
    let error = add_in(&fixture, mcp("io.github.acme/notes", None, None))
        .await
        .expect_err("several methods without a terminal");
    assert_eq!(error.code(), ErrorCode::McpMethodRequired);
    let message = error.to_error_object().message;
    assert!(
        message.contains("remote:https://a/mcp") && message.contains("remote:https://b/mcp"),
        "{message}"
    );

    let error = add_in(&fixture, mcp("io.github.acme/notes", Some("remote"), None))
        .await
        .expect_err("an ambiguous short form");
    assert_eq!(error.code(), ErrorCode::UsageError);
    let message = error.to_error_object().message;
    assert!(
        message.contains("remote:https://a/mcp") && message.contains("remote:https://b/mcp"),
        "the usage error lists the full ids: {message}"
    );

    let prompter = Arc::new(SecondRow::default());
    let document = add(
        &terminal(&fixture, Arc::clone(&prompter)),
        mcp("io.github.acme/notes", None, None),
    )
    .await
    .expect("chosen on a terminal");
    assert_eq!(
        document.mcp.expect("the MCP section").method_source,
        Some(McpMethodSource::Terminal)
    );
    assert!(
        definition(&fixture).contains("method = \"remote:https://b/mcp\""),
        "{}",
        definition(&fixture)
    );
    assert_eq!(prompter.0.lock().expect("not poisoned").len(), 1);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one table re-added at each version, then a name taken"
)]
async fn re_adding_updates_in_place_and_name_collisions_fail() {
    let fixture = Fixture::new();
    fixture.serve_registry(vec![
        notes_entry("1.2.0", "active", &["https://a/mcp"]),
        notes_entry("1.4.0", "active", &["https://a/mcp", "https://b/mcp"]),
    ]);
    fixture.define(&fixture.registry_server("notes", "io.github.acme/notes", ""));
    // A hand-written table without a lock entry is updated in place, not added.
    let document = add_in(&fixture, mcp("io.github.acme/notes@1.2.0", None, None))
        .await
        .expect("added at 1.2.0");
    assert_eq!(document.added, [], "{document:?}");
    let updated: Vec<(Option<&str>, Option<&str>)> = document
        .updated
        .iter()
        .map(|update| (update.old_version.as_deref(), update.new_version.as_deref()))
        .collect();
    assert_eq!(updated, [(None, Some("1.2.0"))]);
    assert!(definition(&fixture).contains("version = \"1.2.0\""));

    // 1.4.0 also offers b; without --method the locked a stays.
    let document = add_in(&fixture, mcp("io.github.acme/notes@1.4.0", None, None))
        .await
        .expect("updated to 1.4.0");
    assert_eq!(document.updated.len(), 1, "{document:?}");
    let update = &document.updated[0];
    assert_eq!(
        (
            update.old_version.as_deref(),
            update.new_version.as_deref(),
            update.old_ref.as_deref(),
            update.new_ref.as_deref(),
            update.old_method.as_deref(),
            update.new_method.as_deref(),
            document
                .mcp
                .as_ref()
                .and_then(|mcp| mcp.previous_method.as_deref())
        ),
        (Some("1.2.0"), Some("1.4.0"), None, None, None, None, None),
        "the pinned method was kept"
    );
    assert_eq!(
        document.mcp.as_ref().and_then(|mcp| mcp.method_source),
        Some(McpMethodSource::Project),
        "the kept method is one of two supported ones"
    );
    assert!(fixture.lockfile().contains("version = \"1.4.0\""));
    assert!(
        fixture
            .lockfile()
            .contains("method = \"remote:https://a/mcp\"")
    );
    assert!(
        definition(&fixture).contains("method = \"remote:https://a/mcp\""),
        "a short form that now names two methods gives way to the kept id: {}",
        definition(&fixture)
    );

    let document = add_in(&fixture, mcp("io.github.acme/notes@1.4.0", None, None))
        .await
        .expect("unchanged");
    assert_eq!(document.unchanged.len(), 1, "{document:?}");
    assert_eq!(
        (
            document.lockfile.added.len(),
            document.lockfile.repinned.len()
        ),
        (0, 0),
        "the lockfile already pins it: {:?}",
        document.lockfile
    );
    let missing = add_in(&fixture, mcp("io.github.acme/notes@9.9.9", None, None))
        .await
        .expect_err("not served");
    assert_eq!(missing.code(), ErrorCode::McpRegistryEntryNotFound);
    assert!(
        missing.to_error_object().remediation.is_empty(),
        "a lock cannot fix a version add was given: {missing:?}"
    );
    let before = definition(&fixture);
    let document = add_in(
        &fixture,
        mcp(
            "io.github.acme/notes@1.4.0",
            Some("remote:https://b/mcp"),
            None,
        ),
    )
    .await
    .expect("another method");
    assert_eq!(
        document.mcp.and_then(|mcp| mcp.method_source),
        Some(McpMethodSource::Flag)
    );
    assert!(
        fixture
            .lockfile()
            .contains("method = \"remote:https://b/mcp\"")
    );
    assert_ne!(definition(&fixture), before);

    let taken = add_in(
        &fixture,
        mcp("oci:ghcr.io/acme/notes-mcp-server:1.0.0", None, None),
    )
    .await
    .expect_err("the derived name is taken");
    assert_eq!(taken.code(), ErrorCode::McpNameTaken);
    add_in(
        &fixture,
        mcp(
            "oci:ghcr.io/acme/notes-mcp-server:1.0.0",
            None,
            Some("notes-image"),
        ),
    )
    .await
    .expect("added under another name");
    assert!(definition(&fixture).contains("[mcp-servers.notes-image]"));
}

#[test]
fn oci_input_needs_a_tag_or_digest() {
    let error = parse_mcp_input("oci:ghcr.io/acme/x").expect_err("no tag");
    assert_eq!(error.code(), ErrorCode::UsageError);
    assert_eq!(
        error.to_error_object().message,
        "oci:ghcr.io/acme/x needs a tag or digest, for example oci:ghcr.io/acme/x:1.2.0"
    );
    assert_eq!(
        parse_mcp_input("oci:ghcr.io/acme/x:1.0.0").expect("a tag"),
        McpInput::Oci {
            image: "ghcr.io/acme/x".to_owned(),
            version: "1.0.0".to_owned()
        }
    );
    let digest = format!("sha256:{}", "a".repeat(64));
    assert_eq!(
        parse_mcp_input(&format!("oci:ghcr.io/acme/x@{digest}")).expect("a digest"),
        McpInput::Oci {
            image: "ghcr.io/acme/x".to_owned(),
            version: digest
        }
    );
    assert_eq!(
        parse_mcp_input("oci:localhost:5000/x").map_err(|e| e.code()),
        Err(ErrorCode::UsageError),
        "a registry port is not a tag"
    );
}

/// `config mcp set --package` shares the parser, so a name that ends in `.mcpb` stays a package.
#[test]
fn a_package_name_ending_in_mcpb_stays_a_package() {
    // (input, what it parses to)
    let cases = [
        (
            "npm:notes.mcpb",
            McpInput::Npm {
                name: "notes.mcpb".to_owned(),
                version: None,
            },
        ),
        (
            "pypi:notes.MCPB",
            McpInput::Pypi {
                name: "notes.MCPB".to_owned(),
                version: None,
            },
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(parse_mcp_input(input).expect(input), expected, "{input}");
    }
}

/// An unpinned package needs its newest version, which an offline add cannot look up.
#[tokio::test]
async fn an_unpinned_package_is_refused_offline() {
    let fixture = Fixture::new();
    fixture.define("");
    let before = definition(&fixture);

    let error = add(
        &fixture.context(NetworkMode::Offline),
        mcp("pypi:mcp-server-git", None, None),
    )
    .await
    .expect_err("no lookup offline")
    .to_error_object();

    assert_eq!(error.code, ErrorCode::OfflineUnavailable);
    assert_eq!(
        error.message,
        "pypi:mcp-server-git: needs a version lookup, and --offline forbids it"
    );
    assert_eq!(
        error.remediation,
        [],
        "only a missing package gets the version step"
    );
    assert_eq!(definition(&fixture), before);
}

/// An unpinned package's newest version is looked up in its own registry. The proxy cancels the
/// add at the tunnel it is asked for, so no request leaves the machine.
#[tokio::test]
async fn an_unpinned_package_is_looked_up_in_its_registry() {
    for (input, tunnel) in [
        ("npm:@acme/time-server", "registry.npmjs.org:443"),
        ("pypi:mcp-server-git", "pypi.org:443"),
    ] {
        let fixture = Fixture::new();
        fixture.define("");
        let cancel = CancelToken::new();
        let proxy = PlainServer::start({
            let cancel = cancel.clone();
            move |_| {
                cancel.cancel();
                HttpResponse::new(502)
            }
        });
        let mut env = fixture.env();
        env.push(("HTTPS_PROXY", proxy.url("").into()));
        let cx = fixture
            .context_with(NetworkMode::Online, env)
            .with_cancel(cancel);

        let error = add(&cx, mcp(input, None, None))
            .await
            .expect_err("cancelled at the tunnel");

        assert_eq!(error.code(), ErrorCode::Interrupted, "{input}");
        let requests: Vec<(String, String)> = proxy
            .requests()
            .into_iter()
            .map(|request| (request.method, request.path))
            .collect();
        assert_eq!(
            requests,
            [("CONNECT".to_owned(), tunnel.to_owned())],
            "{input}"
        );
    }
}

/// A package the public registry lacks, as one a private registry holds is, gets the step that
/// gives its version, which needs no lookup, with `--name` and the file `--config-file` chose kept;
/// nothing is written.
#[tokio::test]
async fn a_package_another_registry_holds_gives_the_version_step() {
    let registries = MissingPackages::start();
    for (input, name, message, step) in [
        (
            "npm:@acme/notes-mcp",
            Some("notes"),
            "npm:@acme/notes-mcp: the package does not exist on registry.npmjs.org",
            [
                "add",
                "--mcp",
                "npm:@acme/notes-mcp@VERSION",
                "--name",
                "notes",
            ]
            .as_slice(),
        ),
        (
            "pypi:acme-notes-mcp",
            None,
            "pypi:acme-notes-mcp: the package does not exist on pypi.org",
            ["add", "--mcp", "pypi:acme-notes-mcp@VERSION"].as_slice(),
        ),
    ] {
        let fixture = Fixture::new();
        fixture.define("");
        let before = definition(&fixture);
        let config = fixture.root.path().join("chosen.toml");
        fs::write(&config, "").expect("write the configuration");
        let mut env = fixture.env();
        env.retain(|(var, _)| *var != "SSL_CERT_FILE");
        env.extend(registries.vars());
        let cx = ContextBuilder::new(fixture.project())
            .vars(env)
            .options(ContextOptions {
                network: NetworkMode::Online,
                config_file: Some(config.clone()),
                ..ContextOptions::default()
            })
            .build()
            .expect("a context");

        let error = add(&cx, mcp(input, None, name))
            .await
            .expect_err("no such package");

        let file = config.to_str().expect("UTF-8");
        let command = CommandLine::new(
            ["pandra", "--config-file", file]
                .iter()
                .chain(step)
                .copied(),
        );
        let object = error.to_error_object();
        assert_eq!(
            (object.code, object.message.as_str()),
            (ErrorCode::SourceInvalid, message),
            "{input}"
        );
        assert!(error.offers(&command), "{input}: {:?}", object.remediation);
        assert_eq!(
            object
                .remediation
                .iter()
                .map(|step| (step.needs_user, step.description.as_str()))
                .collect::<Vec<_>>(),
            [(
                false,
                "give the exact version of a package from another registry"
            )],
            "{input}"
        );
        assert_eq!(definition(&fixture), before, "{input}");
    }
}

/// A name npm cannot hold is refused as such, without the version step, which could not fix it.
#[tokio::test]
async fn an_invalid_npm_name_gets_no_version_step() {
    let registries = MissingPackages::start();
    let fixture = Fixture::new();
    fixture.define("");
    let mut env = fixture.env();
    env.retain(|(var, _)| *var != "SSL_CERT_FILE");
    env.extend(registries.vars());
    let cx = fixture.context_with(NetworkMode::Online, env);

    let error = add(&cx, mcp("npm:.", None, Some("notes")))
        .await
        .expect_err("not a name")
        .to_error_object();

    assert_eq!(
        (error.code, error.message.as_str(), error.remediation),
        (
            ErrorCode::UsageError,
            "npm:.: not an npm package name",
            vec![]
        )
    );
    assert_eq!(registries.tunnels(), Vec::<String>::new(), "no lookup");
}

/// A package form says the command line it runs.
#[tokio::test]
async fn a_package_form_names_what_it_runs() {
    let fixture = Fixture::new();
    fixture.define("");

    let document = add(
        &fixture.context(NetworkMode::Offline),
        mcp("npm:@acme/time-server@1.2.3", None, None),
    )
    .await
    .expect("added offline");

    let mcp = document.mcp.expect("the server");
    assert_eq!(mcp.runs.as_deref(), Some("npx -y @acme/time-server@1.2.3"));
}

#[tokio::test]
async fn derived_name_rows() {
    for (input, name) in [
        ("io.github.github/github-mcp-server", Some("github")),
        ("npm:@modelcontextprotocol/server-time", Some("time")),
        ("pypi:mcp-server-git", Some("git")),
        ("https://mcp.example.com/notes", Some("notes")),
        ("https://mcp.slack.com/mcp", None),
        ("https://mcp.example.com/", None),
        ("npm:MCP", None),
        ("npm:notes-mcp-helper", Some("notes-mcp-helper")),
    ] {
        let input = parse_mcp_input(input).expect("a valid input");
        assert_eq!(
            derive_name(&input)
                .as_ref()
                .map(ToString::to_string)
                .as_deref(),
            name,
            "{input:?}"
        );
    }
    let fixture = Fixture::new();
    fixture.define("");
    let error = add_in(&fixture, mcp("https://mcp.slack.com/mcp", None, None))
        .await
        .expect_err("no name");
    assert_eq!(error.code(), ErrorCode::UsageError);
    assert_eq!(
        error.to_error_object().message,
        "no table name can be derived; give one with --name"
    );
}

#[tokio::test]
async fn remove_and_upgrade_select_servers() {
    let fixture = Fixture::new();
    fixture.serve_registry(vec![notes_entry("1.0.0", "active", &[])]);
    fixture.define(&fixture.registry_server("notes", "io.github.acme/notes", ""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    fixture.serve_registry(vec![
        notes_entry("1.0.0", "active", &[]),
        notes_entry("1.1.0", "active", &[]),
    ]);
    fixture
        .lock(LockMode::Upgrade(Some(ComponentSelector::McpServer(
            "notes".to_owned(),
        ))))
        .await
        .expect("upgraded");
    assert!(fixture.lockfile().contains("version = \"1.1.0\""));

    let cx = fixture.context(NetworkMode::Online);
    let unknown = remove(
        &cx,
        RemoveComponentsRequest {
            selector: Some(ComponentSelector::McpServer("nope".to_owned())),
        },
    )
    .await
    .expect_err("an unknown server");
    assert_eq!(unknown.code(), ErrorCode::ComponentNotFound);
    assert!(
        unknown.to_error_object().message.contains("notes"),
        "{unknown}"
    );
    remove(
        &cx,
        RemoveComponentsRequest {
            selector: Some(ComponentSelector::McpServer("notes".to_owned())),
        },
    )
    .await
    .expect("removed");
    assert!(!definition(&fixture).contains("mcp-servers"));
    assert!(!fixture.lockfile().contains("[[mcp-server]]"));
}

#[tokio::test]
async fn a_declared_version_s_first_pin_is_a_field_of_the_update() {
    let fixture = Fixture::new();
    fixture.serve_registry(vec![notes_entry("1.2.0", "active", &["https://a/mcp"])]);
    fixture.define(&fixture.registry_server(
        "notes",
        "io.github.acme/notes",
        "version = \"1.2.0\"",
    ));

    let document = add_in(&fixture, mcp("io.github.acme/notes@1.2.0", None, None))
        .await
        .expect("pinned");

    let [update] = document.updated.as_slice() else {
        panic!("one table updated: {document:?}");
    };
    assert_eq!(
        (update.old_version.as_deref(), update.new_version.as_deref()),
        (None, Some("1.2.0"))
    );
}

#[tokio::test]
async fn a_package_s_update_names_the_version_its_table_had() {
    let fixture = Fixture::new();
    fixture.define("");
    let offline = fixture.context(NetworkMode::Offline);
    add(&offline, mcp("npm:@acme/time-server@1.2.3", None, None))
        .await
        .expect("added offline");

    let document = add(&offline, mcp("npm:@acme/time-server@1.2.4", None, None))
        .await
        .expect("updated offline");

    let [update] = document.updated.as_slice() else {
        panic!("one table updated: {document:?}");
    };
    assert_eq!(
        (update.old_version.as_deref(), update.new_version.as_deref()),
        (Some("1.2.3"), Some("1.2.4"))
    );
}

/// A row of the steps for an entry's MCP Bundle: its name, the package's identifier, its
/// `fileSha256`, `--name`, and each step's command, `needs_user`, and description.
/// A version of the notes server whose one package is an MCP Bundle, beside `remotes`.
fn bundle_entry(version: &str, remotes: &[&str]) -> ScenarioEntry {
    let mut entry = notes_entry(version, "active", remotes);
    entry.server["packages"] = serde_json::json!([{
        "registryType": "mcpb",
        "identifier": "https://example.com/notes.mcpb",
        "transport": {"type": "stdio"},
    }]);
    entry
}

/// (case, the table the project holds, the remotes beside the bundle, `--method`, the code, the
/// convert step, its `needs_user`)
type SelectorRow = (
    &'static str,
    Option<&'static str>,
    &'static [&'static str],
    Option<&'static str>,
    ErrorCode,
    &'static str,
    bool,
);

#[tokio::test]
async fn a_selector_for_a_bundle_only_entry_gives_the_steps_that_convert_it() {
    // Each row names the table of the server the project holds and locks, if any.
    let cases: [SelectorRow; 4] = [
        (
            "--method naming no method of a new server",
            None,
            &[],
            Some("npm:notes"),
            ErrorCode::UsageError,
            "pandra add --mcp ./notes.mcpb --name notes",
            false,
        ),
        (
            "--method naming a remote listed twice",
            None,
            &["https://a/mcp", "https://a/mcp"],
            Some("remote:https://a/mcp"),
            ErrorCode::UsageError,
            "pandra add --mcp ./notes.mcpb --name notes",
            false,
        ),
        (
            "the locked method of a re-add",
            Some("notes"),
            &[],
            None,
            ErrorCode::McpMethodGone,
            "pandra add --mcp ./notes.mcpb --name OTHER",
            true,
        ),
        (
            "--method on a re-add",
            Some("notes"),
            &[],
            Some("remote:https://a/mcp"),
            ErrorCode::UsageError,
            "pandra add --mcp ./notes.mcpb --name OTHER",
            true,
        ),
    ];
    for (case, table, remotes, method, code, convert, needs_user) in cases {
        let fixture = Fixture::new();
        fixture.serve_registry(vec![notes_entry("1.0.0", "active", &["https://a/mcp"])]);
        fixture.define(&table.map_or_else(String::new, |name| {
            fixture.registry_server(name, "io.github.acme/notes", "")
        }));
        fixture.lock(LockMode::Sync).await.expect("locked");
        fixture.serve_registry(vec![
            notes_entry("1.0.0", "active", &["https://a/mcp"]),
            bundle_entry("2.0.0", remotes),
        ]);

        let cx = fixture.default_registry_context(NetworkMode::Online);
        let error = add(&cx, mcp("io.github.acme/notes@2.0.0", method, None))
            .await
            .expect_err(case);

        let object = error.to_error_object();
        assert_eq!(object.code, code, "{case}");
        let last = object.remediation.last().expect("a step");
        assert_eq!(
            (last.command.as_deref(), last.needs_user),
            (Some(convert), needs_user),
            "{case}: {object:?}"
        );
    }
}

type BundleStepsRow = (
    &'static str,
    &'static str,
    Option<String>,
    Option<&'static str>,
    Option<&'static str>,
    Vec<(&'static str, bool, String)>,
);

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
async fn an_entry_whose_only_package_is_a_bundle_gives_the_steps_that_convert_it() {
    let url = "https://github.com/acme/notes/releases/download/v1.0.0/notes-1.0.0.mcpb";
    let digest = "a".repeat(64);
    let cases: Vec<BundleStepsRow> = vec![
        (
            "a plain file name, a digest, and --name",
            url,
            Some(digest.clone()),
            Some("mynotes"),
            None,
            vec![
                (
                    "curl -fL --globoff -o notes-1.0.0.mcpb https://github.com/acme/notes/releases/download/v1.0.0/notes-1.0.0.mcpb",
                    false,
                    "download the server's MCP Bundle".to_owned(),
                ),
                (
                    "shasum -a 256 notes-1.0.0.mcpb",
                    false,
                    format!("check that the SHA-256 it prints is the registry's, {digest}"),
                ),
                (
                    "pandra add --mcp ./notes-1.0.0.mcpb --name mynotes",
                    false,
                    "convert it".to_owned(),
                ),
            ],
        ),
        (
            "a URL whose last segment is no file name, without a digest",
            "https://example.com/download?file=notes.mcpb",
            None,
            None,
            None,
            vec![
                (
                    "curl -fL --globoff -o FILE.mcpb 'https://example.com/download?file=notes.mcpb'",
                    true,
                    "download the server's MCP Bundle".to_owned(),
                ),
                (
                    "pandra add --mcp ./FILE.mcpb --name notes",
                    true,
                    "convert it".to_owned(),
                ),
            ],
        ),
        (
            "an encoded file name and a digest with a control character",
            "https://example.com/notes%20v1.mcpb",
            Some("\u{1b}[2J".to_owned()),
            None,
            None,
            vec![
                (
                    "curl -fL --globoff -o FILE.mcpb https://example.com/notes%20v1.mcpb",
                    true,
                    "download the server's MCP Bundle".to_owned(),
                ),
                (
                    "shasum -a 256 FILE.mcpb",
                    true,
                    "check that the SHA-256 it prints is the registry's, \\u{1b}[2J".to_owned(),
                ),
                (
                    "pandra add --mcp ./FILE.mcpb --name notes",
                    true,
                    "convert it".to_owned(),
                ),
            ],
        ),
        (
            "a file name that starts with a dash",
            "https://example.com/-v.mcpb",
            None,
            None,
            None,
            vec![
                (
                    "curl -fL --globoff -o FILE.mcpb https://example.com/-v.mcpb",
                    true,
                    "download the server's MCP Bundle".to_owned(),
                ),
                (
                    "pandra add --mcp ./FILE.mcpb --name notes",
                    true,
                    "convert it".to_owned(),
                ),
            ],
        ),
        (
            "an identifier that is not an https URL",
            "http://example.com/notes.mcpb",
            Some(digest.clone()),
            None,
            None,
            Vec::new(),
        ),
        (
            "a URL with no path, whose host ends in .mcpb",
            "https://downloads.mcpb?asset=latest",
            None,
            None,
            None,
            vec![
                (
                    "curl -fL --globoff -o FILE.mcpb 'https://downloads.mcpb?asset=latest'",
                    true,
                    "download the server's MCP Bundle".to_owned(),
                ),
                (
                    "pandra add --mcp ./FILE.mcpb --name notes",
                    true,
                    "convert it".to_owned(),
                ),
            ],
        ),
        (
            "a file name that a file in the directory has",
            url,
            None,
            None,
            Some("notes-1.0.0.mcpb"),
            vec![
                (
                    "curl -fL --globoff -o FILE.mcpb https://github.com/acme/notes/releases/download/v1.0.0/notes-1.0.0.mcpb",
                    true,
                    "download the server's MCP Bundle".to_owned(),
                ),
                (
                    "pandra add --mcp ./FILE.mcpb --name notes",
                    true,
                    "convert it".to_owned(),
                ),
            ],
        ),
    ];
    for (case, identifier, sha, name, existing, want) in cases {
        let fixture = Fixture::new();
        if let Some(existing) = existing {
            fs::write(fixture.project().join(existing), "kept\n").expect("write the file");
        }
        let mut package = serde_json::json!({
            "registryType": "mcpb",
            "identifier": identifier,
            "transport": {"type": "stdio"},
        });
        if let Some(sha) = sha {
            package["fileSha256"] = serde_json::json!(sha);
        }
        fixture.serve_registry(vec![ScenarioEntry {
            server: serde_json::json!({
                "name": "io.github.acme/notes",
                "version": "1.0.0",
                "packages": [package],
            }),
            ..notes_entry("1.0.0", "active", &[])
        }]);
        fixture.define("");

        let cx = fixture.default_registry_context(NetworkMode::Online);
        let error = add(&cx, mcp("io.github.acme/notes", None, name))
            .await
            .expect_err(case);

        assert_eq!(error.code(), ErrorCode::McpNoSupportedMethod, "{case}");
        let got: Vec<(Option<String>, bool, String)> = error
            .to_error_object()
            .remediation
            .into_iter()
            .map(|step| (step.command, step.needs_user, step.description))
            .collect();
        let want: Vec<(Option<String>, bool, String)> = want
            .into_iter()
            .map(|(command, needs_user, description)| {
                (Some(command.to_owned()), needs_user, description)
            })
            .collect();
        assert_eq!(got, want, "{case}");
    }
}
