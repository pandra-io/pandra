//! The Agent Plugins compatibility view derived from a manifest (specification section 7).
//!
//! `plugin.json` and `mcp.json` are views for clients that load a directory as an Agent Plugin.
//! They are fully determined by the manifest, so a package either has none or has exactly the bytes
//! these functions return, and nothing in this crate reads them back as configuration.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::jcs::to_canonical_vec;
use crate::manifest::Manifest;
use crate::mcp::{
    Argument, Execution, Expanded, InputFields, KeyValue, McpServer, PackageExecution,
    RemoteExecution, Template, expand_package, expand_remote,
};

/// The `$schema` of `plugin.json`.
const PLUGIN_SCHEMA_URL: &str = "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json";

/// The `$schema` of `mcp.json`.
const MCP_SCHEMA_URL: &str = "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json";

/// The environment variable names the Agent Plugins 1.0.0 `mcp.json` schema forbids in a stdio
/// server's `env` (`propertyNames: {not: {enum: [...]}}`).
const RESERVED_ENV_NAMES: &[&str] = &["PLUGIN_ROOT", "PLUGIN_DATA"];

/// Returns the bytes of `plugin.json` for `manifest`.
///
/// It holds `$schema` and, when the manifest has them, `name`, `version`, `description`,
/// `homepage`, `repository`, `license`, and an `author` built from the first of `authors`.
pub fn plugin_json(manifest: &Manifest) -> Vec<u8> {
    let mut plugin = Map::new();
    plugin.insert("$schema".into(), PLUGIN_SCHEMA_URL.into());
    plugin.insert("name".into(), manifest.name.as_str().into());
    let copied = [
        ("version", &manifest.version),
        ("description", &manifest.description),
        ("homepage", &manifest.homepage),
        ("repository", &manifest.repository),
        ("license", &manifest.license),
    ];
    for (key, value) in copied {
        if let Some(value) = value {
            plugin.insert(key.into(), value.as_str().into());
        }
    }
    if let Some(author) = manifest.authors.first() {
        plugin.insert("author".into(), author_object(author));
    }
    serialize(&Value::Object(plugin))
}

/// Builds the `author` object from a `Name <email>` entry, or from any other entry as a name.
fn author_object(entry: &str) -> Value {
    let address = entry
        .strip_suffix('>')
        .and_then(|rest| rest.rsplit_once(" <"))
        .filter(|(name, email)| !name.is_empty() && !email.is_empty());
    match address {
        Some((name, email)) => json!({"email": email, "name": name}),
        None => json!({"name": entry}),
    }
}

/// Returns the bytes of `mcp.json` for `manifest`, or `None` when no server qualifies.
///
/// A server qualifies when its default method is supported and can be written with literal
/// values (section 7) and conforms to the Agent Plugins schema.
pub fn mcp_json(manifest: &Manifest) -> Option<Vec<u8>> {
    let servers: Map<String, Value> = manifest
        .mcp_servers
        .iter()
        .filter_map(|(name, server)| {
            let entry = server_entry(server)?;
            conforms(&entry).then(|| (name.to_string(), entry))
        })
        .collect();
    if servers.is_empty() {
        return None;
    }
    let document = json!({"$schema": MCP_SCHEMA_URL, "mcpServers": servers});
    Some(serialize(&document))
}

/// Reports whether `entry`, as [`server_entry`] writes it, conforms to the server definition of
/// the Agent Plugins 1.0.0 `mcp.json` schema.
///
/// The entries have the keys and types the schema gives a `stdio`, `streamable-http`, or `sse`
/// server, a runner as `command`, and an expanded URL as `url`, so the one constraint that can
/// fail is a reserved name in `env`.
fn conforms(entry: &Value) -> bool {
    entry
        .get("env")
        .and_then(Value::as_object)
        .is_none_or(|env| {
            !env.keys()
                .any(|name| RESERVED_ENV_NAMES.contains(&name.as_str()))
        })
}

/// Serializes `value` as canonical JSON.
fn serialize(value: &Value) -> Vec<u8> {
    to_canonical_vec(value).expect("a JSON value always serializes")
}

/// Writes the default method of `server` as an Agent Plugins server, or returns `None` when it is
/// unsupported or cannot be written with literal values.
fn server_entry(server: &McpServer) -> Option<Value> {
    let method = server.select(None).ok()?;
    let support = server.support_of(method);
    let entry = match support.execution()? {
        Execution::Package(package) => package_entry(package),
        Execution::Remote(remote) => remote_entry(remote),
        // An Agent Plugins client would run the code from a directory the view does not name.
        Execution::Bundle(_) => None,
    }?;
    // Agent Plugins clients expand `${...}` in these values, where the specification keeps it
    // literal text, so such a server cannot be expressed.
    (!has_expansion(&entry)).then_some(entry)
}

/// Reports whether a string in `value` contains `${`.
fn has_expansion(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains("${"),
        Value::Array(items) => items.iter().any(has_expansion),
        Value::Object(map) => map.values().any(has_expansion),
        _ => false,
    }
}

/// Reports whether `text` parses as a template that expands to the same text every time.
fn is_literal_text(text: &str) -> bool {
    Template::parse(text).is_ok_and(|template| template.is_literal())
}

/// Reports whether the author fixed the value to text that never changes.
fn is_literal(fields: &InputFields) -> bool {
    fields.value.as_deref().is_some_and(is_literal_text)
}

/// Writes a package method as a `stdio` server when every argument and environment variable has an
/// author-fixed value and none uses `${WORKSPACE}`.
fn package_entry(package: &PackageExecution) -> Option<Value> {
    let arguments_fixed = package
        .package_arguments()
        .iter()
        .all(|argument| match argument {
            Argument::Positional { fields, .. } | Argument::Named { fields, .. } => {
                is_literal(fields)
            }
        });
    let env_fixed = package
        .environment_variables()
        .iter()
        .all(|KeyValue { fields, .. }| is_literal(fields));
    if !arguments_fixed || !env_fixed {
        return None;
    }
    // No values are given: every input is already fixed, and the workspace is not used.
    let expanded = expand_package(package, &BTreeMap::new(), "").ok()?;
    let mut entry = json!({
        "type": "stdio",
        "command": expanded.program,
        "args": expanded.args,
    });
    let env = text_map(&expanded.env_vars)?;
    if !env.is_empty() {
        entry["env"] = Value::Object(env);
    }
    Some(entry)
}

/// Writes a remote method with a literal URL and literal headers.
fn remote_entry(remote: &RemoteExecution) -> Option<Value> {
    let headers_fixed = remote
        .headers()
        .iter()
        .all(|header| is_literal(&header.fields));
    if !is_literal_text(remote.url()) || !headers_fixed {
        return None;
    }
    let expanded = expand_remote(remote, &BTreeMap::new(), "").ok()?;
    let mut entry = json!({
        "type": remote.transport().as_str(),
        "url": expanded.url,
    });
    let headers = text_map(&expanded.headers)?;
    if !headers.is_empty() {
        entry["headers"] = Value::Object(headers);
    }
    Some(entry)
}

/// Turns expanded name and value pairs into a JSON object, or `None` when a value is not text.
fn text_map(pairs: &[(String, Expanded)]) -> Option<Map<String, Value>> {
    pairs
        .iter()
        .map(|(name, value)| Some((name.clone(), Value::String(value.to_text()?))))
        .collect()
}

#[cfg(test)]
mod tests;
