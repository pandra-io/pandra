//! The run's MCP servers as Codex takes them in a thread's configuration, which reaches only the
//! app server's standard input: nothing per run enters the home.

use pandra_harness::{
    EnvValue, HeaderValue, LaunchError, LaunchInput, McpLaunchTransport, RemoteKind,
};
use serde_json::{Map, Value, json};

/// The key of the servers in the thread's configuration: one table, as Codex splits a key at
/// every dot, which a server's name may hold.
pub(crate) const MCP_SERVERS: &str = "mcp_servers";

/// `mcp_servers` for `input`'s servers; `None` for a run without servers.
///
/// A local server gets its literal variables in `env` and every other variable it reads by name
/// in `env_vars`: the proxy and certificate variables the harness has, and each secret, which
/// the operation sets in Codex's environment under the name the server reads, since Codex
/// passes a variable only under its own name. A remote server gets its literal headers and
/// placeholders in `http_headers`, and each header held in a variable in `env_http_headers`.
/// Codex starts a local server in its own working directory, the workspace.
pub(crate) fn servers(input: &LaunchInput<'_>) -> Result<Option<Value>, LaunchError> {
    if input.mcp.is_empty() {
        return Ok(None);
    }
    let wait = input.mcp_wait.as_secs_f64();
    let mut servers = Map::new();
    for server in input.mcp {
        let entry = match &server.transport {
            McpLaunchTransport::Stdio { program, args, env } => {
                let mut literal = Map::new();
                let mut by_name: Vec<&str> =
                    input.mcp_passthrough.iter().map(String::as_str).collect();
                for (name, value) in env {
                    match value {
                        EnvValue::Text(text) => {
                            literal.insert(name.clone(), text.clone().into());
                        }
                        EnvValue::Reference { variable } => by_name.push(variable),
                    }
                }
                json!({
                    "command": program,
                    "args": args,
                    "env": literal,
                    "env_vars": by_name,
                    "startup_timeout_sec": wait,
                })
            }
            McpLaunchTransport::Remote { kind, url, headers } => {
                if *kind == RemoteKind::Sse {
                    return Err(LaunchError::Unsupported {
                        feature: "an MCP server over server-sent events",
                    });
                }
                let mut literal = Map::new();
                let mut by_variable = Map::new();
                for (name, value) in headers {
                    match value {
                        HeaderValue::Text(text) | HeaderValue::Placeholder(text) => {
                            literal.insert(name.clone(), text.clone().into());
                        }
                        HeaderValue::EnvReference { variable } => {
                            by_variable.insert(name.clone(), variable.clone().into());
                        }
                    }
                }
                json!({
                    "url": url,
                    "http_headers": literal,
                    "env_http_headers": by_variable,
                    "startup_timeout_sec": wait,
                })
            }
        };
        servers.insert(server.name.as_str().to_owned(), entry);
    }
    Ok(Some(Value::Object(servers)))
}
