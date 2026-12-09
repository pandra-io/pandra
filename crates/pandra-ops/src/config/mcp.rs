//! `pandra config mcp set`, `use`, `list`, and `remove`: MCP configurations that give an agent's
//! server its input values, switch its method, or replace it, and the allowed-server record each
//! assignment writes after the user allows it (configuration.md, MCP configurations and Allowing
//! servers).

pub(crate) mod allowance;
mod check;
pub(crate) mod list;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use pandra_config::{
    ConfigEditor, Configuration, HeaderTemplate, KeyPath, Located, Location, McpConfiguration,
    Replacement, ServerChange, ValueSpec, string_list,
};
use pandra_mcp::{PackageKind, RemoteKind, compile_command};
use pandra_package::{EnvVarName, Manifest, McpServer, ServerName, Untrusted};
use pandra_protocol::{
    ErrorCode, Identity, McpRemoveDocument, McpSetDocument, McpUseDocument, PlannedMcpServer,
    SCHEMA_VERSION, SecretName, ShownMcp, WriteAction,
};

use super::absolute_path;
use super::load::force_step;
use super::nested::refuse_if_nested;
use super::part::remove_part;
use super::set::KeyOutcome;
use super::template::written_value;
use super::write::{trial, validated, with_editor};
use crate::agent::CodeCompared;
use crate::config::change::{ChangeOutcome, mcp_set};
use crate::mcp_registry::{VERSION, latest_version, version_step};
use crate::net::Net;
use crate::prompt::{Answer, ConfirmDefault, Framing, PartFraming, Question};
use crate::remedy::config_command;
use crate::run::grants::receive_rows;
use crate::run::mcp::{GrantState, PlannedServer, grant_of, planned_document};
use crate::{Context, Force, OpError, Remediation};

use allowance::AllowanceView;

pub(crate) use super::agent_package::{
    AgentPackage, agent_package, project_package, setup_package,
};
pub(crate) use check::check_configuration;
use list::{replacement_summary, shown_mcp, used_by};

/// What `pandra config mcp set` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSetRequest {
    /// The configuration's name.
    pub name: String,
    /// `--agent REF`.
    pub agent: String,
    /// `--server SERVER`, a server of the agent.
    pub server: String,
    /// `--secret INPUT=SECRET`, each in order.
    pub secrets: Vec<(String, SecretName)>,
    /// `--format INPUT=TEMPLATE`, each beside a `--secret` of the same input.
    pub formats: Vec<(String, HeaderTemplate)>,
    /// `--value INPUT=TEXT`, each in order.
    pub values: Vec<(String, String)>,
    /// `--method` or a replacement.
    pub change: Option<ServerChangeRequest>,
}

/// `--method` or a replacement, never both: the CLI builds it, and clap's `conflicts_with` keeps
/// the flags apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerChangeRequest {
    /// `--method ID`: a full id or a short form.
    Method(String),
    /// `--package`, `--url`, or `--command`.
    Replace(ReplacementRequest),
}

/// A replacement as the command line gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplacementRequest {
    /// `--package npm:NAME[@VERSION]` (or `pypi:`, `oci:`), with `--server-env` and `-- ARGS`.
    Package {
        /// The package type.
        kind: PackageKind,
        /// The package name; for `oci`, the image without its tag.
        name: String,
        /// The version, or `None` for the newest (npm and `PyPI` only).
        version: Option<String>,
        /// `--server-env NAME=VALUE`, each in order.
        env: Vec<(String, String)>,
        /// The arguments after `--`.
        args: Vec<String>,
    },
    /// `--url URL` with `--header` and `--transport`.
    Url {
        /// The URL template.
        url: String,
        /// The transport.
        transport: RemoteKind,
        /// `--header NAME=VALUE`, each in order.
        headers: Vec<(String, String)>,
    },
    /// `--command PROGRAM` with `--server-env` and `-- ARGS`.
    Command {
        /// The program: a name looked up on `PATH`, or a path.
        program: String,
        /// `--server-env NAME=VALUE`, each in order.
        env: Vec<(String, String)>,
        /// The arguments after `--`.
        args: Vec<String>,
    },
}

/// What `pandra config mcp use` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpUseRequest {
    /// The configuration.
    pub name: String,
    /// `--agent REF`.
    pub agent: String,
    /// `--server SERVER`.
    pub server: String,
}

/// The record a confirmation allows, and what it shows.
#[derive(Debug, Clone)]
pub(crate) struct Proposal {
    pub(crate) record: pandra_config::AllowedServer,
    pub(crate) view: AllowanceView,
}

/// Creates or updates an MCP configuration, assigns it to the agent's server, and allows the
/// server to receive it: the command is the consent, so it asks nothing.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config`, for a name that is
/// not a part name, a `--format` without its `--secret`, a literal for a secret input or a logical
/// secret for one that is not, and a method the server does not have; `mcp_server_unknown`;
/// `input_unknown` for an input the server does not declare or whose value its author fixes, and
/// for required inputs without a value; `configuration_invalid` for a secret that is not
/// defined, a value the input does not take, or a replacement that cannot run; and the errors of
/// finding the agent, looking up a package version, and writing.
pub async fn config_mcp_set(
    cx: &Context,
    request: McpSetRequest,
) -> Result<McpSetDocument, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    check_set_request(&request)?;
    let staged = stage_mcp(
        cx,
        &request.agent,
        &request.server,
        request.change.as_ref(),
        version_step_of(cx, &request),
    )
    .await?;
    let ((outcome, configuration, affected), saved) = with_editor(cx, &[], |editor| {
        edit_mcp_set(cx, editor, &request, &staged)
    })
    .await?;
    Ok(McpSetDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        configuration,
        agent: outcome.agent,
        server: outcome.server,
        lines: outcome.view.lines(),
        allowed: true,
        action: if saved.changed {
            WriteAction::Set
        } else {
            WriteAction::Unchanged
        },
        affected,
        warnings: Vec::new(),
    })
}

/// Assigns an existing MCP configuration to the agent's server, and allows the server to receive
/// it, asking nothing; run again to allow a server that changed.
///
/// # Errors
///
/// As [`config_mcp_set`], and `usage_error` for a configuration the file does not define.
pub async fn config_mcp_use(
    cx: &Context,
    request: McpUseRequest,
) -> Result<McpUseDocument, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    let staged = stage_mcp(cx, &request.agent, &request.server, None, None).await?;
    let ((outcome, previous), _) = with_editor(cx, &[], |editor| {
        edit_mcp_use(cx, editor, &request, &staged)
    })
    .await?;
    Ok(McpUseDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        configuration: request.name,
        agent: outcome.agent,
        server: outcome.server,
        lines: outcome.view.lines(),
        allowed: true,
        previous,
        warnings: Vec::new(),
    })
}

/// An agent's server as a `McpSet` or `McpUse` change stages it: the agent's identity, the
/// server of its package, and a requested method or replacement, resolved.
pub(crate) struct StagedMcp {
    identity: Identity,
    code: CodeCompared,
    server: (ServerName, McpServer),
    change: Option<ServerChange>,
}

impl StagedMcp {
    /// Whether it stages the server `server` of the agent whose identity reads `identity`.
    pub(crate) fn stages(&self, identity: &str, server: &str) -> bool {
        self.server.0.as_str() == server && self.identity.to_string() == identity
    }

    /// Whether `config` allows the server, assigned the configuration `name`, defined as
    /// `configuration`, as a run decides it: `config mcp use` accepts the configuration, and
    /// `record` matches what the server would receive.
    pub(crate) fn allowed_in(
        &self,
        cx: &Context,
        config: &Configuration,
        name: &str,
        configuration: &McpConfiguration,
        record: Option<&pandra_config::AllowedServer>,
    ) -> bool {
        let (server_name, package_server) = &self.server;
        check_configuration(
            cx,
            server_name,
            package_server,
            name,
            configuration,
            Some(config),
            self.code,
        )
        .is_ok_and(|(_, current)| matches!(grant_of(record, current), GrantState::Allowed))
    }
}

/// The allowance an `McpSet` or `McpUse` change wrote: the agent, the server as runs will use it,
/// the lines the allowance shows, and its record.
#[derive(Debug, Clone)]
pub struct McpOutcome {
    /// The agent's identity.
    pub agent: String,
    /// The server as runs will use it.
    pub server: PlannedMcpServer,
    /// What the server receives, as the allowance shows it.
    pub view: AllowanceView,
    /// The allowance record written, full values included.
    pub(crate) record: pandra_config::AllowedServer,
}

/// Refuses a name that is not a part name and a `--format` without its `--secret`.
///
/// # Errors
///
/// `usage_error` for each.
pub(crate) fn check_set_request(request: &McpSetRequest) -> Result<(), OpError> {
    super::check_part_name(&request.name, "an MCP configuration")?;
    for (input, _) in &request.formats {
        if !request.secrets.iter().any(|(secret, _)| secret == input) {
            return Err(OpError::new(
                ErrorCode::UsageError,
                format!(
                    "--format {0}=... needs --secret {0}=NAME in the same command",
                    Untrusted(input)
                ),
            ));
        }
    }
    Ok(())
}

/// The step of a `config mcp set` whose package without a version the public registry lacks:
/// the whole command with the version to give, left to the user since it allows the server.
fn version_step_of(cx: &Context, request: &McpSetRequest) -> Option<Remediation> {
    let mut copy = request.clone();
    let Some(ServerChangeRequest::Replace(ReplacementRequest::Package {
        version: version @ None,
        ..
    })) = &mut copy.change
    else {
        return None;
    };
    *version = Some(VERSION.to_owned());
    Some(Remediation {
        needs_user: true,
        ..version_step(config_command(cx, mcp_set(&copy)))
    })
}

/// Stages the server `server` of the agent `agent`: the agent's package, found or built, and
/// `change` resolved, a replacement's newest version looked up, with `not_found` as the step of
/// a package the registry lacks.
///
/// # Errors
///
/// The errors of finding the agent, `mcp_server_unknown`, and the errors of resolving `change`.
pub(crate) async fn stage_mcp(
    cx: &Context,
    agent: &str,
    server: &str,
    change: Option<&ServerChangeRequest>,
    not_found: Option<Remediation>,
) -> Result<StagedMcp, OpError> {
    let AgentPackage {
        identity,
        manifest,
        code,
        ..
    } = agent_package(cx, agent).await?;
    let server = server_of(&manifest, server)?;
    let change = match change {
        Some(change) => Some(server_change(cx, change, not_found).await?),
        None => None,
    };
    Ok(StagedMcp {
        identity,
        code,
        server,
        change,
    })
}

/// Stages the server `server` of a package already read: `identity` and its `manifest`, whose
/// bundled servers' code `code` says whether to compare, with no method or replacement requested.
///
/// # Errors
///
/// `mcp_server_unknown`.
pub(crate) fn stage_mcp_of(
    (identity, manifest, code): (&Identity, &Manifest, CodeCompared),
    server: &str,
) -> Result<StagedMcp, OpError> {
    Ok(StagedMcp {
        identity: identity.clone(),
        code,
        server: server_of(manifest, server)?,
        change: None,
    })
}

/// Writes the configuration `request` gives, merged into the file's, assigns it to the server,
/// and allows the server to receive it; the server is checked against the file as `editor`
/// holds it, so a secret an earlier change of the same edit defined counts.
///
/// # Errors
///
/// The errors [`check_configuration`] gives, and the errors of editing.
pub(crate) fn edit_mcp_set(
    cx: &Context,
    editor: &mut ConfigEditor,
    request: &McpSetRequest,
    staged: &StagedMcp,
) -> Result<(McpOutcome, ShownMcp, Vec<String>), OpError> {
    let StagedMcp {
        identity,
        server: (server_name, package_server),
        ..
    } = staged;
    let config = validated(cx, editor)?;
    let existing = config.mcp.get(&request.name);
    let change = staged.change.clone().or_else(|| {
        existing.and_then(|existing| existing.value.change.as_ref().map(|c| c.value.clone()))
    });
    let inputs = merged_inputs(existing.map(|existing| &existing.value), request);
    let configuration = in_memory(Some(&config), inputs, change);
    let (planned, record) = check_configuration(
        cx,
        server_name,
        package_server,
        &request.name,
        &configuration,
        Some(&config),
        staged.code,
    )?;
    let proposal = propose_allowance(identity, &planned, record, replacement_of(&configuration));
    let identity_text = identity.to_string();
    let edited = existing.is_none_or(|existing| !same_values(&existing.value, &configuration));
    let table = KeyPath::new(["mcp", request.name.as_str()]);
    for (input, spec) in &configuration.inputs {
        editor.set(
            &table.join(&KeyPath::new(["inputs", input.as_str()])),
            written_value(&spec.value),
        )?;
    }
    if request.change.is_some() {
        write_change(
            editor,
            &table,
            configuration.change.as_ref().map(|c| &c.value),
        )?;
    }
    // A server that needs no values still gets its part, which the assignment names.
    editor.insert_table(&table)?;
    assign(
        editor,
        &identity_text,
        &request.server,
        &request.name,
        &proposal,
    )?;
    let written = validated(cx, editor)?;
    let this = format!("{identity_text}:{}", request.server);
    // Other agents allow it again only when this edit changed what they were allowed.
    let affected: Vec<String> = used_by(&written, &request.name)
        .into_iter()
        .filter(|user| edited && *user != this)
        .collect();
    let outcome = McpOutcome {
        agent: identity_text,
        server: planned_document(&planned),
        view: proposal.view,
        record: proposal.record,
    };
    Ok((outcome, shown_mcp(&written, &request.name), affected))
}

/// Assigns the file's configuration `request` names to the server and allows the server to
/// receive it, checked against the file as `editor` holds it.
///
/// # Errors
///
/// `usage_error` for a configuration the file does not define, the errors
/// [`check_configuration`] gives, and the errors of editing.
pub(crate) fn edit_mcp_use(
    cx: &Context,
    editor: &mut ConfigEditor,
    request: &McpUseRequest,
    staged: &StagedMcp,
) -> Result<(McpOutcome, Option<String>), OpError> {
    let StagedMcp {
        identity,
        server: (server_name, package_server),
        ..
    } = staged;
    let config = validated(cx, editor)?;
    let configuration = config
        .mcp
        .get(&request.name)
        .ok_or_else(|| not_defined(cx, &request.name))?;
    let (planned, record) = check_configuration(
        cx,
        server_name,
        package_server,
        &request.name,
        &configuration.value,
        Some(&config),
        staged.code,
    )?;
    let proposal = propose_allowance(
        identity,
        &planned,
        record,
        replacement_of(&configuration.value),
    );
    let identity_text = identity.to_string();
    let key = KeyPath::new([
        "agents",
        identity_text.as_str(),
        "mcp",
        request.server.as_str(),
    ]);
    let previous = editor
        .get_json(&key)
        .and_then(|value| value.as_str().map(str::to_owned));
    assign(
        editor,
        &identity_text,
        &request.server,
        &request.name,
        &proposal,
    )?;
    let outcome = McpOutcome {
        agent: identity_text,
        server: planned_document(&planned),
        view: proposal.view,
        record: proposal.record,
    };
    Ok((outcome, previous))
}

/// Whether `config mcp use` would accept `request`'s configuration for its server on the file
/// as `editor` holds it: [`check_configuration`] gives no refusal.
///
/// # Errors
///
/// The errors of validating the file and `usage_error` for a configuration it does not define.
pub(crate) fn accepts(
    cx: &Context,
    editor: &ConfigEditor,
    request: &McpUseRequest,
    staged: &StagedMcp,
) -> Result<bool, OpError> {
    let config = validated(cx, editor)?;
    let configuration = config
        .mcp
        .get(&request.name)
        .ok_or_else(|| not_defined(cx, &request.name))?;
    let (server_name, package_server) = &staged.server;
    Ok(check_configuration(
        cx,
        server_name,
        package_server,
        &request.name,
        &configuration.value,
        Some(&config),
        staged.code,
    )
    .is_ok())
}

/// [`ConfigChange::McpUseWhenAccepted`](super::change::ConfigChange::McpUseWhenAccepted): what
/// [`edit_mcp_use`] writes when [`accepts`] holds on the file as `editor` holds it, and otherwise
/// the assignment alone, which leaves the server's record as it was.
///
/// # Errors
///
/// The errors of [`accepts`] and of editing.
pub(crate) fn edit_mcp_use_when_accepted(
    cx: &Context,
    editor: &mut ConfigEditor,
    request: &McpUseRequest,
    staged: &StagedMcp,
) -> Result<ChangeOutcome, OpError> {
    if accepts(cx, editor, request, staged)? {
        let (server, previous) = edit_mcp_use(cx, editor, request, staged)?;
        return Ok(ChangeOutcome::McpUse { server, previous });
    }
    let identity = staged.identity.to_string();
    let key = KeyPath::new(["agents", identity.as_str(), "mcp", request.server.as_str()]);
    let previous = editor.get_json(&key);
    editor.set(&key, toml_edit::Value::from(request.name.as_str()))?;
    Ok(ChangeOutcome::Set(KeyOutcome {
        key: key.to_string(),
        previous,
        value: Some(serde_json::Value::String(request.name.clone())),
    }))
}

/// Removes `[mcp.NAME]`, refused while an agent's server uses it unless `force` is
/// [`Force::Yes`], which unassigns each such server first. Returns the keys removed.
///
/// # Errors
///
/// `usage_error` for a configuration the file does not define, and `mcp_configuration_in_use`
/// while an agent's server uses it.
pub(crate) fn edit_mcp_rm(
    cx: &Context,
    editor: &mut ConfigEditor,
    name: &str,
    force: Force,
) -> Result<Vec<String>, OpError> {
    let config = validated(cx, editor)?;
    let users = users_of(&config, name)
        .into_iter()
        .map(|(identity, server)| {
            KeyPath::new(["agents".to_owned(), identity, "mcp".to_owned(), server])
        })
        .collect();
    remove_part(
        cx,
        editor,
        &KeyPath::new(["mcp", name]),
        force,
        users,
        |editor| refuse_users(cx, editor, &config, name),
    )?
    .ok_or_else(|| not_defined(cx, name))
}

/// Removes an MCP configuration, and with `force` unassigns each agent's server that uses it.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config` and for a
/// configuration the file does not define; `mcp_configuration_in_use` while an agent's server
/// uses it without `force`, with the command that removes it with `force`; and the errors of
/// writing.
pub async fn config_mcp_rm(
    cx: &Context,
    name: String,
    force: Force,
) -> Result<McpRemoveDocument, OpError> {
    refuse_if_nested(cx)?;
    let (unset, _) = with_editor(cx, &[], |editor| edit_mcp_rm(cx, editor, &name, force)).await?;
    Ok(McpRemoveDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        removed: name,
        unset,
        warnings: Vec::new(),
    })
}

/// `mcp_configuration_in_use` while an agent's server uses the configuration `name`, naming
/// every user, with the removal with `--force` as its step when a trial of it on `editor`, which
/// `config` was read from, would be saved. The refusal leaves the trial's changes in `editor`,
/// which no caller saves.
pub(crate) fn refuse_users(
    cx: &Context,
    editor: &mut ConfigEditor,
    config: &Configuration,
    name: &str,
) -> Result<(), OpError> {
    let users = users_of(config, name);
    if users.is_empty() {
        return Ok(());
    }
    let forced = trial(cx, editor, |editor| {
        edit_mcp_rm(cx, editor, name, Force::Yes)
    });
    Err(OpError::new(
        ErrorCode::McpConfigurationInUse,
        format!(
            "MCP configuration \"{}\" is used by {}; unassign it first",
            Untrusted(name),
            users
                .iter()
                .map(|(identity, server)| Untrusted(format!("{identity}:{server}")).to_string())
                .collect::<Vec<_>>()
                .join(", "),
        ),
    )
    .with_remediations(forced.ok().map(|()| force_step(cx, "mcp", name))))
}

/// The inputs of the configuration `existing`, if any, with the request's over them.
fn merged_inputs(
    existing: Option<&McpConfiguration>,
    request: &McpSetRequest,
) -> BTreeMap<String, ValueSpec> {
    let mut inputs: BTreeMap<String, ValueSpec> = existing.map_or_default(|existing| {
        existing
            .inputs
            .iter()
            .map(|(name, spec)| (name.clone(), spec.value.clone()))
            .collect()
    });
    let formats: BTreeMap<&String, &HeaderTemplate> = request
        .formats
        .iter()
        .map(|(input, format)| (input, format))
        .collect();
    for (input, secret) in &request.secrets {
        let spec = ValueSpec::Secret {
            name: secret.clone(),
            format: formats.get(input).map(|format| (*format).clone()),
        };
        inputs.insert(input.clone(), spec);
    }
    for (input, value) in &request.values {
        inputs.insert(input.clone(), ValueSpec::Literal(value.clone()));
    }
    inputs
}

/// The server `name` of `manifest`.
fn server_of(manifest: &Manifest, name: &str) -> Result<(ServerName, McpServer), OpError> {
    manifest
        .mcp_servers
        .iter()
        .find(|(server, _)| server.as_str() == name)
        .map(|(server, definition)| (server.clone(), definition.clone()))
        .ok_or_else(|| {
            let servers: Vec<String> = manifest
                .mcp_servers
                .keys()
                .map(|server| Untrusted(server.as_str()).to_string())
                .collect();
            OpError::new(
                ErrorCode::McpServerUnknown,
                format!(
                    "the agent has no MCP server \"{}\"; it has: {}",
                    Untrusted(name),
                    if servers.is_empty() {
                        "none".to_owned()
                    } else {
                        servers.join(", ")
                    }
                ),
            )
        })
}

/// The typed change a request asks for: a replacement's package version resolved, with
/// `not_found` as the step of a package the registry lacks, and a relative command made absolute
/// against the current directory.
async fn server_change(
    cx: &Context,
    change: &ServerChangeRequest,
    not_found: Option<Remediation>,
) -> Result<ServerChange, OpError> {
    let replacement = match change {
        ServerChangeRequest::Method(method) => return Ok(ServerChange::Method(method.clone())),
        ServerChangeRequest::Replace(replacement) => replacement,
    };
    let env_of = |env: &[(String, String)]| -> Result<Vec<(EnvVarName, String)>, OpError> {
        env.iter()
            .map(|(name, value)| {
                let name = name.parse::<EnvVarName>().map_err(|_| {
                    OpError::new(
                        ErrorCode::UsageError,
                        format!(
                            "\"{}\" is not an environment variable name",
                            Untrusted(name)
                        ),
                    )
                })?;
                Ok((name, value.clone()))
            })
            .collect()
    };
    Ok(ServerChange::Replace(match replacement {
        ReplacementRequest::Package {
            kind,
            name,
            version,
            env,
            args,
        } => {
            let version = match (version, kind) {
                (Some(version), _) => version.clone(),
                (None, PackageKind::Oci) => {
                    return Err(OpError::new(
                        ErrorCode::UsageError,
                        format!(
                            "oci:{0} needs a tag or digest, for example oci:{0}:1.2.0",
                            Untrusted(name)
                        ),
                    ));
                }
                (None, _) => latest_version(cx, &Net::new(cx), *kind, name, not_found).await?,
            };
            Replacement::Package {
                kind: *kind,
                name: name.clone(),
                version,
                args: args.clone(),
                env: env_of(env)?,
            }
        }
        ReplacementRequest::Url {
            url,
            transport,
            headers,
        } => Replacement::Remote {
            url: url.clone(),
            transport: *transport,
            headers: headers.clone(),
        },
        ReplacementRequest::Command { program, env, args } => {
            let program = if program.contains('/') {
                absolute_path(cx, Path::new(program))
                    .to_str()
                    .ok_or_else(|| {
                        OpError::new(ErrorCode::PathInvalid, "the command's path is not UTF-8")
                    })?
                    .to_owned()
            } else {
                program.clone()
            };
            let command = compile_command(&program, args, env).map_err(|error| {
                OpError::new(
                    ErrorCode::ConfigurationInvalid,
                    format!("the command cannot run: {error}"),
                )
            })?;
            Replacement::Command(command)
        }
    }))
}

/// The configuration a command would write, located in the file it goes to; its keys' lines are
/// not known yet and read as 0.
fn in_memory(
    config: Option<&Configuration>,
    inputs: BTreeMap<String, ValueSpec>,
    change: Option<ServerChange>,
) -> McpConfiguration {
    let at = Location {
        file: config.map_or_else(
            || Arc::from(Path::new("")),
            |config| Arc::from(config.path()),
        ),
        line: 0,
    };
    McpConfiguration {
        inputs: inputs
            .into_iter()
            .map(|(name, spec)| (name, Located::new(spec, at.clone())))
            .collect(),
        change: change.map(|change| Located::new(change, at)),
    }
}

/// Whether two configurations give the same values and change, wherever they are written.
pub(crate) fn same_values(one: &McpConfiguration, other: &McpConfiguration) -> bool {
    one.inputs.len() == other.inputs.len()
        && one
            .inputs
            .iter()
            .zip(&other.inputs)
            .all(|((a, x), (b, y))| a == b && x.value == y.value)
        && one.change.as_ref().map(|c| &c.value) == other.change.as_ref().map(|c| &c.value)
}

/// The record that allows `planned` for `agent`, and what the confirmation shows before
/// `Allow it?`.
pub(crate) fn propose_allowance(
    agent: &Identity,
    planned: &PlannedServer,
    record: pandra_config::AllowedServer,
    replacement: Option<&Replacement>,
) -> Proposal {
    Proposal {
        record,
        view: AllowanceView {
            server: Untrusted(planned.name.as_str()).to_string(),
            agent: Untrusted(agent.to_string()).to_string(),
            rows: receive_rows(planned),
            replaces: replacement
                .map(|replacement| Untrusted(replacement_summary(replacement)).to_string()),
        },
    }
}

/// Asks `Allow it?` after what `view` shows, on the terminal the guided setup runs on, framed with
/// `part`, the server's part of the walk. `--yes` does not answer it: `--yes` never allows a
/// server to receive values.
pub(crate) fn confirm(
    cx: &Context,
    view: &AllowanceView,
    part: Option<&Arc<PartFraming>>,
) -> Result<(), OpError> {
    let heading = view.heading();
    let question = Question::Confirm {
        message: format!("{heading}\n{}\nAllow it?", view.lines().join("\n")),
        default: ConfirmDefault::Yes,
    };
    let framing = Framing {
        part: part.map(Arc::clone),
        item: None,
        question: "Allow it?".to_owned(),
        refused: None,
        allowance: Some(view.clone()),
        placeholder: None,
    };
    if cx.prompter().ask_framed(&question, &framing)? == Answer::Yes {
        Ok(())
    } else {
        Err(OpError::new(ErrorCode::Interrupted, "nothing was written"))
    }
}

/// Writes `change` into the table at `table`: the keys of every other form and `method` go.
pub(crate) fn write_change(
    editor: &mut pandra_config::ConfigEditor,
    table: &KeyPath,
    change: Option<&ServerChange>,
) -> Result<(), OpError> {
    let key = |name: &str| table.join(&KeyPath::new([name]));
    for name in [
        "method",
        "package",
        "name",
        "version",
        "args",
        "env",
        "url",
        "transport",
        "headers",
        "command",
    ] {
        editor.remove(&key(name))?;
    }
    let text = |value: &str| toml_edit::Value::from(value);
    match change {
        None => {}
        Some(ServerChange::Method(method)) => editor.set(&key("method"), text(method))?,
        Some(ServerChange::Replace(Replacement::Package {
            kind,
            name,
            version,
            args,
            env,
        })) => {
            editor.set(&key("package"), text(kind.as_str()))?;
            editor.set(&key("name"), text(name))?;
            editor.set(&key("version"), text(version))?;
            if !args.is_empty() {
                editor.set(&key("args"), string_list(args))?;
            }
            for (name, value) in env {
                editor.set(
                    &table.join(&KeyPath::new(["env", name.as_str()])),
                    text(value),
                )?;
            }
        }
        Some(ServerChange::Replace(Replacement::Remote {
            url,
            transport,
            headers,
        })) => {
            editor.set(&key("url"), text(url))?;
            if *transport == RemoteKind::Sse {
                editor.set(&key("transport"), text("sse"))?;
            }
            for (name, value) in headers {
                editor.set(
                    &table.join(&KeyPath::new(["headers", name.as_str()])),
                    text(value),
                )?;
            }
        }
        Some(ServerChange::Replace(Replacement::Command(command))) => {
            editor.set(&key("command"), text(&command.program))?;
            if !command.args.is_empty() {
                editor.set(&key("args"), string_list(&command.args))?;
            }
            for (name, value) in &command.env {
                editor.set(
                    &table.join(&KeyPath::new(["env", name.as_str()])),
                    text(value),
                )?;
            }
        }
    }
    Ok(())
}

/// Assigns the configuration `name` to `server` of `identity`, and writes the proposal's record.
pub(crate) fn assign(
    editor: &mut pandra_config::ConfigEditor,
    identity: &str,
    server: &str,
    name: &str,
    proposal: &Proposal,
) -> Result<(), OpError> {
    editor.set(
        &KeyPath::new(["agents", identity, "mcp", server]),
        toml_edit::Value::from(name),
    )?;
    editor.set_allowed_server(identity, server, &proposal.record)?;
    Ok(())
}

/// The agents' servers that use the configuration `name`, each as its identity and server.
pub(crate) fn users_of(config: &Configuration, name: &str) -> Vec<(String, String)> {
    config
        .agents
        .iter()
        .flat_map(|(identity, agent)| {
            agent
                .value
                .mcp
                .iter()
                .filter(|(_, assigned)| assigned.value == name)
                .map(move |(server, _)| (identity.clone(), server.clone()))
        })
        .collect()
}

/// The replacement `configuration` makes, if any.
pub(crate) fn replacement_of(configuration: &McpConfiguration) -> Option<&Replacement> {
    match configuration.change.as_ref().map(|change| &change.value) {
        Some(ServerChange::Replace(replacement)) => Some(replacement),
        _ => None,
    }
}

/// The error of a configuration the file does not define.
pub(crate) fn not_defined(cx: &Context, name: &str) -> OpError {
    OpError::new(
        ErrorCode::UsageError,
        format!("MCP configuration \"{}\" is not defined", Untrusted(name)),
    )
    .with_remediation(Remediation {
        command: config_command(cx, ["mcp", "list"]),
        needs_user: false,
        description: "list the MCP configurations".to_owned(),
    })
}
