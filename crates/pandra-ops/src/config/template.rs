//! Fitting saved MCP configurations for a server, and TOML formatting helpers that keep package
//! text escaped on one line.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use pandra_config::{
    AllowedServer, Configuration, McpConfiguration, ServerChange, ValueSpec, secret_ref,
};
use pandra_package::{Digest, InputDecl, McpServer};
use pandra_protocol::ErrorCode;
use pandra_state::Store;

use super::load::load;
use super::mcp::users_of;
use crate::run::mcp::{effective_server, packaged_inputs, secrecy_problems};
use crate::unreadable::{Reached, read_manifest};
use crate::{BuiltProject, Context, OpError};

/// The package an agent's tree shows: a stored revision, by its digest, or a local project's
/// build.
#[derive(Debug, Clone, Copy)]
pub enum ShownPackage<'a> {
    /// A revision in the store.
    Stored {
        /// The digest the store holds it under.
        digest: &'a Digest,
    },
    /// A local project's build, which the store does not hold.
    Built(&'a BuiltProject),
}

/// The saved MCP configurations that fit the server `server` of `package`, by name, as
/// `config setup` offers them for it; none for a server the package does not declare. A stored
/// revision is found by its digest, so two revisions of one agent whose servers declare different
/// inputs each get their own; only its manifest is read, as listings read it, since these are
/// choices a save checks again. A frontend calls it when it asks for the server's configuration.
///
/// # Errors
///
/// `agent_not_found` for a digest the store does not hold, the store's errors of reading the
/// manifest, and the errors of reading the configuration, but `configuration_not_found`.
pub fn fitting_mcp_configurations(
    cx: &Context,
    package: ShownPackage<'_>,
    server: &str,
) -> Result<Vec<String>, OpError> {
    let stored;
    let manifest = match package {
        ShownPackage::Stored { digest } => {
            let Some(found) = Store::read_only(cx.dirs()).package(digest)? else {
                return Err(OpError::new(
                    ErrorCode::AgentNotFound,
                    format!("the store holds no package {digest}"),
                ));
            };
            stored = read_manifest(cx, &found, Reached::Digest)?;
            &stored
        }
        ShownPackage::Built(built) => built.package.manifest(),
    };
    let Some(declared) = manifest
        .mcp_servers
        .iter()
        .find(|(name, _)| name.as_str() == server)
        .map(|(_, declared)| declared)
    else {
        return Ok(Vec::new());
    };
    let read = match load(cx) {
        Err(error) if error.code() == ErrorCode::ConfigurationNotFound => None,
        read => Some(read?),
    };
    let Some(config) = read.as_ref().and_then(|read| read.configuration()) else {
        return Ok(Vec::new());
    };
    Ok(fitting_names(declared, config)
        .into_iter()
        .map(str::to_owned)
        .collect())
}

/// The names of the saved configurations of `config` that fit `server`. The inputs of the
/// server's default method, and of each other packaged method a configuration names, are read
/// once each, without a copy of the server; a replacement's are built from its own table.
fn fitting_names<'a>(server: &McpServer, config: &'a Configuration) -> Vec<&'a str> {
    let mut packaged: BTreeMap<Option<&str>, Option<BTreeMap<String, InputDecl>>> = BTreeMap::new();
    let mut fitting = Vec::new();
    for (name, located) in &config.mcp {
        let configuration = &located.value;
        let fit = match configuration.change.as_ref().map(|change| &change.value) {
            Some(ServerChange::Replace(_)) => effective_server(server, Some(configuration))
                .is_ok_and(|effective| fits(&effective.inputs, configuration)),
            change => {
                let method = match change {
                    Some(ServerChange::Method(written)) => Some(written.as_str()),
                    _ => None,
                };
                packaged
                    .entry(method)
                    .or_insert_with(|| packaged_inputs(server, method).ok())
                    .as_ref()
                    .is_some_and(|inputs| fits(inputs, configuration))
            }
        };
        if fit {
            fitting.push(name.as_str());
        }
    }
    fitting
}

/// The saved MCP configurations that fit `server`, each with the agents that use it: the
/// configuration makes a server, sets only inputs that server declares and does not fix, gives
/// secret inputs logical secrets and no other input one, and sets every required input that has
/// no default.
pub(crate) fn fitting_configurations(
    server: &McpServer,
    config: Option<&Configuration>,
) -> Vec<(String, Vec<String>)> {
    let Some(config) = config else {
        return Vec::new();
    };
    fitting_names(server, config)
        .into_iter()
        .map(|name| {
            let mut users: Vec<String> = users_of(config, name)
                .into_iter()
                .map(|(identity, _)| identity)
                .collect();
            users.dedup();
            (name.to_owned(), users)
        })
        .collect()
}

/// Whether `configuration` fits a server method of `inputs`: it sets only inputs the method
/// declares and does not fix, with the secrecy each declares, and every required one without a
/// default.
fn fits(inputs: &BTreeMap<String, InputDecl>, configuration: &McpConfiguration) -> bool {
    let declared = |input: &String| inputs.get(input).is_some_and(|decl| decl.fixed.is_none());
    configuration.inputs.keys().all(declared)
        && secrecy_problems(
            inputs,
            configuration
                .inputs
                .iter()
                .map(|(input, spec)| (input, &spec.value)),
        )
        .is_empty()
        && inputs.iter().all(|(input, decl)| {
            !decl.is_required
                || decl.fixed.is_some()
                || decl.default.is_some()
                || configuration.inputs.contains_key(input)
        })
}

/// `name` as a TOML key: bare when it can be, else a basic string.
pub(crate) fn key(name: &str) -> String {
    if !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        name.to_owned()
    } else {
        basic_string(name)
    }
}

/// The value a configuration writes for `spec`.
pub(crate) fn written_value(spec: &ValueSpec) -> toml_edit::Value {
    match spec {
        ValueSpec::Literal(text) => toml_edit::Value::from(text.as_str()),
        ValueSpec::Secret { name, format } => secret_ref(name.as_str(), format.as_ref()),
    }
}

/// `spec` as TOML text to show, every character outside printable ASCII escaped.
pub(crate) fn shown_value(spec: &ValueSpec) -> String {
    match spec {
        ValueSpec::Literal(text) => basic_string(text),
        ValueSpec::Secret { .. } => written_value(spec).to_string(),
    }
}

/// `text` as a TOML basic string on one line: printable ASCII as it is, except the quote and the
/// backslash, and every other character escaped, so no package text can end a line or a comment,
/// or show as something else.
pub(crate) fn basic_string(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for c in text.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '\r' => quoted.push_str("\\r"),
            ' '..='~' => quoted.push(c),
            c if u32::from(c) <= 0xFFFF => {
                let _ = write!(quoted, "\\u{:04X}", u32::from(c));
            }
            c => {
                let _ = write!(quoted, "\\U{:08X}", u32::from(c));
            }
        }
    }
    quoted.push('"');
    quoted
}

/// The lines of the allowed-servers record `record` of `server` of the agent `identity`, as the
/// file holds them, with every string written as [`basic_string`] writes it: a package's argument
/// or URL can hold any character, and none reaches the terminal raw.
pub(crate) fn record_lines(identity: &str, server: &str, record: &AllowedServer) -> Vec<String> {
    std::iter::once(format!(
        "[allowed-servers.{}.{}]",
        key(identity),
        key(server)
    ))
    .chain(
        record
            .to_written()
            .into_iter()
            .map(|(record_key, value)| format!("{record_key} = {}", shown_toml(&value))),
    )
    .collect()
}

/// `value` as TOML on one line, each string a [`basic_string`].
fn shown_toml(value: &toml_edit::Value) -> String {
    match value {
        toml_edit::Value::String(text) => basic_string(text.value()),
        toml_edit::Value::Array(items) => format!(
            "[{}]",
            items.iter().map(shown_toml).collect::<Vec<_>>().join(", ")
        ),
        toml_edit::Value::InlineTable(table) => format!(
            "{{ {} }}",
            table
                .iter()
                .map(|(name, item)| format!("{} = {}", key(name), shown_toml(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => other.to_string().trim().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use pandra_config::{AllowedDestination, AllowedServer};

    use super::record_lines;

    #[test]
    fn record_lines_escape_what_a_package_chose() {
        let record = AllowedServer {
            inputs: std::collections::BTreeMap::new(),
            destination: AllowedDestination::Method {
                id: "npm:@acme/notes".into(),
                arguments: vec!["a\u{9b}b".to_owned(), "\u{202e}x".to_owned()],
            },
        };

        assert_eq!(
            record_lines("ghcr.io/acme/reporter", "notes", &record),
            [
                r#"[allowed-servers."ghcr.io/acme/reporter".notes]"#,
                r#"method = "npm:@acme/notes""#,
                r#"args = ["a\u009Bb", "\u202Ex"]"#,
            ]
        );
    }
}
