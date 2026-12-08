//! The settings an agent's removal leaves in the configuration: its table in `[agents]` and its
//! records in `[allowed-servers]`, which `agent remove` names once nothing of the agent that
//! `agent list` lists is left.

use pandra_config::{ConfigEditor, ConfigPath, Configuration, KeyPath, Scope, parse_text};
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{AgentEntry, AgentRemoveDocument, CommandLine, ErrorCode, RemovedReference};
use pandra_state::Force;

use super::remove::{AgentRemoveRequest, agent_rm_writing, failed};
use super::{ListScope, agent_ls};
use crate::config::apply::{
    ApplyMode, ApplyOutcome, Expected, Reviewed, apply_staged, changed, held_edit,
};
use crate::config::change::{ConfigChange, stage_local};
use crate::config::load::load_lenient;
use crate::config::nested::{Invocation, invocation, refuse_if_nested};
use crate::config::set::UnsetRequest;
use crate::config::write::with_editor_then;
use crate::remedy::config_command;
use crate::{Context, OpError, Remediation};

/// The settings the configuration file holds for an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsLeft {
    /// The agent's identity.
    pub identity: String,
    /// The file's name, such as `config.toml`.
    pub file: String,
    /// The keys of its tables the file holds: `agents."ID"`, `allowed-servers."ID"`, or both.
    pub keys: Vec<String>,
    /// A `pandra config unset KEY` for each key, on the file the command used.
    pub commands: Vec<CommandLine>,
    /// Whether the command ran inside an agent, which cannot run `commands`.
    pub invocation: Invocation,
}

impl SettingsLeft {
    /// The changes that remove the settings: an unset of each of [`Self::keys`].
    #[must_use]
    pub fn unsets(&self) -> Vec<ConfigChange> {
        self.keys
            .iter()
            .map(|key| {
                ConfigChange::Unset(UnsetRequest {
                    scope: Scope::Root,
                    key: key.clone(),
                })
            })
            .collect()
    }
}

/// The settings the configuration file holds for `identity`, or `None` when it holds neither
/// its table in `[agents]` nor its records in `[allowed-servers]`, or the command reads no
/// configuration. A file that cannot be read holds none that can be named.
///
/// # Errors
///
/// An error of reading the file.
pub fn agent_settings(cx: &Context, identity: &str) -> Result<Option<SettingsLeft>, OpError> {
    let (Some(path), read) = (cx.config_path(), load_lenient(cx)?) else {
        return Ok(None);
    };
    Ok(read
        .configuration()
        .and_then(|config| settings_in(cx, path, config, identity)))
}

/// The settings `config`, read from `path`, holds for `identity`, as [`agent_settings`] gives
/// them.
fn settings_in(
    cx: &Context,
    path: &ConfigPath,
    config: &Configuration,
    identity: &str,
) -> Option<SettingsLeft> {
    let keys: Vec<String> = [
        ("agents", config.agents.contains_key(identity)),
        (
            "allowed-servers",
            config.allowed_servers.contains_key(identity),
        ),
    ]
    .into_iter()
    .filter(|(_, held)| *held)
    .map(|(table, _)| KeyPath::new([table, identity]).to_string())
    .collect();
    if keys.is_empty() {
        return None;
    }
    Some(SettingsLeft {
        identity: identity.to_owned(),
        file: path
            .path()
            .file_name()
            .map_or_default(|name| name.to_string_lossy().into_owned()),
        commands: keys
            .iter()
            .map(|key| config_command(cx, ["unset", key.as_str()]))
            .collect(),
        keys,
        invocation: invocation(cx),
    })
}

/// How many times [`check_settings_removal`] reads a file that changes under its check.
const CHECKS: usize = 3;

/// Checks the removal of the settings of `settings`' agent with the settings the file holds as
/// the check reads it: the keys come from a read of the file, and the check is held to that
/// text, so the preview, and a save held to it, remove what that text names. A file that changed
/// between the two reads is refused before any agent's package is read, and read again. A text
/// that names none of the agent's settings, or that cannot be read, keeps `settings`, whose check
/// says what it finds.
///
/// # Errors
///
/// The errors of [`config_apply`](crate::config_apply), and `configuration_changed` for a file
/// that changed under each of three checks.
pub async fn check_settings_removal(
    cx: &Context,
    mut settings: SettingsLeft,
) -> (SettingsLeft, Result<ApplyOutcome, OpError>) {
    for _ in 0..CHECKS {
        let text = match read_text(cx) {
            Ok(text) => text,
            Err(error) => return (settings, Err(error)),
        };
        if let Some(path) = cx.config_path()
            && let Ok(config) = parse_text(path.path(), &text, cx.dirs().home())
            && let Some(read) = settings_in(cx, path, &config, &settings.identity)
        {
            settings = read;
        }
        let changes = settings.unsets();
        let staged = match changes
            .iter()
            .map(|change| stage_local(cx, change))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(staged) => staged,
            Err(error) => return (settings, Err(error)),
        };
        let expected = Expected {
            text: Some(&text),
            ..Expected::default()
        };
        match apply_staged(cx, &changes, &staged, ApplyMode::Check, expected).await {
            Err(error) if error.code() == ErrorCode::ConfigurationChanged => {}
            checked => return (settings, checked),
        }
    }
    (
        settings,
        Err(changed(
            "the configuration file kept changing while it was read; try again",
        )),
    )
}

/// The configuration file's text, as a check reads it.
fn read_text(cx: &Context) -> Result<String, OpError> {
    refuse_if_nested(cx)?;
    let path = cx.require_config_file()?;
    Ok(ConfigEditor::open_to_check(path, cx.dirs().home())?
        .original()
        .to_owned())
}

/// Whether no entry of `identity` among `entries`, every entry `agent_ls` gives, holds a
/// reference or local name other than those in `removed`.
pub fn leaves_identity(entries: &[AgentEntry], identity: &str, removed: &[&str]) -> bool {
    !entries
        .iter()
        .filter(|entry| entry.agent == identity)
        .flat_map(|entry| &entry.references)
        .any(|held| !removed.contains(&held.reference.as_str()))
}

/// After a removal of `removed`, the settings of each identity among them that `agent list` no
/// longer lists, in the order of `removed`.
///
/// # Errors
///
/// An error of listing the store or of reading the configuration file.
pub async fn settings_left(
    cx: &Context,
    removed: &[RemovedReference],
) -> Result<Vec<SettingsLeft>, OpError> {
    let entries = agent_ls(cx, ListScope::Held).await?.agents;
    let references: Vec<&str> = removed.iter().map(|item| item.reference.as_str()).collect();
    let mut identities: Vec<&str> = Vec::new();
    for item in removed {
        if !identities.contains(&item.agent.as_str()) {
            identities.push(&item.agent);
        }
    }
    let mut left = Vec::new();
    for identity in identities {
        if leaves_identity(&entries, identity, &references)
            && let Some(settings) = agent_settings(cx, identity)?
        {
            left.push(settings);
        }
    }
    Ok(left)
}

/// Removes `reference` as `agent remove` does, with `force`, and the tables of `settings` in one
/// edit, under the configuration's lock from the comparison of the file with `reviewed`, the
/// check of unsetting each of `settings.keys`, through the removal and the save: a file changed
/// since the check removes nothing, and a refused removal saves nothing.
///
/// # Errors
///
/// `nested_refused` in a nested invocation, `configuration_changed` for a file that is not the
/// one `reviewed` read, the errors of the edit and of `agent_rm`, and, for a save that fails
/// after the removal, `agent_rm`'s form of an error after a removal: the removed references in
/// its details, the message `removed REFERENCE; its settings stay in FILE`, and the commands of
/// `settings` as its steps.
pub async fn remove_with_settings(
    cx: &Context,
    reference: &str,
    force: Force,
    settings: &SettingsLeft,
    reviewed: &Reviewed,
) -> Result<AgentRemoveDocument, OpError> {
    refuse_if_nested(cx)?;
    let changes = settings.unsets();
    let staged = changes
        .iter()
        .map(|change| stage_local(cx, change))
        .collect::<Result<Vec<_>, _>>()?;
    // What the removal reported, for a save that fails after it.
    let mut done: Option<AgentRemoveDocument> = None;
    let saved = with_editor_then(
        cx,
        &[],
        |editor| {
            held_edit(
                cx,
                editor,
                &changes,
                &staged,
                Expected::of(reviewed),
                |_, _, _| {},
            )
        },
        async || {
            // Its writes stay counted through the save, so a closing console waits for both.
            let (document, writes) = agent_rm_writing(
                cx,
                AgentRemoveRequest {
                    references: vec![reference.to_owned()],
                    force,
                },
            )
            .await?;
            done = Some(document.clone());
            Ok((document, writes))
        },
    )
    .await;
    match (saved, done) {
        (Ok((_, (document, _writes), _)), _) => Ok(document),
        (Err(error), Some(document)) => {
            let stay = OpError::new(
                error.code(),
                format!(
                    "removed {}; its settings stay in {}: {error}",
                    Untrusted(reference),
                    Escaped(&settings.file)
                ),
            )
            .with_remediations(settings.commands.iter().map(|command| Remediation {
                command: command.clone(),
                needs_user: false,
                description: "remove the agent's settings".to_owned(),
            }));
            Err(failed(vec![stay], &document.removed, document.warnings))
        }
        (Err(error), None) => Err(error),
    }
}
