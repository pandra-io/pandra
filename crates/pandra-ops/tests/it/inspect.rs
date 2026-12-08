//! `pandra agent inspect` of an agent with MCP servers: each server's identity, every method
//! with whether it can run, the inputs the default method declares, and the environment variables
//! the agent declares, in the entry's order.

use std::fs;

use crate::common;

use common::Fixture;
use common::runs::{RunFixture, request};
use pandra_fs::NetworkMode;
use pandra_ops::session::{
    InspectSessionsRequest, ResumePrompt, ResumeRequest, SessionChoice, session_inspect,
};
use pandra_ops::{
    BuildOutput, BuildRequest, InspectForm, InspectRequest, LockfileMode, RunOptions,
    agent_inspect, build,
};
use pandra_project::LockMode;
use pandra_protocol::{
    GuildLabel, InspectedInput, InspectedMcpServer, InspectedMethod, InteractionMode,
    McpDestination, McpDestinationKind, McpIdentityDocument, McpIdentityKind, McpRuntime,
    RegistryClaim, RemovedItem, ServerSummary, SkillSummary,
};
use pandra_test_support::{ScenarioEntry, github_server};

/// The approval summary's view of the GitHub entry from the registry at `registry`, its remote
/// the default method, in a local project that no fetch checked.
fn github_summary(registry: String) -> ServerSummary {
    ServerSummary {
        name: "github".to_owned(),
        identity: McpIdentityDocument {
            kind: McpIdentityKind::Registry,
            name: Some("io.github.github/github-mcp-server".to_owned()),
            registry: Some(registry.clone()),
            version: Some("1.4.0".to_owned()),
            runtime: None,
            digest: None,
        },
        registry: Some(RegistryClaim {
            name: "io.github.github/github-mcp-server".to_owned(),
            version: "1.4.0".to_owned(),
            url: registry,
            state: None,
        }),
        method: "remote:https://api.githubcopilot.com/mcp/".to_owned(),
        destination: McpDestination {
            kind: McpDestinationKind::Remote,
            url: Some("https://api.githubcopilot.com/mcp/".to_owned()),
            origin: Some("https://api.githubcopilot.com".to_owned()),
            command: None,
        },
        supported: true,
    }
}

#[tokio::test]
async fn inspect_shows_methods() {
    let fixture = Fixture::new();
    fixture.serve_registry(vec![ScenarioEntry {
        name: "io.github.github/github-mcp-server".to_owned(),
        version: "1.4.0".to_owned(),
        status: "active",
        is_latest: true,
        server: github_server("1.4.0"),
    }]);
    let mut definition = fixture.registry_server(
        "github",
        "io.github.github/github-mcp-server",
        "version = \"1.4.0\"\nmethod = \"remote\"",
    );
    // A declared environment variable, which inspect shows with no value.
    definition
        .push_str("\n[env.SLACK_CHANNEL]\nrequired = true\ndescription = \"Where to post\"\n");
    fixture.define(&definition);
    fixture.lock(LockMode::Sync).await.expect("locked");
    // The text form shows the default method's destination; the JSON form expands none.
    let shown = github_summary(fixture.registry_url());
    for (form, shown) in [(InspectForm::Text, Some(shown)), (InspectForm::Json, None)] {
        let document = agent_inspect(
            &fixture.context(NetworkMode::Offline),
            InspectRequest {
                form,
                reference: ".".to_owned(),
            },
        )
        .await
        .expect("inspected");

        assert_eq!(
            document.mcp_servers,
            [InspectedMcpServer {
                name: "github".to_owned(),
                required: false,
                methods: vec![
                    InspectedMethod {
                        id: "oci:ghcr.io/github/github-mcp-server".to_owned(),
                        default: false,
                        supported: false,
                        reasons: vec![
                            "a secret input in an environment variable of an oci package"
                                .to_owned()
                        ],
                    },
                    InspectedMethod {
                        id: "remote:https://api.githubcopilot.com/mcp/".to_owned(),
                        default: true,
                        supported: true,
                        reasons: Vec::new(),
                    },
                ],
                inputs: vec![InspectedInput {
                    name: "Authorization".to_owned(),
                    description: Some(
                        "Authorization header with authentication token (PAT or App token)"
                            .to_owned(),
                    ),
                    required: false,
                    secret: true,
                }],
                shown,
                identity: McpIdentityDocument {
                    kind: McpIdentityKind::Registry,
                    name: Some("io.github.github/github-mcp-server".to_owned()),
                    registry: Some(fixture.registry_url()),
                    version: Some("1.4.0".to_owned()),
                    runtime: None,
                    digest: None,
                },
            }],
            "{form:?}: the identity with no verification word, each method, the default method's inputs, and its destination for the text form"
        );
        assert_eq!(
            document.environment,
            [InspectedInput {
                name: "SLACK_CHANNEL".to_owned(),
                description: Some("Where to post".to_owned()),
                required: true,
                secret: false,
            }],
            "the declared environment variable, with no value"
        );
    }
}

#[tokio::test]
async fn inspect_lists_pre_approved_tools_and_removals() {
    let f = RunFixture::new().await;
    let skill = f.project().join("skills/review");
    fs::create_dir_all(&skill).expect("the skill directory");
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: review\ndescription: Reviews\nallowed-tools: Bash(git diff:*)\nhooks:\n  PreToolUse: []\n---\nReview.\n",
    )
    .expect("SKILL.md");
    let definition = f.project().join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read the definition");
    text.push_str("\n[skills.review]\npath = \"skills/review\"\n");
    fs::write(&definition, text).expect("write the definition");
    let cx = f.context(&[]);
    for output in [
        BuildOutput::Store {
            name: Some("mine".parse().expect("a local name")),
        },
        BuildOutput::File(f.project().join("r.agent.tar")),
    ] {
        build(
            &cx,
            BuildRequest {
                project: None,
                output,
                lockfile: LockfileMode::Update,
            },
        )
        .await
        .expect("the project builds");
    }

    for reference in [".", "mine", "./r.agent.tar"] {
        let document = agent_inspect(
            &cx,
            InspectRequest {
                form: InspectForm::Json,
                reference: reference.to_owned(),
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{reference}: {error:?}"));
        assert_eq!(
            document.skills,
            [SkillSummary {
                name: "review".to_owned(),
                namespace: None,
                allowed_tools: Some(vec!["Bash(git diff:*)".to_owned()]),
            }],
            "{reference}"
        );
        assert_eq!(
            document.removed,
            [RemovedItem::Hooks {
                skill: "review".to_owned()
            }],
            "{reference}"
        );
    }
}

#[tokio::test]
async fn a_literal_argument_is_not_an_input() {
    let fixture = Fixture::new();
    fixture.define(
        "\n[mcp-servers.bridge]\npackage = \"npm\"\nname = \"mcp-remote\"\nversion = \"0.1.29\"\nargs = [\"https://mcp.slack.com/sse\"]\nenv.API_TOKEN = \"{token}\"\n\n[mcp-servers.bridge.inputs.token]\nsecret = true\nrequired = true\n",
    );

    let document = agent_inspect(
        &fixture.context(NetworkMode::Offline),
        InspectRequest {
            form: InspectForm::Json,
            reference: ".".to_owned(),
        },
    )
    .await
    .expect("inspected");

    let names: Vec<&str> = document.mcp_servers[0]
        .inputs
        .iter()
        .map(|input| input.name.as_str())
        .collect();
    assert_eq!(names, ["token"]);
}

/// A bundled server's identity names its runtime and its code's whole digest and no package,
/// beside a package server's, which names no runtime and no digest.
#[tokio::test]
async fn inspect_shows_a_bundled_server() {
    let fixture = Fixture::new();
    let bundle = common::bundle::notes(&fixture.project(), "uv");
    fixture.define(&format!(
        "{bundle}\n[mcp-servers.time]\npackage = \"npm\"\nname = \"@acme/time\"\nversion = \"1.0.0\"\n"
    ));

    let document = agent_inspect(
        &fixture.context(NetworkMode::Offline),
        InspectRequest {
            form: InspectForm::Json,
            reference: ".".to_owned(),
        },
    )
    .await
    .expect("inspected");

    let identities: Vec<_> = document
        .mcp_servers
        .iter()
        .map(|server| (server.name.as_str(), server.identity.clone()))
        .collect();
    // The digest of the fixture's server directory, its generated `manifest.json` included.
    let digest = "sha256:f5332e305471b940bc44d29e6ebc945259cb914ca76e88ea09f1c6864fa65ec0"
        .parse()
        .expect("a digest");
    assert_eq!(
        identities,
        [
            (
                "notes",
                McpIdentityDocument {
                    kind: McpIdentityKind::Bundle,
                    name: None,
                    registry: None,
                    version: None,
                    runtime: Some(McpRuntime::Uv),
                    digest: Some(digest),
                }
            ),
            (
                "time",
                McpIdentityDocument {
                    kind: McpIdentityKind::Npm,
                    name: Some("@acme/time".to_owned()),
                    registry: None,
                    version: Some("1.0.0".to_owned()),
                    runtime: None,
                    digest: None,
                }
            ),
        ]
    );
}

/// A bundled server whose arguments pass the 1 MiB bound once a user gives its input is a method
/// the run refuses: unsupported in the method list, and without a command line in the summary.
#[tokio::test]
async fn a_bundle_past_the_argument_bound_is_unsupported() {
    let fixture = Fixture::new();
    let table = common::bundle::notes(&fixture.project(), "binary");
    // Each `{zoneoffset}` is empty by default and the placeholder's 12 bytes when given, so the
    // arguments fit with the defaults and pass the bound with the placeholders, while
    // `manifest.json`, which writes each as `${user_config.zoneoffset}`, stays within its 4 MiB.
    let args = "{zoneoffset}".repeat((1 << 20) / 12 + 1);
    let table = table.replace(
        "args = [\"--root\", \"${SERVER_ROOT}\"]",
        &format!("args = [\"{args}\"]\n\n[mcp-servers.notes.inputs.zoneoffset]\ndefault = \"\""),
    );
    fixture.define(&table);

    let document = agent_inspect(
        &fixture.context(NetworkMode::Offline),
        InspectRequest {
            form: InspectForm::Text,
            reference: ".".to_owned(),
        },
    )
    .await
    .expect("inspected");

    let server = &document.mcp_servers[0];
    let supported: Vec<bool> = server.methods.iter().map(|m| m.supported).collect();
    let shown = server.shown.as_ref().expect("the text form's summary");
    assert_eq!(
        (
            supported,
            shown.supported,
            shown.destination.command.clone()
        ),
        (vec![false], false, None)
    );
}

/// `session inspect` of a quest's check session: the session's label without the turn, each
/// run's with its own turn, and none for a session no guild started.
#[tokio::test]
async fn session_inspect_shows_the_guild_labels() {
    let f = RunFixture::new().await;
    let cx = f.context(&[]);
    let mut first = common::guild_label();
    let quest = first.quest.as_mut().expect("a quest");
    quest.quest.step = "style".parse().expect("a check name");
    quest.quest.check_of = Some("implement".parse().expect("a step name"));
    quest.turn = 1;
    let mut again = first.clone();
    again.quest.as_mut().expect("a quest").turn = 2;
    let started = f
        .run_in(&cx, {
            let mut request = request();
            request.options.guild = Some(first.clone());
            request
        })
        .await;
    let checked = started.result.session_id.expect("a session");
    let resumed = f
        .resume_in(
            &cx,
            ResumeRequest {
                session: SessionChoice::Named(checked.to_string()),
                prompt: ResumePrompt::Text("Again.".to_owned()),
                output_schema: None,
                interaction: InteractionMode::Headless,
                options: RunOptions {
                    guild: Some(again.clone()),
                    ..RunOptions::default()
                },
            },
        )
        .await;
    assert_eq!(resumed.exit_code(), 0, "{}", f.events());
    let plain = f.run_in(&cx, request()).await;
    let plain = plain.result.session_id.expect("a session");

    let document = session_inspect(
        &cx,
        InspectSessionsRequest {
            sessions: vec![checked.to_string(), plain.to_string()],
            run: None,
        },
    )
    .await
    .expect("inspected");

    let [checked, plain] = &document.sessions[..] else {
        panic!("two sessions: {document:?}");
    };
    assert_eq!(checked.guild, Some(GuildLabel::from(&first)));
    let runs: Vec<_> = checked.runs.iter().map(|run| run.guild.clone()).collect();
    assert_eq!(runs, [Some(first), Some(again)]);
    assert_eq!(plain.guild, None);
    let runs: Vec<_> = plain.runs.iter().map(|run| run.guild.clone()).collect();
    assert_eq!(runs, [None]);
}
