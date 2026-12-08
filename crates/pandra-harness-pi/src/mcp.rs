//! The per-run `mcp.json` that gives Pi the agent's MCP servers, in the run's private directory,
//! which the home's `mcp.json` links to.
//!
//! Pi resolves a stdio server's `env` values and a remote server's header values (`$NAME`,
//! `${NAME}`, and a leading `!command`), so every literal is written with Pi's escapes and every
//! secret as a reference to the variable the operations set. It writes `command`, `args`, and
//! `url` as they are: Pi resolves none of them, except a leading `~` in `command` and `args`;
//! `command` is the runner's absolute path, and the operations refuse such an `args` element
//! before the run starts.

use pandra_harness::{McpLaunchServer, McpLaunchTransport, env_map, header_map, remote_kind_name};
use pandra_package::ServerName;
use serde_json::{Map, Value, json};

/// The text Pi resolves to `text`: `$` as `$$` and `!` as `$!`.
pub(crate) fn escape_pi(text: &str) -> String {
    text.replace('$', "$$").replace('!', "$!")
}

/// The `mcp.json` document of `servers`, `{"mcpServers": {}}` when there are none, as the bytes
/// of the run's file. The run's answer server `answer`, found by its exact name, has
/// `"exposure": "direct"`, since Pi's default exposure hides a server's tools behind a tool of
/// its own.
pub(crate) fn render(servers: &[McpLaunchServer], answer: Option<&ServerName>) -> Vec<u8> {
    let entries: Map<String, Value> = servers
        .iter()
        .map(|server| {
            let mut entry = match &server.transport {
                McpLaunchTransport::Stdio { program, args, env } => {
                    json!({"command": program, "args": args, "env": env_map(env, escape_pi)})
                }
                McpLaunchTransport::Remote { kind, url, headers } => {
                    // Pi refuses an SSE entry, which the operations refuse before the run anyway.
                    json!({
                        "type": remote_kind_name(*kind),
                        "url": url,
                        "headers": header_map(headers, escape_pi),
                    })
                }
            };
            if answer == Some(&server.name) {
                entry["exposure"] = json!("direct");
            }
            (server.name.as_str().to_owned(), entry)
        })
        .collect();
    let mut contents =
        serde_json::to_vec_pretty(&json!({ "mcpServers": entries })).expect("JSON serializes");
    contents.push(b'\n');
    contents
}
