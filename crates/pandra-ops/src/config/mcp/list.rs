//! `pandra config mcp list`: the MCP configurations as the documents show them, each with the
//! agents' servers that use it.

use pandra_config::{Configuration, Replacement, ServerChange, ValueSpec};
use pandra_protocol::{
    InputSourceDocument, InputSourceKind, McpKindDocument, McpListDocument, SCHEMA_VERSION,
    ShownInput, ShownMcp,
};

use super::users_of;
use crate::config::load::load;
use crate::run::mcp::secret_document;
use crate::{Context, OpError};

/// Lists the MCP configurations by name, with the agents' servers that use them. No store is
/// read.
///
/// # Errors
///
/// `configuration_not_found` for a missing named file, and `configuration_invalid` for a file
/// that breaks a rule.
pub async fn config_mcp_ls(cx: &Context) -> Result<McpListDocument, OpError> {
    let read = load(cx)?;
    let mcp_configurations = read.configuration().map_or_default(|config| {
        config
            .mcp
            .keys()
            .map(|name| shown_mcp(config, name))
            .collect()
    });
    Ok(McpListDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        mcp_configurations,
        warnings: Vec::new(),
    })
}

/// The configuration `name` of `config` as the documents show it.
pub(super) fn shown_mcp(config: &Configuration, name: &str) -> ShownMcp {
    let located = &config.mcp[name];
    let configuration = &located.value;
    let (kind, method, replacement) = match configuration.change.as_ref().map(|c| &c.value) {
        None => (McpKindDocument::Values, None, None),
        Some(ServerChange::Method(method)) => (McpKindDocument::Method, Some(method.clone()), None),
        Some(ServerChange::Replace(replacement)) => (
            McpKindDocument::Replacement,
            None,
            Some(replacement_summary(replacement)),
        ),
    };
    ShownMcp {
        name: name.to_owned(),
        kind,
        method,
        replacement,
        inputs: configuration
            .inputs
            .iter()
            .map(|(input, spec)| ShownInput {
                name: input.clone(),
                source: match &spec.value {
                    ValueSpec::Literal(value) => InputSourceDocument {
                        kind: InputSourceKind::Literal,
                        value: Some(value.clone()),
                        secret: None,
                        store: None,
                        reference: None,
                        format: None,
                        delivery: None,
                        origin: None,
                    },
                    ValueSpec::Secret { name, format } => InputSourceDocument {
                        format: format.as_ref().map(|format| format.as_str().to_owned()),
                        ..secret_document(
                            name,
                            config.secret(name).map(|secret| &secret.value.source),
                        )
                    },
                },
            })
            .collect(),
        used_by: used_by(config, name),
        line: located.at.line,
    }
}

/// The agents' servers that use the configuration `name`, each `<identity>:<server>`.
pub(super) fn used_by(config: &Configuration, name: &str) -> Vec<String> {
    users_of(config, name)
        .into_iter()
        .map(|(identity, server)| format!("{identity}:{server}"))
        .collect()
}

/// What a replacement runs or connects to, in words: `the npm package @acme/slack-mcp 2.1.0`,
/// `the remote https://...`, or `the command /x/server stdio`.
pub(crate) fn replacement_summary(replacement: &Replacement) -> String {
    match replacement {
        Replacement::Package {
            kind,
            name,
            version,
            ..
        } => format!("the {} package {name} {version}", kind.as_str()),
        Replacement::Remote { url, .. } => format!("the remote {url}"),
        Replacement::Command(command) => format!(
            "the command {}",
            std::iter::once(command.program.as_str())
                .chain(command.args.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        ),
    }
}
