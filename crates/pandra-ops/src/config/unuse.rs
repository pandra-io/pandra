//! `pandra config target unuse` and `config mcp unuse`: the removals of what `config target use`
//! and `config mcp use` write.

use std::path::Path;

use pandra_config::{ConfigEditor, ConfigRead, Configuration, KeyPath};
use pandra_protocol::{ErrorCode, McpUnuseDocument, SCHEMA_VERSION, TargetUnuseDocument};

use super::load::{load_lenient, problem_error};
use super::nested::refuse_if_nested;
use super::set::edit_unset;
use super::write::{check_edit, with_editor};
use crate::remedy::{config_command, option_args};
use crate::resolve::{identity_of_reference, with_reference_steps};
use crate::{Context, OpError};

/// What `pandra config target unuse` removes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetUnuseRequest {
    /// `--agent`: the agent whose own target goes, or `None` for `defaults.target`.
    pub agent: Option<String>,
}

/// Removes `defaults.target`, or the `target` of the agent `--agent` names, with the tables that
/// leaves empty. Any identity is taken, and every absolute path as written, so the target of an
/// agent the store no longer holds, of a deleted project, or of a project's former path, now a link
/// elsewhere, can go. A key that is not set, or a configuration file that does not exist, changes
/// nothing and creates nothing.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config` and for a reference
/// that names no agent identity; `agent_not_found` for a relative path that names nothing;
/// `ambiguous_digest`; `configuration_invalid` for a key whose value is not a name and for a file
/// that still breaks a rule without the key; and the errors of writing.
pub async fn config_target_unuse(
    cx: &Context,
    request: TargetUnuseRequest,
) -> Result<TargetUnuseDocument, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    let (agent, key) = target_unuse_key(cx, &request)?;
    let removed = remove_name(cx, &key, |config| match &agent {
        Some(identity) => config
            .agents
            .get(identity)
            .is_some_and(|settings| settings.value.target.is_some()),
        None => config.defaults.target.is_some(),
    })
    .await?;
    Ok(TargetUnuseDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        agent,
        removed,
        warnings: Vec::new(),
    })
}

/// The agent's identity `config target unuse` takes, or `None` for the default, and the key it
/// removes.
///
/// # Errors
///
/// The errors of [`agent_identity`], each with the step that repeats the command.
fn target_unuse_key(
    cx: &Context,
    request: &TargetUnuseRequest,
) -> Result<(Option<String>, KeyPath), OpError> {
    let agent = request
        .agent
        .as_deref()
        .map(|reference| agent_identity(cx, reference))
        .transpose()
        .map_err(|error| {
            with_reference_steps(error, |reference| {
                config_command(cx, ["target", "unuse", "--agent", reference])
            })
        })?;
    let key = match &agent {
        Some(identity) => KeyPath::new(["agents", identity.as_str(), "target"]),
        None => KeyPath::new(["defaults", "target"]),
    };
    Ok((agent, key))
}

/// What `pandra config mcp unuse` removes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpUnuseRequest {
    /// `--agent`: the agent whose server the configuration is assigned to.
    pub agent: String,
    /// `--server`: the server, one segment of the key whatever characters it holds.
    pub server: String,
}

/// Removes the MCP configuration assigned to an agent's server, `agents."<identity>".mcp.<server>`,
/// and the server's allowance, with the tables that leaves empty, as `config unset` of the key
/// does. A server without an assignment changes nothing, its allowance included. The agent is
/// taken as [`config_target_unuse`] takes it.
///
/// # Errors
///
/// As [`config_target_unuse`].
pub async fn config_mcp_unuse(
    cx: &Context,
    request: McpUnuseRequest,
) -> Result<McpUnuseDocument, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    let server = request.server.as_str();
    let (agent, key) = mcp_unuse_key(cx, &request)?;
    let removed = remove_name(cx, &key, |config| {
        config
            .agents
            .get(&agent)
            .is_some_and(|settings| settings.value.mcp.contains_key(server))
    })
    .await?;
    Ok(McpUnuseDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        agent,
        removed,
        warnings: Vec::new(),
    })
}

/// The agent's identity `config mcp unuse` takes and the key it removes.
///
/// # Errors
///
/// As [`target_unuse_key`].
fn mcp_unuse_key(cx: &Context, request: &McpUnuseRequest) -> Result<(String, KeyPath), OpError> {
    let server = request.server.as_str();
    let agent = agent_identity(cx, &request.agent).map_err(|error| {
        with_reference_steps(error, |reference| {
            config_command(
                cx,
                ["mcp", "unuse", "--agent", reference]
                    .map(str::to_owned)
                    .into_iter()
                    .chain(option_args("--server", server)),
            )
        })
    })?;
    let key = KeyPath::new(["agents", agent.as_str(), "mcp", server]);
    Ok((agent, key))
}

/// The identity of the table `reference` names: an absolute path is that identity as written, so
/// the step a refused `remove` gives edits the table it names, also when the path is now a link to
/// another project's directory or the table is already gone; any other text is resolved as
/// [`identity_of_reference`] resolves it.
///
/// # Errors
///
/// The errors of [`identity_of_reference`].
fn agent_identity(cx: &Context, reference: &str) -> Result<String, OpError> {
    if Path::new(reference).is_absolute() {
        return Ok(reference.to_owned());
    }
    identity_of_reference(cx, reference).map(|identity| identity.to_string())
}

/// Removes `key`, whose value names a part, as `config unset` removes it, and returns the name it
/// held. A file that does not exist, or that `is_set` finds without the key, is left as it is
/// without the lock; a file that breaks a rule is edited as `config unset` edits it, so a key that
/// names a part the file no longer defines can go. The edit is checked before the lock, so a
/// refusal creates nothing.
async fn remove_name(
    cx: &Context,
    key: &KeyPath,
    is_set: impl FnOnce(&Configuration) -> bool,
) -> Result<Option<String>, OpError> {
    match load_lenient(cx) {
        Err(error) if error.code() == ErrorCode::ConfigurationNotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(ConfigRead::Missing) => return Ok(None),
        Ok(ConfigRead::Read(config)) if !is_set(&config) => return Ok(None),
        Ok(ConfigRead::Read(_) | ConfigRead::Unreadable(_)) => {}
    }
    if check_edit(cx, &[], |editor| unset_name(cx, editor, key))?.is_none() {
        return Ok(None);
    }
    let (removed, _) = with_editor(cx, &[], |editor| unset_name(cx, editor, key)).await?;
    Ok(removed)
}

/// Removes `key` from `editor` when it holds a name, and returns the name: the edit of
/// `config target unuse` and `config mcp unuse`.
///
/// # Errors
///
/// `configuration_invalid`, as `load` refuses the file, for a value that is not a name; and the
/// errors of [`edit_unset`].
fn unset_name(
    cx: &Context,
    editor: &mut ConfigEditor,
    key: &KeyPath,
) -> Result<Option<String>, OpError> {
    let Some(item) = editor.get(key) else {
        return Ok(None);
    };
    // The TOML item, not its JSON form, which gives a date or a float as text.
    let Some(name) = item.as_str() else {
        // Only a file that breaks the types of the configuration holds another value here.
        return match editor.validate() {
            Err(problem) => Err(problem_error(cx, &problem)),
            Ok(_) => Ok(None),
        };
    };
    let name = name.to_owned();
    edit_unset(cx, editor, key)?;
    Ok(Some(name))
}
