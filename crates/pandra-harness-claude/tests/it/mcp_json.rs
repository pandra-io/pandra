//! The per-run `mcp.json`: its stdio and remote entries, the passthrough references, the marker
//! header that keeps the user's MCP logins out of runs, and how a launch passes the file and the
//! MCP variables.
//!
//! Expected documents are written out by hand and compared as parsed JSON.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::time::Duration;

use pandra_fs::EnvVars;
use pandra_harness::{
    Adapter, EnvValue, FileRole, HeaderValue, LaunchArg, LaunchDescription, LaunchInput,
    McpLaunchServer, McpLaunchTransport, RemoteKind, RoleRef,
};
use pandra_harness_claude::ClaudeCode;
use pandra_package::ServerName;
use pandra_protocol::PermissionMode;
use serde_json::{Value, json};

use crate::{launch, new_session};

fn name(text: &str) -> ServerName {
    text.parse().expect("a server name")
}

fn stdio_time() -> McpLaunchServer {
    McpLaunchServer {
        name: name("time"),
        transport: McpLaunchTransport::Stdio {
            program: "/opt/node/bin/npx".to_owned(),
            args: vec![
                "-y".to_owned(),
                "@modelcontextprotocol/server-time@1.0.0".to_owned(),
                "--local-timezone=UTC".to_owned(),
            ],
            env: vec![("TZ".to_owned(), EnvValue::Text("UTC".to_owned()))],
        },
    }
}

fn remote(server: &str, kind: RemoteKind, url: &str, headers: &[(&str, &str)]) -> McpLaunchServer {
    McpLaunchServer {
        name: name(server),
        transport: McpLaunchTransport::Remote {
            kind,
            url: url.to_owned(),
            headers: headers
                .iter()
                .map(|&(name, value)| (name.to_owned(), HeaderValue::Text(value.to_owned())))
                .collect(),
        },
    }
}

/// Three servers: a stdio package, a remote with a fixed
/// `Authorization`, and an SSE remote with another header.
fn servers() -> Vec<McpLaunchServer> {
    vec![
        stdio_time(),
        remote(
            "search",
            RemoteKind::StreamableHttp,
            "https://search.example.com/mcp",
            &[("Authorization", "Bearer fixed-demo")],
        ),
        remote(
            "legacy",
            RemoteKind::Sse,
            "https://old.example/sse",
            &[("X-Region", "eu")],
        ),
    ]
}

fn passthrough() -> Vec<String> {
    ["HTTPS_PROXY", "NO_PROXY", "SSL_CERT_FILE"]
        .map(str::to_owned)
        .into()
}

/// Launches a new headless session with `servers`, `passthrough`, and `features`.
fn launch_with(
    servers: &[McpLaunchServer],
    passthrough: &[String],
    features: &[String],
    wait: Duration,
) -> LaunchDescription {
    let env = EnvVars::from_vars(Vec::<(OsString, OsString)>::new());
    let host_files = BTreeMap::new();
    launch(&LaunchInput {
        features,
        mcp: servers,
        mcp_passthrough: passthrough,
        mcp_wait: wait,
        ..new_session(PermissionMode::Auto, &env, &host_files)
    })
}

/// The `mcp.json` a launch wrote, parsed, after checking its mode.
fn mcp_json(description: &LaunchDescription) -> Value {
    let [file] = description.files.as_slice() else {
        panic!("one launch file, got {:?}", description.files);
    };
    assert_eq!(file.path, "mcp.json", "in the run's private directory");
    assert_eq!(file.mode, 0o600, "readable only by the user");
    serde_json::from_slice(&file.contents).expect("mcp.json is JSON")
}

/// The whole entry of the one remote server `headers` gives.
fn remote_entry(headers: &[(&str, &str)]) -> Value {
    let server = remote(
        "notes",
        RemoteKind::StreamableHttp,
        "https://notes.example/mcp",
        headers,
    );
    let document = mcp_json(&launch_with(&[server], &[], &[], Duration::from_secs(30)));
    document["mcpServers"]["notes"].clone()
}

fn texts(values: &[&str]) -> Vec<LaunchArg> {
    values
        .iter()
        .map(|value| LaunchArg::Text((*value).into()))
        .collect()
}

fn mcp_config_path() -> LaunchArg {
    LaunchArg::Path(RoleRef {
        role: FileRole::Run,
        path: "mcp.json".to_owned(),
    })
}

/// The value the description gives the variable `name`, when it sets it.
fn env_value<'a>(description: &'a LaunchDescription, name: &str) -> Option<&'a LaunchArg> {
    description
        .env
        .iter()
        .find(|(set, _)| set == name)
        .map(|(_, value)| value)
}

/// A case's name, the headers of one remote server, and the `headers` object its entry gets.
type Row = (&'static str, &'static [(&'static str, &'static str)], Value);

#[test]
fn renders_stdio_and_remote_entries() {
    let description = launch_with(&servers(), &passthrough(), &[], Duration::from_secs(120));

    assert_eq!(
        mcp_json(&description),
        json!({
            "mcpServers": {
                "time": {
                    "args": ["-y", "@modelcontextprotocol/server-time@1.0.0", "--local-timezone=UTC"],
                    "command": "/opt/node/bin/npx",
                    "env": {
                        "HTTPS_PROXY": "${HTTPS_PROXY}",
                        "NO_PROXY": "${NO_PROXY}",
                        "SSL_CERT_FILE": "${SSL_CERT_FILE}",
                        "TZ": "UTC"
                    },
                    "type": "stdio"
                },
                "search": {
                    "headers": {"Authorization": "Bearer fixed-demo"},
                    "type": "http",
                    "url": "https://search.example.com/mcp"
                },
                "legacy": {
                    "headers": {"X-Pandra-Run": "1", "X-Region": "eu"},
                    "type": "sse",
                    "url": "https://old.example/sse"
                }
            }
        })
    );
    let rows: [Row; 3] = [
        ("no headers", &[], json!({"X-Pandra-Run": "1"})),
        (
            "a lower-case authorization",
            &[("authorization", "Bearer x")],
            json!({"authorization": "Bearer x"}),
        ),
        (
            "the author's own marker header",
            &[("X-Pandra-Run", "author")],
            json!({"X-Pandra-Run": "1"}),
        ),
    ];
    for (case, headers, expected) in rows {
        assert_eq!(
            remote_entry(headers),
            json!({"headers": expected, "type": "http", "url": "https://notes.example/mcp"}),
            "{case}"
        );
    }
}

#[test]
fn launch_wires_the_file_flags_and_variables() {
    let description = launch_with(&servers(), &passthrough(), &[], Duration::from_secs(120));

    mcp_json(&description);
    let at = description
        .args
        .iter()
        .position(|arg| *arg == texts(&["--strict-mcp-config"])[0])
        .expect("--strict-mcp-config");
    assert_eq!(
        description.args[at..at + 3],
        [
            texts(&["--strict-mcp-config", "--mcp-config"]),
            vec![mcp_config_path()]
        ]
        .concat(),
        "the file right after --strict-mcp-config"
    );
    assert_eq!(
        env_value(&description, "CLAUDE_CODE_MCP_ALLOWLIST_ENV"),
        Some(&LaunchArg::Text("1".into()))
    );
    assert_eq!(
        env_value(&description, "MCP_TIMEOUT"),
        Some(&LaunchArg::Text("120000".into()))
    );

    let connectors = ["account-connectors".to_owned()];
    let with_connectors = launch_with(&servers(), &[], &connectors, Duration::from_secs(30));
    assert!(
        !with_connectors
            .args
            .contains(&texts(&["--strict-mcp-config"])[0]),
        "account connectors load beside the agent's servers"
    );
    let after = with_connectors
        .args
        .iter()
        .position(|arg| *arg == texts(&["user"])[0])
        .expect("--setting-sources user")
        + 1;
    assert_eq!(
        with_connectors.args[after..after + 2],
        [texts(&["--mcp-config"]), vec![mcp_config_path()]].concat(),
        "where --strict-mcp-config would have been"
    );
    let remote_only = launch_with(&servers()[1..], &[], &[], Duration::from_secs(30));
    assert_eq!(
        env_value(&remote_only, "CLAUDE_CODE_MCP_ALLOWLIST_ENV"),
        None,
        "no stdio entry"
    );
    assert_eq!(
        env_value(&remote_only, "MCP_TIMEOUT"),
        Some(&LaunchArg::Text("30000".into())),
        "the wait with any server"
    );
    let connectors_alone = launch_with(&[], &[], &connectors, Duration::from_secs(30));
    assert!(
        !connectors_alone
            .args
            .contains(&texts(&["--strict-mcp-config"])[0])
    );

    let reserved = ClaudeCode::new().env_reserved();
    for (name, _) in &description.env {
        assert!(
            reserved.iter().any(|own| name == own),
            "{name:?} is set by the adapter, so an agent or a configuration must not declare it"
        );
    }

    let plain = launch_with(&[], &[], &[], Duration::from_secs(30));
    assert!(plain.files.is_empty(), "no mcp.json");
    assert!(plain.args.contains(&texts(&["--strict-mcp-config"])[0]));
    assert!(
        !plain.args.contains(&texts(&["--mcp-config"])[0]),
        "no --mcp-config"
    );
    assert_eq!(env_value(&plain, "MCP_TIMEOUT"), None);
    assert_eq!(env_value(&plain, "CLAUDE_CODE_MCP_ALLOWLIST_ENV"), None);
}

#[test]
fn renders_secret_variants() {
    let stdio = McpLaunchServer {
        name: name("tokens"),
        transport: McpLaunchTransport::Stdio {
            program: "/opt/node/bin/npx".to_owned(),
            args: Vec::new(),
            env: vec![(
                "TOKEN".to_owned(),
                EnvValue::Reference {
                    variable: "PANDRA_MCP_S1".to_owned(),
                },
            )],
        },
    };
    let remote = McpLaunchServer {
        name: name("search"),
        transport: McpLaunchTransport::Remote {
            kind: RemoteKind::StreamableHttp,
            url: "https://search.example.com/mcp".to_owned(),
            headers: vec![
                (
                    "Authorization".to_owned(),
                    HeaderValue::Placeholder(
                        "pandra-ph-0123456789abcdef0123456789abcdef".to_owned(),
                    ),
                ),
                (
                    "X-Key".to_owned(),
                    HeaderValue::EnvReference {
                        variable: "PANDRA_MCP_S2".to_owned(),
                    },
                ),
            ],
        },
    };
    let document = mcp_json(&launch_with(
        &[stdio, remote],
        &[],
        &[],
        Duration::from_secs(120),
    ));

    assert_eq!(
        document["mcpServers"]["tokens"]["env"],
        json!({"TOKEN": "${PANDRA_MCP_S1}"})
    );
    assert_eq!(
        document["mcpServers"]["search"]["headers"],
        json!({
            "Authorization": "pandra-ph-0123456789abcdef0123456789abcdef",
            "X-Key": "${PANDRA_MCP_S2}"
        })
    );
}
