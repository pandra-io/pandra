//! A `config` write as a change that a list of changes can apply beside others in one edit: its
//! staging (the reads that depend on neither the file nor a secret value), its registration read
//! before the configuration lock, its edit against the file as the earlier changes left it, and
//! its keychain write under the lock after the whole file is validated.

use pandra_config::{ConfigEditor, KeyPath};
use pandra_package::Untrusted;
use pandra_protocol::{
    ErrorCode, HarnessKind, Issue, SecretName, ShownMcp, ShownSecret, ShownTarget, StoredValue,
};
use pandra_secrets::{Secrets, ValueSource};

use super::check_part_name;
use super::mcp::{
    McpOutcome, McpSetRequest, McpUseRequest, StagedMcp, check_set_request, edit_mcp_rm,
    edit_mcp_set, edit_mcp_use, edit_mcp_use_when_accepted, not_defined, stage_mcp,
};
use super::secret::{
    SecretRead, SecretSetRequest, edit_secret, edit_secret_rm, read_secret, stage_secret,
    store_secret,
};
use super::secret_keychain::RemovedItem;
use super::set::{
    KeyOutcome, SetRequest, StagedSet, UnsetRequest, edit_set, edit_unset, stage_set, stage_unset,
};
use super::target::{
    StagedTarget, TargetRemoveRequest, TargetSetRequest, TargetUseRequest, edit_staged_target,
    edit_target_rm, edit_target_use, stage_target, stage_target_use, target_not_found,
};
use crate::harness::pin::{UseRequest, check_use, edit_unuse, edit_use};
use crate::{Context, Force, OpError};

mod command;

pub(crate) use command::mcp_set;

/// One write of a `config` command, or of `harness use` or `unuse`, as a list of changes applies it. A frontend asks its questions
/// first, so a change carries every answer: a new target names its harness, a secret its store.
/// Its `Debug` prints no value: [`SecretInput`](super::secret::SecretInput) prints only which
/// input it is.
#[derive(Debug)]
pub enum ConfigChange {
    /// `config secret set`.
    SecretSet(SecretSetRequest),
    /// `config secret remove`, with or without `--force`.
    SecretRemove(SecretName, Force),
    /// `config target set`.
    TargetSet(TargetSetRequest),
    /// `config target use`.
    TargetUse(TargetUseRequest),
    /// `config target remove`.
    TargetRemove(TargetRemoveRequest),
    /// `config mcp set`.
    McpSet(McpSetRequest),
    /// `config mcp use`.
    McpUse(McpUseRequest),
    /// `config mcp use` when it would accept the server on the file as the earlier changes leave
    /// it; otherwise the assignment alone, as `config set --agent AGENT mcp.SERVER NAME` writes
    /// it, which leaves the server's record as it was, so a run asks again.
    McpUseWhenAccepted(McpUseRequest),
    /// `config mcp remove`, with or without `--force`.
    McpRemove(String, Force),
    /// `config set`.
    Set(SetRequest),
    /// `config unset`.
    Unset(UnsetRequest),
    /// `harness use`: a pin of an installation, which replaces the other pin key.
    HarnessUse(UseRequest),
    /// `harness unuse`: the pin of the harness removed.
    HarnessUnuse(HarnessKind),
    /// A copy of the part `from` under the name `to`, every key and comment, so a later change of
    /// `to` merges into a full copy.
    Copy {
        /// The kind of part.
        part: PartKind,
        /// The part copied.
        from: String,
        /// The new part's name.
        to: String,
    },
}

/// The kind of part a [`ConfigChange::Copy`] copies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartKind {
    /// A target, `[targets.NAME]`.
    Target,
    /// An MCP configuration, `[mcp.NAME]`, copied for the agent's server that will use it.
    Mcp {
        /// The agent reference.
        agent: String,
        /// The agent's server.
        server: String,
    },
}

/// What a change wrote, read from the file as the edit left it.
#[derive(Debug, Clone)]
pub enum ChangeOutcome {
    /// The secret as registered.
    SecretSet(ShownSecret),
    /// The secret was removed, with each key that named it, which the removal unset.
    SecretRemove {
        /// The keys unset, from the root of the file.
        unset: Vec<String>,
        /// The keychain item the removal leaves, which a save deletes after the file.
        item: RemovedItem,
    },
    /// The target as written, and whether the change created it.
    TargetSet {
        /// Whether the target is new.
        created: bool,
        /// The target as written; for a check, as the whole list leaves it.
        target: ShownTarget,
    },
    /// The target became a default.
    TargetUse {
        /// The agent's identity, or `None` for every run's default.
        agent: Option<String>,
        /// The target it replaced.
        previous: Option<String>,
    },
    /// The target was removed, with each key that named it, which the removal unset.
    TargetRemove {
        /// The keys unset, from the root of the file.
        unset: Vec<String>,
    },
    /// The configuration as written, assigned to the server and allowed.
    McpSet {
        /// The allowance.
        server: McpOutcome,
        /// The configuration as written.
        configuration: ShownMcp,
        /// The other agents' servers that allow it again, since the change changed it.
        affected: Vec<String>,
    },
    /// The configuration assigned to the server and allowed.
    McpUse {
        /// The allowance.
        server: McpOutcome,
        /// The configuration the server used before.
        previous: Option<String>,
    },
    /// The configuration was removed, with each key that named it, which the removal unset.
    McpRemove {
        /// The keys unset, from the root of the file.
        unset: Vec<String>,
    },
    /// The key as set.
    Set(KeyOutcome),
    /// The key as removed.
    Unset(KeyOutcome),
    /// The harness's pin was written or removed.
    HarnessPin,
    /// The part was copied.
    Copy,
}

/// A change once staged. No `Debug`: a target's credential can hold a typed value.
pub(crate) enum Staged {
    /// A change that needs nothing staged.
    Nothing,
    /// The source a secret is registered with.
    Secret(ValueSource),
    /// A target's credential.
    Target(StagedTarget),
    /// The identity of the agent a target becomes the default of.
    TargetUse(Option<String>),
    /// An agent's server.
    Mcp(StagedMcp),
    /// A key and its value.
    Set(StagedSet),
    /// A key to remove.
    Unset(KeyPath),
}

/// What a change read before the lock. No `Debug`: it can hold a value.
pub(crate) enum Read {
    /// Nothing.
    Nothing,
    /// A secret's keychain item or source.
    Secret(SecretRead),
}

/// Stages `change`: an agent's package for `McpSet`, `McpUse`, and `McpUseWhenAccepted`, a replacement's version, an
/// agent reference's identity, a key and its value read by the key's kind. It asks nothing.
///
/// # Errors
///
/// `usage_error` for a change that misses an answer, such as a secret without its store, and the
/// errors each command gives before it locks the file.
pub(crate) async fn stage(cx: &Context, change: &ConfigChange) -> Result<Staged, OpError> {
    Ok(match change {
        ConfigChange::McpSet(request) => {
            check_set_request(request)?;
            Staged::Mcp(
                stage_mcp(
                    cx,
                    &request.agent,
                    &request.server,
                    request.change.as_ref(),
                    None,
                )
                .await?,
            )
        }
        ConfigChange::McpUse(request) | ConfigChange::McpUseWhenAccepted(request) => {
            Staged::Mcp(stage_mcp(cx, &request.agent, &request.server, None, None).await?)
        }
        other => stage_local(cx, other)?,
    })
}

/// [`stage`] of a change that reads no agent's package: every change but `McpSet`, `McpUse`, and
/// `McpUseWhenAccepted`.
///
/// # Errors
///
/// As [`stage`]; `usage_error` for `McpSet`, `McpUse`, and `McpUseWhenAccepted`.
pub(crate) fn stage_local(cx: &Context, change: &ConfigChange) -> Result<Staged, OpError> {
    Ok(match change {
        ConfigChange::SecretSet(request) => Staged::Secret(stage_secret(request)?),
        ConfigChange::TargetSet(request) => Staged::Target(stage_target(request)?),
        ConfigChange::TargetUse(request) => Staged::TargetUse(stage_target_use(cx, request)?),
        ConfigChange::Set(request) => Staged::Set(stage_set(cx, request)?),
        ConfigChange::Unset(request) => Staged::Unset(stage_unset(cx, request)?),
        ConfigChange::Copy { part, to, .. } => {
            check_part_name(to, noun(part))?;
            Staged::Nothing
        }
        ConfigChange::HarnessUse(request) => {
            check_use(request)?;
            Staged::Nothing
        }
        ConfigChange::SecretRemove(..)
        | ConfigChange::TargetRemove(_)
        | ConfigChange::McpRemove(..)
        | ConfigChange::HarnessUnuse(_) => Staged::Nothing,
        ConfigChange::McpSet(_) | ConfigChange::McpUse(_) | ConfigChange::McpUseWhenAccepted(_) => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                "an MCP configuration's change is staged with its agent's package",
            ));
        }
    })
}

/// The secrets a change's own flags name, whose step a refusal for an undefined secret gives.
pub(crate) fn named(staged: &Staged) -> &[SecretName] {
    match staged {
        Staged::Target(target) => &target.named,
        Staged::Set(set) => &set.named,
        _ => &[],
    }
}

/// The registration read of a change, before the lock: a `SecretSet`'s keychain item or source,
/// once. Nothing for other changes: a listed `TargetSet` names a secret the list or the file
/// defines.
///
/// # Errors
///
/// The errors of reading the keychain and the source.
pub(crate) async fn read(
    cx: &Context,
    secrets: &Secrets,
    change: &ConfigChange,
    staged: &Staged,
) -> Result<Read, OpError> {
    Ok(match (change, staged) {
        (ConfigChange::SecretSet(request), Staged::Secret(source)) => {
            Read::Secret(read_secret(cx, secrets, request, source).await?)
        }
        _ => Read::Nothing,
    })
}

/// The warning a change's read gave, such as a variable that is not set here.
pub(crate) fn warning(read: &Read) -> Option<&Issue> {
    match read {
        Read::Secret(SecretRead::Registered { warning, .. }) => warning.as_ref(),
        _ => None,
    }
}

/// Applies `change` to `editor`, as the earlier changes of the list left it.
///
/// # Errors
///
/// The errors each command's edit gives.
pub(crate) fn edit(
    cx: &Context,
    editor: &mut ConfigEditor,
    change: &ConfigChange,
    staged: &Staged,
) -> Result<ChangeOutcome, OpError> {
    Ok(match (change, staged) {
        (ConfigChange::SecretSet(request), Staged::Secret(source)) => {
            ChangeOutcome::SecretSet(edit_secret(cx, editor, request, source)?)
        }
        (ConfigChange::SecretRemove(name, force), _) => {
            let (unset, item) = edit_secret_rm(cx, editor, name, *force)?;
            ChangeOutcome::SecretRemove { unset, item }
        }
        (ConfigChange::TargetSet(request), Staged::Target(target)) => {
            let (created, target) = edit_staged_target(cx, editor, request, target)?;
            ChangeOutcome::TargetSet { created, target }
        }
        (ConfigChange::TargetUse(request), Staged::TargetUse(agent)) => {
            let previous = edit_target_use(cx, editor, request, agent.as_deref())?;
            ChangeOutcome::TargetUse {
                agent: agent.clone(),
                previous,
            }
        }
        (ConfigChange::TargetRemove(request), _) => {
            let unset = edit_target_rm(cx, editor, &request.name, request.force)?;
            ChangeOutcome::TargetRemove { unset }
        }
        (ConfigChange::McpSet(request), Staged::Mcp(mcp)) => {
            let (server, configuration, affected) = edit_mcp_set(cx, editor, request, mcp)?;
            ChangeOutcome::McpSet {
                server,
                configuration,
                affected,
            }
        }
        (ConfigChange::McpUse(request), Staged::Mcp(mcp)) => {
            let (server, previous) = edit_mcp_use(cx, editor, request, mcp)?;
            ChangeOutcome::McpUse { server, previous }
        }
        (ConfigChange::McpUseWhenAccepted(request), Staged::Mcp(mcp)) => {
            edit_mcp_use_when_accepted(cx, editor, request, mcp)?
        }
        (ConfigChange::McpRemove(name, force), _) => {
            let unset = edit_mcp_rm(cx, editor, name, *force)?;
            ChangeOutcome::McpRemove { unset }
        }
        (ConfigChange::Set(request), Staged::Set(set)) => {
            ChangeOutcome::Set(edit_set(cx, editor, request, set)?)
        }
        (ConfigChange::Unset(_), Staged::Unset(full)) => {
            ChangeOutcome::Unset(edit_unset(cx, editor, full)?)
        }
        (ConfigChange::HarnessUse(request), _) => {
            edit_use(editor, request)?;
            ChangeOutcome::HarnessPin
        }
        (ConfigChange::HarnessUnuse(harness), _) => {
            edit_unuse(editor, *harness)?;
            ChangeOutcome::HarnessPin
        }
        (ConfigChange::Copy { part, from, to }, _) => {
            edit_copy(cx, editor, part, from, to)?;
            ChangeOutcome::Copy
        }
        _ => unreachable!("each change is staged by its own arm"),
    })
}

/// The keychain write a change's read calls for, under the lock after the validation: a
/// `SecretSet`'s value. Returns what was stored.
///
/// # Errors
///
/// The errors of writing the keychain.
pub(crate) async fn store(
    secrets: &Secrets,
    change: &ConfigChange,
    staged: &Staged,
    read: &Read,
) -> Result<Option<StoredValue>, OpError> {
    match (change, staged, read) {
        (ConfigChange::SecretSet(request), _, Read::Secret(read)) => {
            store_secret(secrets, request, read).await
        }
        _ => Ok(None),
    }
}

/// The noun of a part in a message.
fn noun(part: &PartKind) -> &'static str {
    match part {
        PartKind::Target => "a target",
        PartKind::Mcp { .. } => "an MCP configuration",
    }
}

/// Copies `[targets.FROM]` or `[mcp.FROM]` whole to the new name.
fn edit_copy(
    cx: &Context,
    editor: &mut ConfigEditor,
    part: &PartKind,
    from: &str,
    to: &str,
) -> Result<(), OpError> {
    let (section, kind) = match part {
        PartKind::Target => ("targets", "target"),
        PartKind::Mcp { .. } => ("mcp", "MCP configuration"),
    };
    let target = KeyPath::new([section, to]);
    if editor.get(&target).is_some() {
        return Err(OpError::new(
            ErrorCode::UsageError,
            format!("{kind} \"{}\" is already defined", Untrusted(to)),
        ));
    }
    if !editor.copy_table(&KeyPath::new([section, from]), &target)? {
        return Err(match part {
            PartKind::Target => target_not_found(cx, from),
            PartKind::Mcp { .. } => not_defined(cx, from),
        });
    }
    Ok(())
}
