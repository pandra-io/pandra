//! `pandra config add` and `pandra config remove`: values added to a list key or removed from it,
//! each checked by the key's rule before anything is written.

use pandra_config::{
    ConfigEditor, EditError, Emptied, KeyKind, KeyPath, ListKind, Scope, check_list_value,
    string_list,
};
use pandra_package::Untrusted;
use pandra_protocol::{
    ConfigWriteDocument, ErrorCode, HarnessKind, HarnessRules, Identity, Issue, IssueCode,
    SCHEMA_VERSION, WriteAction,
};
use serde_json::json;
use toml_edit::{InlineTable, Value};

use super::nested::refuse_if_nested;
use super::set::{full_key, settable_kind};
use super::target;
use super::write::with_editor;
use crate::harness::registry::harness_rules;
use crate::remedy::config_command;
use crate::resolve::{identity_to_remove, stored_identity_of_reference, with_reference_steps};
use crate::{Context, OpError, Remediation};

/// What `pandra config add` adds or `pandra config remove` removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRequest {
    /// Where the key is: the root, an agent's table, or a target's.
    pub scope: Scope,
    /// The dotted key within the scope.
    pub key: String,
    /// The values, in order.
    pub values: Vec<String>,
}

/// Which of the two commands runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Add,
    Remove,
}

impl Change {
    fn verb(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
        }
    }

    /// How an agent's reference becomes its identity: an addition, as `config set`, needs the
    /// store to hold the agent; a removal, as `config unset`, takes any agent, so the settings of
    /// one the store no longer holds can go, and an absolute path that names nothing as written.
    fn identity_of(self) -> fn(&Context, &str) -> Result<Identity, OpError> {
        match self {
            Self::Add => stored_identity_of_reference,
            Self::Remove => identity_to_remove,
        }
    }
}

/// Adds each value the list at the key does not hold yet, in order; a target's `args` keeps
/// every value given, as the harness's arguments may repeat.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config`, for a key that is
/// not a dotted key, is unknown, or does not hold a list; `configuration_invalid` for a value the
/// key's rule refuses, an existing value that is not a list of strings, and a result that breaks
/// a rule; `agent_not_found` for an agent the store holds no package of; and the errors of
/// writing.
pub async fn config_add(
    cx: &Context,
    request: ListRequest,
) -> Result<ConfigWriteDocument, OpError> {
    change(cx, request, Change::Add).await
}

/// Removes every element of the list at the key equal to one of the values; a list left empty is
/// removed with its key, except an agent's `instruction-sources`, `skill-sources`, and
/// `preload-skills`, kept as `[]`.
///
/// # Errors
///
/// As [`config_add`], except that any agent is taken, held in the store or not, and an absolute
/// path that names nothing is taken as written.
pub async fn config_remove(
    cx: &Context,
    request: ListRequest,
) -> Result<ConfigWriteDocument, OpError> {
    change(cx, request, Change::Remove).await
}

async fn change(
    cx: &Context,
    request: ListRequest,
    change: Change,
) -> Result<ConfigWriteDocument, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    let full =
        full_key(cx, &request.scope, &request.key, change.identity_of()).map_err(|error| {
            with_reference_steps(error, |reference| {
                let mut args = vec![change.verb(), "--agent", reference, request.key.as_str()];
                args.extend(request.values.iter().map(String::as_str));
                config_command(cx, args)
            })
        })?;
    let shown = full.to_string();
    let kind = list_kind(cx, (&request, change), &full, &shown)?;
    let ((previous, value, changed), saved) = with_editor(cx, &[], |editor| {
        if let Scope::Target(name) = &request.scope
            && editor
                .get(&KeyPath::new(["targets", name.as_str()]))
                .is_none()
        {
            return Err(target::target_not_found(cx, name));
        }
        // A value `config remove` names is not in the result, so the whole file's validation
        // would never see it.
        let rules = target_rules(editor, &full);
        for value in &request.values {
            check_list_value(kind, value, rules.as_ref())
                .map_err(|reason| value_invalid(&shown, value, &reason))?;
        }
        let previous = editor.get_json(&full);
        let changed = edit(editor, &full, kind, &request.values, change)?;
        Ok((previous, editor.get_json(&full), changed))
    })
    .await?;
    let action = if !changed {
        WriteAction::Unchanged
    } else if value.is_none() {
        WriteAction::Unset
    } else {
        WriteAction::Set
    };
    Ok(ConfigWriteDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        file: saved.path.to_string_lossy().into_owned(),
        key: shown,
        action,
        previous,
        value,
        warnings: Vec::new(),
    })
}

/// Changes the list at `full` and returns whether anything changed.
fn edit(
    editor: &mut ConfigEditor,
    full: &KeyPath,
    kind: ListKind,
    values: &[String],
    change: Change,
) -> Result<bool, OpError> {
    let inherits =
        kind.inherits_in_agent() && matches!(full.segments(), [agents, ..] if agents == "agents");
    if inherits && editor.get(full).is_none() {
        // An agent's table without the list gets the one in `[defaults]`, so both commands start
        // from that.
        let leaf = full.segments().last().expect("a list key has a name");
        let current = strings(editor, &KeyPath::new(["defaults", leaf.as_str()]))?;
        let mut list = current.clone();
        match change {
            Change::Add => {
                for value in values {
                    if !list.contains(value) {
                        list.push(value.clone());
                    }
                }
            }
            Change::Remove => list.retain(|item| !values.contains(item)),
        }
        if list == current {
            return Ok(false);
        }
        editor.set(full, string_list(&list))?;
        return Ok(true);
    }
    // An agent's emptied list stays as `[]`, so it does not inherit `[defaults]`' again.
    let emptied = if inherits {
        Emptied::KeepList
    } else {
        Emptied::RemoveKey
    };
    let count = match change {
        Change::Add if kind == ListKind::Args => editor.push_strings(full, values)?,
        Change::Add => editor.append_strings(full, values)?,
        Change::Remove => editor.remove_strings(full, values, emptied)?,
    };
    Ok(count > 0)
}

/// The strings of the list at `key`; empty when the file has no such key.
///
/// # Errors
///
/// `configuration_invalid` when the key holds anything but a list of strings.
fn strings(editor: &ConfigEditor, key: &KeyPath) -> Result<Vec<String>, OpError> {
    let Some(item) = editor.get(key) else {
        return Ok(Vec::new());
    };
    item.as_array()
        .and_then(|array| {
            array
                .iter()
                .map(|value| value.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| {
            EditError::NotAList {
                key: key.to_string(),
            }
            .into()
        })
}

/// The rules of the harness of the target whose key `full` is, as the file names it.
fn target_rules(editor: &ConfigEditor, full: &KeyPath) -> Option<HarnessRules> {
    let [targets, name, ..] = full.segments() else {
        return None;
    };
    if targets != "targets" {
        return None;
    }
    let kind: HarnessKind = editor
        .get(&KeyPath::new(["targets", name.as_str(), "harness"]))?
        .as_str()?
        .parse()
        .ok()?;
    harness_rules().into_iter().find(|rules| rules.kind == kind)
}

/// The `configuration_invalid` error of a value the key's rule refuses.
fn value_invalid(shown: &str, value: &str, reason: &str) -> OpError {
    let message = format!(
        "\"{}\" cannot hold \"{}\": {reason}",
        Untrusted(shown),
        Untrusted(value)
    );
    OpError::new(ErrorCode::ConfigurationInvalid, message.clone()).with_issue(Issue {
        code: IssueCode::ValueInvalid,
        message,
        details: Some(json!({ "key": shown, "value": value })),
    })
}

/// The kind of list at `full`, or the usage error for a key that holds no list, with the step
/// that makes the same `change`.
fn list_kind(
    cx: &Context,
    (request, change): (&ListRequest, Change),
    full: &KeyPath,
    shown: &str,
) -> Result<ListKind, OpError> {
    // Every key that holds no list is a usage error, an unknown one included.
    let kind = settable_kind(full, shown).map_err(|error| {
        let object = error.to_error_object();
        object
            .issues
            .into_iter()
            .fold(OpError::usage(object.message), OpError::with_issue)
    })?;
    if let KeyKind::List(kind) = kind {
        return Ok(kind);
    }
    let usage = |message: String| OpError::new(ErrorCode::UsageError, message);
    if kind == KeyKind::HarnessSetting {
        return Err(usage(format!(
            "\"{}\" is a harness setting; write its whole list with `pandra config set` and a TOML list",
            Untrusted(shown)
        ))
        .with_remediation(Remediation {
            command: config_command(cx, ["set", shown, "[...]"]),
            needs_user: true,
            description: "set the whole list".to_owned(),
        }));
    }
    if matches!(full.segments(), [mcp, .., last] if mcp == "mcp" && last == "args") {
        return Err(usage(format!(
            "\"{}\" is a replacement's list; change it with `pandra config mcp set`",
            Untrusted(shown)
        )));
    }
    let scope = match &request.scope {
        Scope::Root => Vec::new(),
        Scope::Agent(reference) => vec!["--agent".to_owned(), reference.clone()],
        Scope::Target(name) => vec!["--target".to_owned(), name.clone()],
    };
    if kind == KeyKind::Token {
        return Err(usage(format!(
            "\"{}\" is a token's table; its list is \"{}.hosts\"",
            Untrusted(shown),
            Untrusted(shown)
        ))
        .with_remediations(token_hosts_step(cx, (request, change), full, scope)));
    }
    let mut args = vec!["set".to_owned()];
    args.extend(scope);
    args.push(request.key.clone());
    if request.values[0].starts_with('-') {
        args.push("--".to_owned());
    }
    args.push(request.values[0].clone());
    Err(
        usage(format!("\"{}\" holds one value", Untrusted(shown))).with_remediation(Remediation {
            command: config_command(cx, args),
            needs_user: false,
            description: "set the key".to_owned(),
        }),
    )
}

/// The step for `request`, a change of the token's table `full` itself, after `scope`, the
/// arguments of its scope: the same change of the table's `hosts`, or, for an addition to a table
/// the file does not have, the `config set` of the whole table with the values as its hosts, and
/// for a removal of every host the table has, the `config unset` of the token. `None` when a value
/// is no token's host, or the file or the table's `hosts` cannot be read, which the step would
/// fail on.
fn token_hosts_step(
    cx: &Context,
    (request, change): (&ListRequest, Change),
    full: &KeyPath,
    scope: Vec<String>,
) -> Option<Remediation> {
    if request
        .values
        .iter()
        .any(|value| check_list_value(ListKind::TokenHosts, value, None).is_err())
    {
        return None;
    }
    let verb = change.verb();
    // A file or a `hosts` that cannot be read gets no step, since the step would fail on it too.
    let editor =
        ConfigEditor::open_to_check(cx.require_config_file().ok()?, cx.dirs().home()).ok()?;
    let held = editor.get(full).is_some();
    if change == Change::Add && !held {
        let mut whole = InlineTable::new();
        whole.insert("secret", Value::from("SECRET"));
        whole.insert("hosts", Value::Array(request.values.iter().collect()));
        whole.fmt();
        let mut args = vec!["set".to_owned()];
        args.extend(scope);
        args.extend([request.key.clone(), whole.to_string()]);
        return Some(Remediation {
            command: config_command(cx, args),
            needs_user: true,
            description: "create the token's table with every required key".to_owned(),
        });
    }
    // A token keeps at least one host, so taking out every one it has removes the token.
    let hosts = strings(&editor, &full.join(&KeyPath::new(["hosts"]))).ok()?;
    if change == Change::Remove
        && held
        && !hosts.is_empty()
        && hosts.iter().all(|host| request.values.contains(host))
    {
        let mut args = vec!["unset".to_owned()];
        args.extend(scope);
        args.push(request.key.clone());
        return Some(Remediation {
            command: config_command(cx, args),
            needs_user: false,
            description: "remove the whole token, since a token keeps at least one host".to_owned(),
        });
    }
    let mut args = vec![verb.to_owned()];
    args.extend(scope);
    args.push(format!("{}.hosts", request.key));
    args.extend(request.values.iter().cloned());
    Some(Remediation {
        command: config_command(cx, args),
        needs_user: false,
        description: format!("{verb} the token's hosts"),
    })
}

/// The `pandra config add` step for `text` given whole to `config set` on a list of `kind`: the
/// same scope, key, and text, when the key's rule takes the text as one value (for a target's
/// lists, by its harness as the file names it); `None` otherwise.
pub(super) fn add_step(
    cx: &Context,
    (scope, key): (&Scope, &str),
    kind: ListKind,
    text: &str,
) -> Option<Remediation> {
    let rules = match scope {
        Scope::Target(name) => {
            let read = crate::config::load::load(cx).ok()?;
            let harness = read.configuration()?.targets.get(name)?.value.harness.value;
            harness_rules()
                .into_iter()
                .find(|rules| rules.kind == harness)
        }
        Scope::Root | Scope::Agent(_) => None,
    };
    check_list_value(kind, text, rules.as_ref()).ok()?;
    let mut args = vec!["add".to_owned()];
    match scope {
        Scope::Root => {}
        Scope::Agent(reference) => args.extend(["--agent".to_owned(), reference.clone()]),
        Scope::Target(name) => args.extend(["--target".to_owned(), name.clone()]),
    }
    args.push(key.to_owned());
    if text.starts_with('-') {
        args.push("--".to_owned());
    }
    args.push(text.to_owned());
    Some(Remediation {
        command: config_command(cx, args),
        needs_user: false,
        description: "add the value to it".to_owned(),
    })
}
