//! `pandra config set` and `pandra config unset`: one key, read by its kind.

use pandra_config::{
    ConfigEditor, KeyKind, KeyPath, KeyRule, Scope, is_known_key, parse_value, rule_for, scoped,
    secret_ref,
};
use pandra_package::Untrusted;
use pandra_protocol::{
    ConfigWriteDocument, ErrorCode, Identity, Issue, IssueCode, SCHEMA_VERSION, SecretName,
    WriteAction,
};
use serde_json::json;

use super::list::add_step;
use super::nested::refuse_if_nested;
use super::write::with_editor;
use super::{mcp, secret, target};
use crate::remedy::config_command;
use crate::resolve::{identity_to_remove, stored_identity_of_reference, with_reference_steps};
use crate::{Context, OpError};

/// What `pandra config set` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetRequest {
    /// Where the key is: the root, an agent's table, or a target's.
    pub scope: Scope,
    /// The dotted key within the scope.
    pub key: String,
    /// The value.
    pub value: SetValue,
}

/// The value of `pandra config set`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetValue {
    /// VALUE, read by the key's kind.
    Text(String),
    /// `--secret NAME`: `{ secret = NAME }`.
    Secret(SecretName),
}

/// What `pandra config unset` removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsetRequest {
    /// Where the key is.
    pub scope: Scope,
    /// The dotted key within the scope.
    pub key: String,
}

/// Sets one key of the configuration file, read by its kind.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config`, for a key that is
/// not a dotted key, for `[allowed-servers]`, and for `--secret` on a key that takes no secret;
/// `configuration_invalid` for an unknown key, a value of the wrong kind, and a result that breaks
/// a rule; `agent_not_found` for an agent the store holds no package of; and the errors of
/// writing.
pub async fn config_set(cx: &Context, request: SetRequest) -> Result<ConfigWriteDocument, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    let staged = stage_set(cx, &request)?;
    let (outcome, saved) = with_editor(cx, &staged.named, |editor| {
        edit_set(cx, editor, &request, &staged)
    })
    .await?;
    let action = if outcome.previous == outcome.value {
        WriteAction::Unchanged
    } else {
        WriteAction::Set
    };
    Ok(ConfigWriteDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        file: saved.path.to_string_lossy().into_owned(),
        key: outcome.key,
        action,
        previous: outcome.previous,
        value: outcome.value,
        warnings: Vec::new(),
    })
}

/// A `Set` change once its key is resolved and its value read by the key's kind.
pub(crate) struct StagedSet {
    full: KeyPath,
    kind: KeyKind,
    written: toml_edit::Value,
    /// The secret `--secret` names, whose step a refusal for an undefined secret gives.
    pub(crate) named: Vec<SecretName>,
}

/// What a `Set` or `Unset` change did to its key: the key from the root, with the values before
/// and after, as JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyOutcome {
    /// The key from the root of the file.
    pub key: String,
    /// The value before the change.
    pub previous: Option<serde_json::Value>,
    /// The value after it.
    pub value: Option<serde_json::Value>,
}

/// Resolves the key of `request`, an agent reference to the identity the store holds, and reads
/// the value by the key's kind.
///
/// # Errors
///
/// As [`config_set`], except nesting and writing.
pub(crate) fn stage_set(cx: &Context, request: &SetRequest) -> Result<StagedSet, OpError> {
    let full = full_key(
        cx,
        &request.scope,
        &request.key,
        stored_identity_of_reference,
    )
    .map_err(|error| {
        with_reference_steps(error, |reference| {
            let mut args = vec!["set", "--agent", reference];
            match &request.value {
                SetValue::Text(value) => args.extend([request.key.as_str(), value.as_str()]),
                SetValue::Secret(secret) => {
                    args.extend(["--secret", secret.as_str(), request.key.as_str()]);
                }
            }
            config_command(cx, args)
        })
    })?;
    let shown = full.to_string();
    let kind = settable_kind(&full, &shown)?;
    let named: Vec<SecretName> = match &request.value {
        SetValue::Secret(name) => vec![name.clone()],
        SetValue::Text(_) => Vec::new(),
    };
    let written = match &request.value {
        SetValue::Secret(name) if kind == KeyKind::SecretRefOrStr => {
            secret_ref(name.as_str(), None)
        }
        SetValue::Secret(_) => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                "--secret applies to env.* keys of a target or an agent",
            ));
        }
        SetValue::Text(text) => {
            let value = parse_value(kind, text).map_err(|expected| {
                let message = format!("\"{}\" must be {expected}", Untrusted(&shown));
                // A harness setting takes any TOML value, so one that does not parse is a
                // malformed argument rather than a value of the wrong kind.
                let code = if kind == KeyKind::HarnessSetting {
                    ErrorCode::UsageError
                } else {
                    ErrorCode::ConfigurationInvalid
                };
                let error = OpError::new(code, message.clone()).with_issue(Issue {
                    code: IssueCode::ValueInvalid,
                    message,
                    details: Some(json!({ "key": shown, "expected": expected })),
                });
                // Plain text that the list takes as one value is added with `config add`.
                let step = match kind {
                    KeyKind::List(list) => add_step(cx, (&request.scope, &request.key), list, text),
                    _ => None,
                };
                step.into_iter().fold(error, OpError::with_remediation)
            })?;
            if is_path_key(&full, text) {
                let absolute = crate::config::absolute_path(cx, std::path::Path::new(text));
                toml_edit::Value::from(absolute.to_string_lossy().as_ref())
            } else {
                value
            }
        }
    };
    Ok(StagedSet {
        full,
        kind,
        written,
        named,
    })
}

/// Sets the staged key.
///
/// # Errors
///
/// `target_not_found` for a key of a target the file does not define, and the errors of editing.
pub(crate) fn edit_set(
    cx: &Context,
    editor: &mut ConfigEditor,
    request: &SetRequest,
    staged: &StagedSet,
) -> Result<KeyOutcome, OpError> {
    // A key of a target the file lacks would create a target without its harness, which
    // validation would report as a broken line the file does not have yet.
    if let Scope::Target(name) = &request.scope
        && editor
            .get(&KeyPath::new(["targets", name.as_str()]))
            .is_none()
    {
        return Err(target::target_not_found(cx, name));
    }
    let previous = editor.get_json(&staged.full);
    // A token's table is replaced whole, in the place and form the file writes it.
    match (staged.kind, &staged.written) {
        (KeyKind::Token, toml_edit::Value::InlineTable(table)) => {
            editor.set_table(&staged.full, table.clone())?;
        }
        _ => editor.set(&staged.full, staged.written.clone())?,
    }
    Ok(KeyOutcome {
        key: staged.full.to_string(),
        previous,
        value: editor.get_json(&staged.full),
    })
}

/// The kind of value a key takes, or the error for a key `config set` does not write.
pub(super) fn settable_kind(full: &KeyPath, shown: &str) -> Result<KeyKind, OpError> {
    match rule_for(full) {
        KeyRule::AllowedServers => Err(OpError::new(
            ErrorCode::UsageError,
            "allowed-servers is written only by Pandra",
        )),
        KeyRule::Unknown => Err(unknown_key(shown)),
        KeyRule::Settable(kind) => Ok(kind),
    }
}

/// Removes one key of the configuration file, and the tables that leaves empty.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config`, for a key that is
/// not a dotted key, and for `[allowed-servers]`; `configuration_invalid` for a result that
/// breaks a rule; and the errors of writing.
pub async fn config_unset(
    cx: &Context,
    request: UnsetRequest,
) -> Result<ConfigWriteDocument, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    let full = stage_unset(cx, &request)?;
    let (outcome, saved) = with_editor(cx, &[], |editor| edit_unset(cx, editor, &full)).await?;
    Ok(ConfigWriteDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        file: saved.path.to_string_lossy().into_owned(),
        key: outcome.key,
        action: if outcome.previous.is_some() {
            WriteAction::Unset
        } else {
            WriteAction::Unchanged
        },
        previous: outcome.previous,
        value: None,
        warnings: Vec::new(),
    })
}

/// The key `request` removes, from the root; removing needs no package, so the settings of an
/// agent the store no longer holds can go, and an absolute path that names nothing is the
/// identity as written, so those of a deleted project can go too.
///
/// # Errors
///
/// `usage_error` for a key that is not a dotted key or a reference that names no agent identity.
pub(crate) fn stage_unset(cx: &Context, request: &UnsetRequest) -> Result<KeyPath, OpError> {
    full_key(cx, &request.scope, &request.key, identity_to_remove).map_err(|error| {
        with_reference_steps(error, |reference| {
            config_command(cx, ["unset", "--agent", reference, request.key.as_str()])
        })
    })
}

/// Removes `full` and the tables that leaves empty, except an MCP configuration's `[mcp.NAME]`,
/// which an input's removal keeps; an unassigned server's allowance goes too.
///
/// # Errors
///
/// `configuration_invalid` for a key no rule knows that the file does not hold, and the refusal of
/// a part others still use.
pub(crate) fn edit_unset(
    cx: &Context,
    editor: &mut ConfigEditor,
    full: &KeyPath,
) -> Result<KeyOutcome, OpError> {
    // An allowance may be removed: the next run records the server as it is then. Removing an
    // input or its format makes the server count as changed; removing a key the record needs
    // leaves one that allows nothing, which the next run replaces as if it were absent. Only
    // `config set` refuses its keys, since only Pandra writes one.
    let previous = editor.get_json(full);
    // A key no rule knows is a typo unless the file holds it, which unset then repairs.
    if previous.is_none() && !is_known_key(full) {
        return Err(unknown_key(&full.to_string()));
    }
    refuse_used_part(cx, editor, full)?;
    match full.segments() {
        // An MCP configuration's input goes inside its `[mcp.NAME]`, which stays, empty when the
        // input was its last, since an agent's server may still be assigned to it.
        [mcp, name, inputs, _] if mcp == "mcp" && inputs == "inputs" => {
            editor.remove_in_part(full, &KeyPath::new(["mcp", name.as_str()]))?;
        }
        _ => {
            editor.remove(full)?;
        }
    }
    // Unassigning a server's MCP configuration also takes back its permission.
    if let [agents, identity, mcp, server] = full.segments()
        && agents == "agents"
        && mcp == "mcp"
    {
        editor.remove_allowed_server(identity, server)?;
    }
    Ok(KeyOutcome {
        key: full.to_string(),
        previous,
        value: None,
    })
}

/// Removes each of `keys`, which name a part that a forced removal takes, as `config unset`
/// removes it, and returns each from the root of the file as `config unset` writes it.
pub(crate) fn unset_keys(
    cx: &Context,
    editor: &mut ConfigEditor,
    keys: &[KeyPath],
) -> Result<Vec<String>, OpError> {
    keys.iter()
        .map(|key| edit_unset(cx, editor, key).map(|outcome| outcome.key))
        .collect()
}

/// A whole target, secret, or MCP configuration that others still use is not removed, as its
/// `remove` refuses it, each use named with its line in the file and with the step that removes it
/// with `--force` when that would be saved. A file that breaks a rule as it is is left to the
/// validation after the removal, so that a broken part can still be removed.
fn refuse_used_part(cx: &Context, editor: &mut ConfigEditor, key: &KeyPath) -> Result<(), OpError> {
    let [part, name] = key.segments() else {
        return Ok(());
    };
    let Ok(config) = editor.validate() else {
        return Ok(());
    };
    match part.as_str() {
        "targets" => target::refuse_references(cx, editor, &config, name),
        "secrets" => SecretName::try_new(name).map_or(Ok(()), |name| {
            secret::refuse_references(cx, editor, &config, &name)
        }),
        "mcp" => mcp::refuse_users(cx, editor, &config, name),
        _ => Ok(()),
    }
}

/// The key from the root of the file, with an agent reference replaced by the identity
/// `identity_of` finds.
pub(super) fn full_key(
    cx: &Context,
    scope: &Scope,
    key: &str,
    identity_of: fn(&Context, &str) -> Result<Identity, OpError>,
) -> Result<KeyPath, OpError> {
    let key = KeyPath::parse(key).map_err(|error| {
        OpError::new(
            ErrorCode::UsageError,
            format!("\"{}\" is not a key: {error}", Untrusted(key)),
        )
    })?;
    let scope = match scope {
        Scope::Agent(reference) => Scope::Agent(identity_of(cx, reference)?.to_string()),
        other => other.clone(),
    };
    Ok(scoped(&scope, &key))
}

/// The refusal of `shown`, a key no rule knows.
fn unknown_key(shown: &str) -> OpError {
    let message = format!("unknown key \"{}\"", Untrusted(shown));
    OpError::new(ErrorCode::ConfigurationInvalid, message.clone()).with_issue(Issue {
        code: IssueCode::KeyUnknown,
        message,
        details: Some(json!({ "key": shown })),
    })
}

/// Whether `key` holds a path, which is written absolute as a path given on the command line
/// is; a `runners` value without `/` is a program name looked up on `PATH`.
fn is_path_key(key: &KeyPath, text: &str) -> bool {
    match key
        .segments()
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["fnox", "path"] | ["harnesses", _, "path"] | ["secrets", _, "file"] => true,
        ["runners", _] => text.contains('/'),
        _ => false,
    }
}
