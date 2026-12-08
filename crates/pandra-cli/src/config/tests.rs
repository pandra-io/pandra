use pandra_protocol::{
    AgentServerStatus, ChangeDocument, ConfigShowAgentDocument, GrantStateDocument,
    InputSourceDocument, InputSourceKind, McpDestination, McpDestinationKind, McpIdentityDocument,
    McpIdentityKind, PlannedInput, PlannedMcpServer,
};

use super::show_agent::show_agent_text;

static NO_VM: std::sync::LazyLock<serde_json::Value> = std::sync::LazyLock::new(
    || serde_json::json!({"image": null, "cpus": null, "memory": null, "ports": [], "tokens": []}),
);

fn source(kind: InputSourceKind, value: Option<&str>) -> InputSourceDocument {
    InputSourceDocument {
        kind,
        value: value.map(str::to_owned),
        secret: None,
        store: None,
        reference: None,
        format: None,
        delivery: None,
        origin: None,
    }
}

fn input(name: &str, source: InputSourceDocument) -> PlannedInput {
    PlannedInput {
        name: name.to_owned(),
        secret: source.kind == InputSourceKind::Secret,
        required: true,
        source,
        whole_header: false,
        declared: None,
    }
}

/// A remote the package defines, at `https://<name>.example/mcp`, under `configuration`.
fn remote(name: &str, configuration: Option<&str>, inputs: Vec<PlannedInput>) -> PlannedMcpServer {
    PlannedMcpServer {
        name: name.to_owned(),
        identity: McpIdentityDocument {
            kind: McpIdentityKind::Remote,
            name: None,
            registry: None,
            version: None,
            runtime: None,
            digest: None,
        },
        method: format!("remote:https://{name}.example/mcp"),
        destination: McpDestination {
            kind: McpDestinationKind::Remote,
            url: Some(format!("https://{name}.example/mcp")),
            origin: Some(format!("https://{name}.example")),
            command: None,
        },
        required: false,
        configuration: configuration.map(str::to_owned),
        inputs,
        replaced: false,
    }
}

fn status(
    server: PlannedMcpServer,
    state: GrantStateDocument,
    changed: &[&str],
) -> AgentServerStatus {
    AgentServerStatus {
        server,
        state,
        changes: changed
            .iter()
            .map(|field| ChangeDocument {
                field: (*field).to_owned(),
                allowed: None,
                current: None,
            })
            .collect(),
    }
}

/// The npm package `@acme/notes` as `plain`, which no MCP configuration is assigned to, with an
/// input that takes its default.
fn plain_local() -> PlannedMcpServer {
    PlannedMcpServer {
        identity: McpIdentityDocument {
            kind: McpIdentityKind::Npm,
            name: Some("@acme/notes".to_owned()),
            registry: None,
            version: Some("1.0.0".to_owned()),
            runtime: None,
            digest: None,
        },
        method: "npm:@acme/notes".to_owned(),
        destination: McpDestination {
            kind: McpDestinationKind::Local,
            url: None,
            origin: None,
            command: Some(vec![
                "npx".to_owned(),
                "-y".to_owned(),
                "@acme/notes@1.0.0".to_owned(),
            ]),
        },
        ..remote(
            "plain",
            None,
            vec![input(
                "timezone",
                source(InputSourceKind::Default, Some("UTC")),
            )],
        )
    }
}

#[test]
fn show_agent_rows_follow_the_grant_state() {
    let token = InputSourceDocument {
        secret: Some("a-token".to_owned()),
        store: Some("env".to_owned()),
        reference: Some("A_TOKEN".to_owned()),
        ..source(InputSourceKind::Secret, None)
    };
    let document = ConfigShowAgentDocument {
        schema_version: "1.0".to_owned(),
        agent: "notifier".to_owned(),
        package: "sha256:1".to_owned(),
        instructions: None,
        target: None,
        backend: serde_json::from_value(serde_json::json!({"value": "host", "origin": {"kind": "default", "key": null, "file": null, "line": null}}))
            .expect("a backend"),
        vm: serde_json::from_value(NO_VM.clone()).expect("no VM settings"),
        servers: vec![
            status(
                remote("allowed", Some("a-work"), vec![input("token", token)]),
                GrantStateDocument::Allowed,
                &[],
            ),
            status(
                remote(
                    "changed",
                    Some("c-work"),
                    vec![input(
                        "region",
                        source(InputSourceKind::Literal, Some("eu")),
                    )],
                ),
                GrantStateDocument::Changed,
                &["destination", "inputs.region"],
            ),
            status(
                PlannedMcpServer {
                    replaced: true,
                    ..remote("pending", Some("p-work"), Vec::new())
                },
                GrantStateDocument::NotAllowed,
                &[],
            ),
            status(plain_local(), GrantStateDocument::NotAssigned, &[]),
        ],
        variables: Vec::new(),
        gaps: Vec::new(),
        complete: true,
        problems: Vec::new(),
        warnings: Vec::new(),
    };

    assert_eq!(
        show_agent_text(&document),
        r#"Configuration of notifier

Target      none (Pandra picks the harness)

Backend     host

MCP servers
  allowed
    Server:         remote (defined by the package)
    URL:            https://allowed.example/mcp
    Inputs:         token     secret a-token (env A_TOKEN)
    Configuration:  a-work
    Allowed:        yes
  changed
    Server:         remote (defined by the package)
    URL:            https://changed.example/mcp
    Inputs:         region    "eu"
    Configuration:  c-work
    Allowed:        changed: destination, inputs.region
  pending
    Server:         remote (an MCP configuration replaces the package's server)
    URL:            https://pending.example/mcp
    Configuration:  p-work
    Allowed:        not yet
  plain
    Server:         npm package @acme/notes 1.0.0
    Command:        npx
    Args:           -y @acme/notes@1.0.0
    Inputs:         timezone  default "UTC"

Complete.
"#
    );
}

/// The backend and each `vm` value the tables set get a row, with where it is set; a value they
/// leave out gets none.
#[test]
fn show_agent_rows_show_the_backend_and_the_vm_values() {
    let agent = serde_json::json!({"kind": "agent", "key": "agents.notifier", "file": "/c/config.toml", "line": 4});
    let file =
        serde_json::json!({"kind": "file", "key": null, "file": "/c/config.toml", "line": 1});
    let document: ConfigShowAgentDocument = serde_json::from_value(serde_json::json!({
        "schema_version": "1.0",
        "agent": "notifier",
        "package": "sha256:1",
        "instructions": null,
        "backend": {"value": "vm", "origin": agent},
        "vm": {
            "image": {"value": "ghcr.io/acme/dev:3", "origin": agent},
            "cpus": {"value": 2, "origin": file},
            "memory": {"value": "8GiB", "origin": agent},
            "kernel": {"value": "/k/vmlinux", "origin": file},
            "guest": null,
            "ports": [{"value": "8080:8080", "origin": file}, {"value": "3000:80", "origin": agent}],
            "tokens": [{
                "name": "github",
                "secret": {"name": "gh", "store": "keychain"},
                "hosts": ["github.com", "api.github.com"],
                "env": null,
                "origin": file,
            }],
        },
        "servers": [],
        "variables": [],
        "gaps": [],
        "complete": true,
        "problems": [],
        "warnings": [],
    }))
    .expect("a document");

    assert_eq!(
        show_agent_text(&document),
        "Configuration of notifier

Target      none (Pandra picks the harness)

Backend     vm                                          agent settings
            image ghcr.io/acme/dev:3                    agent settings
            cpus 2                                      config.toml:1
            memory 8GiB                                 agent settings
            kernel /k/vmlinux                           config.toml:1
            port 8080:8080                              config.toml:1
            port 3000:80                                agent settings
            token github for github.com, api.github.com  config.toml:1

Complete.
"
    );
}
