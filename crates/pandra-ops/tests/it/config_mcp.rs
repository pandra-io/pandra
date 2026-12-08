//! `pandra config mcp set`, `use`, `list`, and `remove` through the public operations: what they write
//! into `config.toml`, what they check first, and when they ask.

use crate::common::config::{ConfigFixture, start_single_server_registry};
use crate::scripted_prompter;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_config::HeaderTemplate;
use pandra_config::{AllowedDestination, AllowedInput, AllowedServer, ValueSpec, parse_text};
use pandra_mcp::PackageKind;
use pandra_ops::{
    Confirmations, Context, ContextOptions, Force, Interaction, McpSetRequest, McpUseRequest,
    OpError, Prompter, ReplacementRequest, ServerChangeRequest, UnsetRequest, config_mcp_ls,
    config_mcp_rm, config_mcp_set, config_mcp_use, config_unset,
};
use pandra_package::MethodId;
use pandra_protocol::{ErrorCode, IssueCode, McpKindDocument, SecretName};
use pandra_test_support::PlainServer;
use scripted_prompter::ScriptedPrompter;

mod not_found;
mod unuse;

/// The agent's servers: a remote `slack` with a secret `token` and a plain `tenant`, and a remote
/// `github` whose whole `Authorization` header is the secret `auth`.
const SERVERS: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"
headers.X-Tenant = "{tenant}"

[mcp-servers.slack.inputs.token]
secret = true
required = true
description = "Slack bot token"

[mcp-servers.slack.inputs.tenant]
required = true

[mcp-servers.github]
url = "https://api.githubcopilot.com/mcp/"
headers.Authorization = "{auth}"

[mcp-servers.github.inputs.auth]
secret = true
required = true
"#;

/// The secrets the configuration starts with.
const SECRETS: &str =
    "[secrets.slack-token]\nenv = \"SLACK_TOKEN\"\n\n[secrets.gh]\nenv = \"GH_TOKEN\"\n";

/// A project `reviewer` with [`SERVERS`], stored as `notifier`, and a configuration holding
/// [`SECRETS`].
struct Fixture {
    base: ConfigFixture,
    registry: PlainServer,
}

impl Fixture {
    async fn new() -> Self {
        let (_, registry) = start_single_server_registry(serde_json::json!({
            "$schema": "https://static.modelcontextprotocol.io/schemas/2025-10-17/server.schema.json",
            "name": "io.example/regional",
            "description": "Regional",
            "version": "1.0.0",
            "remotes": [{
                "type": "streamable-http",
                "url": "https://regional.example/mcp",
                "headers": [{"name": "X-Region", "value": "eu"}]
            }]
        }));
        let fixture = Self {
            base: ConfigFixture::new("reviewer"),
            registry,
        };
        let cx = fixture.cx(Interaction::NonInteractive, Confirmations::Ask, None);
        // A registry entry whose `X-Region` header the author fixes.
        let tables = format!(
            "{SERVERS}\n[mcp-servers.regional]\nregistry = \"io.example/regional\"\nregistry-url = \"{}\"\n",
            fixture.registry.url("")
        );
        fixture.base.init_project(&cx, &tables).await;
        fixture.base.build_store(&cx, "notifier").await;
        fixture.base.write_config(SECRETS);
        fixture
    }

    fn project(&self) -> PathBuf {
        self.base.project()
    }

    fn file(&self) -> PathBuf {
        self.base.file()
    }

    fn text(&self) -> String {
        self.base.text()
    }

    fn cx_in(
        &self,
        current_dir: &Path,
        interaction: Interaction,
        confirmations: Confirmations,
        prompter: Option<Arc<ScriptedPrompter>>,
    ) -> Context {
        let prompter = prompter.map(|p| -> Arc<dyn Prompter> { p });
        self.base.cx_in(
            current_dir,
            ContextOptions {
                interaction,
                confirmations,
                ..ContextOptions::default()
            },
            &[],
            prompter,
        )
    }

    fn cx(
        &self,
        interaction: Interaction,
        confirmations: Confirmations,
        prompter: Option<Arc<ScriptedPrompter>>,
    ) -> Context {
        self.cx_in(&self.project(), interaction, confirmations, prompter)
    }

    /// A context that answers `Allow it?` with `--yes`.
    fn yes(&self) -> Context {
        self.cx(Interaction::NonInteractive, Confirmations::AssumeYes, None)
    }

    /// The canonical project directory, the identity of `./reviewer`.
    fn project_identity(&self) -> String {
        self.base.project_identity()
    }

    fn parsed(&self) -> pandra_config::Configuration {
        parse_text(&self.file(), &self.text(), &self.base.home()).expect("the configuration reads")
    }
}

fn secret(name: &str) -> SecretName {
    SecretName::try_new(name).expect("a secret name")
}

/// `config mcp set NAME --agent AGENT --server SERVER` with nothing else.
fn set(name: &str, agent: &str, server: &str) -> McpSetRequest {
    McpSetRequest {
        name: name.to_owned(),
        agent: agent.to_owned(),
        server: server.to_owned(),
        secrets: Vec::new(),
        formats: Vec::new(),
        values: Vec::new(),
        change: None,
    }
}

/// The spec's first command, on the stored `notifier`.
fn slack_work() -> McpSetRequest {
    McpSetRequest {
        secrets: vec![("token".to_owned(), secret("slack-token"))],
        values: vec![("tenant".to_owned(), "T0123".to_owned())],
        ..set("slack-work", "notifier", "slack")
    }
}

fn code(result: Result<impl std::fmt::Debug, OpError>) -> ErrorCode {
    result.expect_err("refused").code()
}

#[tokio::test]
async fn set_writes_configuration_assignment_and_record() {
    let f = Fixture::new().await;

    let document = config_mcp_set(&f.yes(), slack_work()).await.expect("set");

    let config = f.parsed();
    let inputs: Vec<(&str, &ValueSpec)> = config.mcp["slack-work"]
        .value
        .inputs
        .iter()
        .map(|(name, spec)| (name.as_str(), &spec.value))
        .collect();
    assert_eq!(
        inputs,
        [
            ("tenant", &ValueSpec::Literal("T0123".to_owned())),
            (
                "token",
                &ValueSpec::Secret {
                    name: secret("slack-token"),
                    format: None
                }
            ),
        ]
    );
    assert_eq!(
        config.agents["notifier"].value.mcp["slack"].value,
        "slack-work"
    );
    assert_eq!(
        config.allowed_servers["notifier"]["slack"].value,
        AllowedServer {
            inputs: [
                ("tenant".to_owned(), AllowedInput::Value("T0123".to_owned())),
                (
                    "token".to_owned(),
                    AllowedInput::Secret {
                        name: secret("slack-token"),
                        format: None
                    }
                ),
            ]
            .into(),
            destination: AllowedDestination::Url("https://mcp.slack.com/mcp".to_owned()),
        }
    );
    assert!(document.allowed);
    assert_eq!(document.agent, "notifier");
    assert_eq!(document.affected, Vec::<String>::new());
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
async fn set_validates_inputs_and_flags() {
    let f = Fixture::new().await;
    let cx = f.yes();
    let rows: Vec<(&str, McpSetRequest, ErrorCode, Vec<IssueCode>)> = vec![
        (
            "a literal for the secret token",
            McpSetRequest {
                values: vec![
                    ("token".to_owned(), "x".to_owned()),
                    ("tenant".to_owned(), "T".to_owned()),
                ],
                ..set("a", "notifier", "slack")
            },
            ErrorCode::UsageError,
            vec![IssueCode::InputInvalid],
        ),
        (
            "a logical secret for the plain tenant",
            McpSetRequest {
                secrets: vec![
                    ("token".to_owned(), secret("slack-token")),
                    ("tenant".to_owned(), secret("slack-token")),
                ],
                ..set("a", "notifier", "slack")
            },
            ErrorCode::UsageError,
            vec![IssueCode::InputNotSecret],
        ),
        (
            "an undeclared input",
            McpSetRequest {
                values: vec![("nope".to_owned(), "1".to_owned())],
                ..slack_work()
            },
            ErrorCode::InputUnknown,
            Vec::new(),
        ),
        (
            "a required input without a value",
            McpSetRequest {
                secrets: vec![("token".to_owned(), secret("slack-token"))],
                ..set("a", "notifier", "slack")
            },
            ErrorCode::InputUnknown,
            Vec::new(),
        ),
        (
            "a format without its secret",
            McpSetRequest {
                formats: vec![(
                    "auth".to_owned(),
                    HeaderTemplate::try_new("Bearer {}").expect("a template"),
                )],
                ..set("a", "notifier", "github")
            },
            ErrorCode::UsageError,
            Vec::new(),
        ),
        (
            "a format for an input that goes to an environment variable",
            McpSetRequest {
                change: Some(ServerChangeRequest::Replace(ReplacementRequest::Command {
                    program: "/x/server".to_owned(),
                    env: vec![("API_TOKEN".to_owned(), "{auth}".to_owned())],
                    args: Vec::new(),
                })),
                secrets: vec![("auth".to_owned(), secret("gh"))],
                formats: vec![(
                    "auth".to_owned(),
                    HeaderTemplate::try_new("Bearer {}").expect("a template"),
                )],
                ..set("a", "notifier", "github")
            },
            ErrorCode::UsageError,
            Vec::new(),
        ),
        (
            "an input whose value its author fixes",
            McpSetRequest {
                values: vec![("X-Region".to_owned(), "us".to_owned())],
                ..set("a", "notifier", "regional")
            },
            ErrorCode::InputUnknown,
            Vec::new(),
        ),
        (
            "an unknown server",
            set("a", "notifier", "nope"),
            ErrorCode::McpServerUnknown,
            Vec::new(),
        ),
        (
            "an undefined secret",
            McpSetRequest {
                secrets: vec![("auth".to_owned(), secret("nope"))],
                ..set("a", "notifier", "github")
            },
            ErrorCode::ConfigurationInvalid,
            Vec::new(),
        ),
    ];
    for (case, request, expected, expected_issues) in rows {
        let error = config_mcp_set(&cx, request).await.expect_err(case);
        assert_eq!(error.code(), expected, "{case}: {error:?}");
        let issues: Vec<IssueCode> = error
            .to_error_object()
            .issues
            .iter()
            .map(|issue| issue.code)
            .collect();
        assert_eq!(issues, expected_issues, "{case}");
        assert_eq!(f.text(), SECRETS, "{case}: nothing written");
    }
}

#[tokio::test]
async fn set_checks_the_inputs_an_update_keeps() {
    let f = Fixture::new().await;
    let cx = f.yes();

    // An update whose existing inputs include one the server no longer declares.
    fs::write(
        f.file(),
        format!("{SECRETS}\n[mcp.old]\ninputs.token = {{ secret = \"slack-token\" }}\ninputs.tenant = \"T\"\ninputs.gone = \"x\"\n"),
    )
    .expect("write");
    let before = f.text();
    let error = config_mcp_set(&cx, set("old", "notifier", "slack"))
        .await
        .expect_err("an undeclared existing input");
    assert_eq!(error.code(), ErrorCode::InputUnknown);
    assert!(
        error.to_error_object().message.contains("\"gone\""),
        "{error:?}"
    );
    assert_eq!(f.text(), before);

    // An update whose existing inputs include one the author now fixes.
    fs::write(
        f.file(),
        format!("{SECRETS}\n[mcp.fixed]\ninputs.X-Region = \"us\"\n"),
    )
    .expect("write");
    let before = f.text();
    let error = config_mcp_set(&cx, set("fixed", "notifier", "regional"))
        .await
        .expect_err("a fixed existing input");
    assert_eq!(error.code(), ErrorCode::InputUnknown);
    assert!(
        error.to_error_object().message.contains("its author fixes"),
        "{error:?}"
    );
    assert_eq!(f.text(), before);
}

/// A local server's record destination.
fn local(id: &str, arguments: &[&str]) -> AllowedDestination {
    AllowedDestination::Method {
        id: MethodId::from(id),
        arguments: arguments
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect(),
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "each form of a replacement in turn, on one fixture"
)]
async fn set_resolves_replacements() {
    let f = Fixture::new().await;
    let cx = f.yes();

    // A package with its version.
    config_mcp_set(
        &cx,
        McpSetRequest {
            change: Some(ServerChangeRequest::Replace(ReplacementRequest::Package {
                kind: PackageKind::Npm,
                name: "@acme/slack-mcp".to_owned(),
                version: Some("2.1.0".to_owned()),
                env: vec![("SLACK_TOKEN".to_owned(), "{token}".to_owned())],
                args: Vec::new(),
            })),
            secrets: vec![("token".to_owned(), secret("slack-token"))],
            ..set("corp-slack", "notifier", "slack")
        },
    )
    .await
    .expect("a package replacement");
    let config = f.parsed();
    assert!(
        f.text().contains(
            "[mcp.corp-slack]\ninputs.token = { secret = \"slack-token\" }\npackage = \"npm\"\nname = \"@acme/slack-mcp\"\nversion = \"2.1.0\"\nenv.SLACK_TOKEN = \"{token}\"\n"
        ),
        "{}",
        f.text()
    );
    assert_eq!(
        config.allowed_servers["notifier"]["slack"]
            .value
            .destination,
        local("npm:@acme/slack-mcp", &[])
    );

    // A command with an absolute path, as mcp.md's github-dev.
    let replaced = config_mcp_set(
        &cx,
        McpSetRequest {
            change: Some(ServerChangeRequest::Replace(ReplacementRequest::Command {
                program: "/x/server".to_owned(),
                env: vec![(
                    "GITHUB_PERSONAL_ACCESS_TOKEN".to_owned(),
                    "{auth}".to_owned(),
                )],
                args: vec!["stdio".to_owned()],
            })),
            secrets: vec![("auth".to_owned(), secret("gh"))],
            ..set("github-dev", "notifier", "github")
        },
    )
    .await
    .expect("a command replacement");
    assert_eq!(
        replaced.lines[..4],
        [
            "  Server:   command /x/server",
            "  Command:  /x/server",
            "  Args:     stdio",
            "  Inputs:   auth  <- secret gh (env GH_TOKEN)",
        ],
        "a command's rows: {:?}",
        replaced.lines
    );
    assert!(
        f.text().contains(
            "[mcp.github-dev]\ninputs.auth = { secret = \"gh\" }\ncommand = \"/x/server\"\nargs = [\"stdio\"]\nenv.GITHUB_PERSONAL_ACCESS_TOKEN = \"{auth}\"\n"
        ),
        "{}",
        f.text()
    );
    assert_eq!(
        f.parsed().allowed_servers["notifier"]["github"]
            .value
            .destination,
        local("command:/x/server", &["stdio"])
    );

    // A relative command is made absolute against the current directory; a bare name stays.
    let elsewhere = f.cx_in(
        Path::new("/work"),
        Interaction::NonInteractive,
        Confirmations::AssumeYes,
        None,
    );
    for (program, written) in [("./server.sh", "/work/server.sh"), ("server", "server")] {
        config_mcp_set(
            &elsewhere,
            McpSetRequest {
                change: Some(ServerChangeRequest::Replace(ReplacementRequest::Command {
                    program: program.to_owned(),
                    env: vec![("TOKEN".to_owned(), "{auth}".to_owned())],
                    args: Vec::new(),
                })),
                secrets: vec![("auth".to_owned(), secret("gh"))],
                agent: f.project_identity(),
                ..set("local", "", "github")
            },
        )
        .await
        .expect(program);
        let config = f.parsed();
        let pandra_config::ServerChange::Replace(pandra_config::Replacement::Command(command)) =
            &config.mcp["local"]
                .value
                .change
                .as_ref()
                .expect("a change")
                .value
        else {
            panic!("a command replacement");
        };
        assert_eq!(command.program, written, "{program}");
    }
}

#[tokio::test]
async fn set_records_and_prints_without_asking() {
    let f = Fixture::new().await;

    // On a terminal: the command is the consent, so nothing is asked.
    let prompter = Arc::new(ScriptedPrompter::new(Vec::new(), Vec::new()));
    let cx = f.cx(
        Interaction::Terminal,
        Confirmations::Ask,
        Some(Arc::clone(&prompter)),
    );
    let document = config_mcp_set(&cx, slack_work()).await.expect("allowed");
    assert_eq!(prompter.asked(), Vec::new(), "nothing asked");
    assert_eq!(
        document.lines,
        [
            "  Server:  remote (defined by the package)",
            "  URL:     https://mcp.slack.com/mcp",
            "  Inputs:  tenant  <- \"T0123\"",
            "           token   <- secret slack-token (env SLACK_TOKEN)",
        ]
    );
    assert!(f.text().contains("[mcp.slack-work]"));
    assert!(f.parsed().allowed_servers["notifier"].contains_key("slack"));

    // Without a terminal and without --yes: recorded the same way.
    fs::write(f.file(), SECRETS).expect("reset");
    let quiet = f.cx(Interaction::NonInteractive, Confirmations::Ask, None);
    config_mcp_set(&quiet, slack_work())
        .await
        .expect("allowed without a terminal");
    assert!(f.parsed().allowed_servers["notifier"].contains_key("slack"));
    // And `use` of it for another agent.
    config_mcp_use(
        &quiet,
        McpUseRequest {
            name: "slack-work".to_owned(),
            agent: ".".to_owned(),
            server: "slack".to_owned(),
        },
    )
    .await
    .expect("used without a terminal");
    assert!(
        f.parsed().allowed_servers[&f.project_identity()].contains_key("slack"),
        "{}",
        f.text()
    );

    // A replacement says so among its lines.
    let replaced = config_mcp_set(
        &quiet,
        McpSetRequest {
            change: Some(ServerChangeRequest::Replace(ReplacementRequest::Url {
                url: "https://slack.corp.example/mcp".to_owned(),
                transport: pandra_ops::RemoteKind::StreamableHttp,
                headers: vec![("Authorization".to_owned(), "{token}".to_owned())],
            })),
            secrets: vec![("token".to_owned(), secret("slack-token"))],
            ..set("corp", "notifier", "slack")
        },
    )
    .await
    .expect("a replacement allowed");
    assert_eq!(
        replaced.lines.last().map(String::as_str),
        Some("Replaces the agent's server with the remote https://slack.corp.example/mcp.")
    );

    // --format beside its --secret, shown on the input's line since it is part of what is allowed.
    let formatted = config_mcp_set(
        &quiet,
        McpSetRequest {
            secrets: vec![("auth".to_owned(), secret("gh"))],
            formats: vec![(
                "auth".to_owned(),
                HeaderTemplate::try_new("Bearer {}").expect("a template"),
            )],
            ..set("github", "notifier", "github")
        },
    )
    .await
    .expect("set with a format");
    assert_eq!(
        formatted.lines[2],
        "  Inputs:  auth  <- secret gh (env GH_TOKEN) as \"Bearer {}\""
    );
    assert!(
        f.text()
            .contains("inputs.auth = { secret = \"gh\", format = \"Bearer {}\" }"),
        "{}",
        f.text()
    );
    assert_eq!(
        f.parsed().allowed_servers["notifier"]["github"]
            .value
            .inputs["auth"],
        AllowedInput::Secret {
            name: secret("gh"),
            format: Some(HeaderTemplate::try_new("Bearer {}").expect("a template")),
        }
    );
}

#[tokio::test]
async fn use_ls_rm_and_unset() {
    let f = Fixture::new().await;
    let cx = f.yes();
    config_mcp_set(&cx, slack_work()).await.expect("set");
    let reviewer = f.project_identity();

    // use: the project directory's identity gets the assignment and the record.
    let used = config_mcp_use(
        &cx,
        McpUseRequest {
            name: "slack-work".to_owned(),
            agent: ".".to_owned(),
            server: "slack".to_owned(),
        },
    )
    .await
    .expect("use");
    assert_eq!(used.previous, None, "use");
    assert_eq!(used.agent, reviewer, "use");
    let config = f.parsed();
    assert_eq!(
        config.agents[&reviewer].value.mcp["slack"].value,
        "slack-work"
    );
    assert!(
        config.allowed_servers[&reviewer].contains_key("slack"),
        "use"
    );

    // use of a configuration missing a required input.
    fs::write(
        f.file(),
        format!(
            "{}\n[mcp.half]\ninputs.token = {{ secret = \"slack-token\" }}\n",
            f.text()
        ),
    )
    .expect("write");
    let half = McpUseRequest {
        name: "half".to_owned(),
        agent: "notifier".to_owned(),
        server: "slack".to_owned(),
    };
    assert_eq!(
        code(config_mcp_use(&cx, half).await),
        ErrorCode::InputUnknown
    );

    // ls
    let listed = config_mcp_ls(&cx).await.expect("ls");
    let rows: Vec<(&str, McpKindDocument, Vec<String>)> = listed
        .mcp_configurations
        .iter()
        .map(|shown| (shown.name.as_str(), shown.kind, shown.used_by.clone()))
        .collect();
    assert_eq!(
        rows,
        [
            ("half", McpKindDocument::Values, Vec::new()),
            (
                "slack-work",
                McpKindDocument::Values,
                vec![format!("{reviewer}:slack"), "notifier:slack".to_owned()]
            ),
        ],
        "ls"
    );

    // remove while used.
    let error = config_mcp_rm(&cx, "slack-work".to_owned(), Force::No)
        .await
        .expect_err("in use")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::McpConfigurationInUse, "remove");
    assert_eq!(
        error.message,
        format!(
            "MCP configuration \"slack-work\" is used by {reviewer}:slack, notifier:slack; unassign it first"
        ),
        "remove"
    );
    // One step that removes it with each server's assignment.
    let steps: Vec<(String, String)> = error
        .remediation
        .into_iter()
        .map(|step| (step.command.unwrap_or_default(), step.description))
        .collect();
    assert_eq!(
        steps,
        [(
            "pandra config mcp remove slack-work --force".to_owned(),
            "remove it and every key that names it".to_owned()
        )],
        "remove"
    );

    // unset removes the record too; then remove succeeds.
    for agent in [reviewer.clone(), "notifier".to_owned()] {
        config_unset(
            &cx,
            UnsetRequest {
                scope: pandra_ops::Scope::Agent(agent.clone()),
                key: "mcp.slack".to_owned(),
            },
        )
        .await
        .expect("unset");
    }
    config_mcp_rm(&cx, "slack-work".to_owned(), Force::No)
        .await
        .expect("remove");
    assert!(!f.parsed().mcp.contains_key("slack-work"));
}

#[tokio::test]
async fn rm_force_unassigns_each_server() {
    let f = Fixture::new().await;
    let cx = f.yes();
    config_mcp_set(&cx, slack_work()).await.expect("set");
    config_mcp_use(
        &cx,
        McpUseRequest {
            name: "slack-work".to_owned(),
            agent: ".".to_owned(),
            server: "slack".to_owned(),
        },
    )
    .await
    .expect("use");
    config_mcp_set(
        &cx,
        McpSetRequest {
            secrets: vec![("auth".to_owned(), secret("gh"))],
            ..set("github", "notifier", "github")
        },
    )
    .await
    .expect("set another");
    let reviewer = f.project_identity();

    let removed = config_mcp_rm(&cx, "slack-work".to_owned(), Force::Yes)
        .await
        .expect("removed");
    assert_eq!(
        removed.unset,
        [
            format!("agents.\"{reviewer}\".mcp.slack"),
            "agents.notifier.mcp.slack".to_owned()
        ]
    );
    let config = f.parsed();
    assert!(!config.mcp.contains_key("slack-work"));
    let assigned: Vec<(&str, &str, &str)> = config
        .agents
        .iter()
        .flat_map(|(identity, agent)| {
            agent.value.mcp.iter().map(move |(server, name)| {
                (identity.as_str(), server.as_str(), name.value.as_str())
            })
        })
        .collect();
    assert_eq!(assigned, [("notifier", "github", "github")]);
    let allowed: Vec<(&str, &str)> = config
        .allowed_servers
        .iter()
        .flat_map(|(identity, servers)| {
            servers
                .keys()
                .map(move |server| (identity.as_str(), server.as_str()))
        })
        .collect();
    assert_eq!(allowed, [("notifier", "github")]);
}

#[tokio::test]
async fn set_asks_other_agents_again_only_on_change() {
    let f = Fixture::new().await;
    let cx = f.yes();
    config_mcp_set(&cx, slack_work()).await.expect("set");
    config_mcp_use(
        &cx,
        McpUseRequest {
            name: "slack-work".to_owned(),
            agent: ".".to_owned(),
            server: "slack".to_owned(),
        },
    )
    .await
    .expect("use");
    // set again: the same values leave the other agent's grant alone; a new value asks it again.
    let same = config_mcp_set(&cx, slack_work()).await.expect("same");
    assert_eq!(same.affected, Vec::<String>::new(), "unchanged");
    let changed = config_mcp_set(
        &cx,
        McpSetRequest {
            values: vec![("tenant".to_owned(), "T9".to_owned())],
            ..slack_work()
        },
    )
    .await
    .expect("changed");
    assert_eq!(
        changed.affected,
        [format!("{}:slack", f.project_identity())],
        "changed"
    );
}

#[tokio::test]
async fn a_server_without_values_gets_an_empty_part() {
    let f = Fixture::new().await;
    let document = config_mcp_set(&f.yes(), set("plain", "notifier", "regional"))
        .await
        .expect("a server that needs no values");
    assert_eq!(document.configuration.name, "plain");
    assert!(
        f.text().contains("\n[mcp.plain]\n"),
        "the part is written: {}",
        f.text()
    );
    assert_eq!(
        f.parsed().agents["notifier"].value.mcp["regional"].value,
        "plain"
    );
}

#[tokio::test]
async fn an_undefined_secret_names_the_command_and_asks_nothing() {
    let f = Fixture::new().await;
    let prompter = Arc::new(ScriptedPrompter::default());
    let cx = f.cx(
        Interaction::Terminal,
        Confirmations::Ask,
        Some(Arc::clone(&prompter)),
    );

    let error = config_mcp_set(
        &cx,
        McpSetRequest {
            secrets: vec![("auth".to_owned(), secret("nope"))],
            ..set("a", "notifier", "github")
        },
    )
    .await
    .expect_err("refused")
    .to_error_object();

    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    let steps: Vec<(Option<&str>, bool)> = error
        .remediation
        .iter()
        .map(|step| (step.command.as_deref(), step.needs_user))
        .collect();
    assert_eq!(steps, [(Some("pandra config secret set nope"), true)]);
    assert_eq!(prompter.asked(), Vec::new());
    assert_eq!(f.text(), SECRETS);
}
