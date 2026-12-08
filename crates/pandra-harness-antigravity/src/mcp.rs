//! The agent's MCP servers as ACP's `mcpServers`, which `session/new` gives `agy`, or as the
//! `mcp_config.json` a TUI reads, and the `/bin/sh` wrapper of a stdio server whose environment refers to a variable of the run.
//!
//! ACP passes a stdio server's variables as values, so a value Pandra keeps out of every file, a
//! secret, reaches the server through a wrapper instead: the server inherits `agy`'s whole
//! environment, where the run sets the secret's variable, and the wrapper exports each of the
//! server's own variables from it before it runs the command.

use pandra_harness::{
    EnvValue, HeaderValue, LaunchError, LaunchFile, McpLaunchServer, McpLaunchTransport,
};
use serde_json::{Map, Value, json};

/// The permission bits of a wrapper: only the user runs it.
const WRAPPER_MODE: u32 = 0o700;

/// The wrapper of the `index`th server, in the run's private directory.
fn wrapper_name(index: usize) -> String {
    format!("mcp-{index}.sh")
}

/// The servers of a launch: what `session/new` gives `agy`, what a TUI's `mcp_config.json`
/// holds, and the wrappers its stdio servers run.
pub(crate) struct Servers {
    /// ACP's `mcpServers` array.
    pub(crate) acp: Value,
    /// `mcp_config.json`'s object, whose `mcpServers` holds each server by its name: a stdio
    /// server's `command`, `args`, and `env`, and a remote one's `serverUrl` and `headers`.
    pub(crate) file: Value,
    /// The wrappers to write, each named by [`wrapper_name`].
    pub(crate) wrappers: Vec<LaunchFile>,
}

/// `servers` as ACP's `mcpServers`, each wrapper's path given by `wrapper_path` from its name.
///
/// # Errors
///
/// [`LaunchError::Unsupported`] for a header read from a variable, which the run's checks refuse
/// for `agy` before it starts, and for a variable name a shell cannot export.
pub(crate) fn servers(
    servers: &[McpLaunchServer],
    wrapper_path: impl Fn(&str) -> String,
) -> Result<Servers, LaunchError> {
    let mut acp = Vec::new();
    let mut file = Map::new();
    let mut wrappers = Vec::new();
    for server in servers {
        let name = server.name.as_str();
        let entry = match &server.transport {
            McpLaunchTransport::Stdio { program, args, env } => {
                let refers = env
                    .iter()
                    .any(|(_, value)| matches!(value, EnvValue::Reference { .. }));
                let values: Vec<Value> = env
                    .iter()
                    .filter_map(|(name, value)| match value {
                        EnvValue::Text(text) => Some(json!({"name": name, "value": text})),
                        EnvValue::Reference { .. } => None,
                    })
                    .collect();
                let (command, args) = if refers {
                    let wrapper_file = wrapper_name(wrappers.len() + 1);
                    wrappers.push(LaunchFile {
                        contents: wrapper(program, args, env)?.into_bytes(),
                        path: wrapper_file.clone(),
                        mode: WRAPPER_MODE,
                    });
                    (wrapper_path(&wrapper_file), &[][..])
                } else {
                    (program.clone(), args.as_slice())
                };
                file.insert(
                    name.to_owned(),
                    json!({"command": command, "args": args, "env": by_name(&values)}),
                );
                json!({"name": name, "command": command, "args": args, "env": values})
            }
            McpLaunchTransport::Remote { url, headers, .. } => {
                let headers = headers
                    .iter()
                    .map(|(name, value)| match value {
                        HeaderValue::Text(text) | HeaderValue::Placeholder(text) => {
                            Ok(json!({"name": name, "value": text}))
                        }
                        HeaderValue::EnvReference { .. } => Err(LaunchError::Unsupported {
                            feature: "a header read from a variable",
                        }),
                    })
                    .collect::<Result<Vec<Value>, LaunchError>>()?;
                file.insert(
                    name.to_owned(),
                    json!({"serverUrl": url, "headers": by_name(&headers)}),
                );
                json!({"type": "http", "name": name, "url": url, "headers": headers})
            }
        };
        acp.push(entry);
    }
    Ok(Servers {
        acp: Value::Array(acp),
        file: json!({ "mcpServers": file }),
        wrappers,
    })
}

/// ACP's `[{"name": N, "value": V}]` as the object `{N: V}` that `mcp_config.json` takes.
fn by_name(pairs: &[Value]) -> Map<String, Value> {
    pairs
        .iter()
        .filter_map(|pair| Some((pair["name"].as_str()?.to_owned(), pair["value"].clone())))
        .collect()
}

/// The `/bin/sh` script that exports each of `env`'s variables, a reference from the variable it
/// names, and runs `program` with `args`, every word single-quoted.
fn wrapper(
    program: &str,
    args: &[String],
    env: &[(String, EnvValue)],
) -> Result<String, LaunchError> {
    let mut script = String::from("#!/bin/sh\n");
    for (name, value) in env {
        let value = match value {
            EnvValue::Text(text) if is_shell_name(name) => quoted(text),
            EnvValue::Reference { variable } if is_shell_name(name) && is_shell_name(variable) => {
                format!("\"${{{variable}}}\"")
            }
            _ => {
                return Err(LaunchError::Unsupported {
                    feature: "a variable name a shell cannot export",
                });
            }
        };
        for part in ["export ", name, "=", &value, "\n"] {
            script.push_str(part);
        }
    }
    script.push_str("exec");
    for word in std::iter::once(program).chain(args.iter().map(String::as_str)) {
        script.push(' ');
        script.push_str(&quoted(word));
    }
    script.push('\n');
    Ok(script)
}

/// `text` as one single-quoted shell word.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Whether `name` is a name `sh` can export.
fn is_shell_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}
