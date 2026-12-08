//! What the answers of `pandra config setup AGENT` write, as a list of changes (configuration.md,
//! Setting up an agent): each server's MCP configuration and the secrets its new values define,
//! the variables, and the target, a new one with its credential. The setup saves the list with
//! `config_apply`, and a frontend checks it first for its save screen.

use std::collections::BTreeMap;

use pandra_config::{AllowedServer, Scope};
use pandra_package::{Manifest, ServerName};
use pandra_protocol::{
    CredentialMethod, ErrorCode, Identity, Issue, SCHEMA_VERSION, SecretName, SetupDocument,
    SetupTarget, ValueOriginKind,
};
use pandra_secrets::SecretValue;

use super::apply::{ApplyMode, ApplyOutcome, Expected, Reviewed, apply_staged};
use super::change::ConfigChange;
use super::change::{Staged, stage_local};
use super::mcp::{McpSetRequest, McpUseRequest};
use super::mcp::{agent_package, stage_mcp_of};
use super::secret::{Replace, SecretInput, SecretSetRequest, StoreChoice};
use super::secret_source::store_choice;
use super::set::{SetRequest, SetValue, UnsetRequest};
use super::setup::{Chosen, saved_but_not_installed};
use super::setup_target::{NewTarget, Resolved, TargetChoice};
use super::target::TargetUseRequest;
use crate::agent::CodeCompared;
use crate::harness::install_newest;
use crate::remedy::config_command;
use crate::run::input_prompt::{NewSecret, Prompted};
use crate::run::mcp::InputValueSource;
use crate::{Context, OpError, Remediation};

/// The answers of a setup, every question asked and every new secret's name settled, with
/// nothing written. No value is shown by its `Debug`.
pub struct SetupAnswers {
    /// The agent as the user named it, which every change names.
    pub(crate) reference: String,
    /// The agent's identity.
    pub(crate) identity: String,
    /// The package the questions read, which the save stages its servers from.
    pub(crate) package: (Identity, Manifest),
    /// Whether the records compare a bundled server's code.
    pub(crate) code: CodeCompared,
    /// Whether the agent declares MCP servers or variables.
    pub(crate) needs_values: bool,
    pub(crate) chosen: BTreeMap<ServerName, Chosen>,
    pub(crate) skipped: Vec<ServerName>,
    /// The answers of the new values, typed values held under their settled names.
    pub(crate) prompted: Prompted,
    pub(crate) variables: Vec<(String, String)>,
    pub(crate) target: TargetChoice,
    /// A new target's credential, its name settled and its source read.
    pub(crate) credential: Option<(&'static CredentialMethod, Resolved)>,
    /// `defaults.target` of the file as the questions read it.
    pub(crate) default_target: Option<String>,
    /// The warnings the setup gives whatever is saved, such as a secret variable not set.
    pub(crate) warnings: Vec<Issue>,
}

/// Names the agent, the servers, and the target, never a value.
impl std::fmt::Debug for SetupAnswers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupAnswers")
            .field("reference", &self.reference)
            .field("servers", &self.chosen.keys().collect::<Vec<_>>())
            .field("skipped", &self.skipped)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

/// The changes `answers` make, in the order they apply: for each server, a saved MCP configuration
/// as `McpUse`, new values as a `SecretSet` for each secret they define (a typed value given, a
/// source already read) then `McpSet`; the variables as `Set` in the agent's table; and the target
/// as `TargetUse`, an `Unset` of the agent's `target` for the default, or a new target's secret,
/// `TargetSet`, its credential's keys, and `TargetUse`.
#[must_use]
pub(crate) fn setup_changes(answers: &SetupAnswers) -> Vec<ConfigChange> {
    let reference = &answers.reference;
    let mut changes = server_changes(reference, &answers.chosen, &answers.prompted);
    changes.extend(variable_changes(reference, &answers.variables));
    let credential = answers
        .credential
        .as_ref()
        .map(|(method, resolved)| (*method, resolved));
    changes.extend(target_changes(reference, &answers.target, credential));
    changes
}

/// The changes that set the agent's variables.
pub(crate) fn variable_changes(
    reference: &str,
    variables: &[(String, String)],
) -> Vec<ConfigChange> {
    variables
        .iter()
        .map(|(var, value)| {
            ConfigChange::Set(SetRequest {
                scope: Scope::Agent(reference.to_owned()),
                key: format!("env.{var}"),
                value: SetValue::Text(value.clone()),
            })
        })
        .collect()
}

/// The changes of each server's choice.
pub(crate) fn server_changes(
    reference: &str,
    chosen: &BTreeMap<ServerName, Chosen>,
    prompted: &Prompted,
) -> Vec<ConfigChange> {
    let mut changes = Vec::new();
    for (server_name, choice) in chosen {
        let server = server_name.as_str().to_owned();
        let planned = match choice {
            Chosen::Saved { name, .. } => {
                changes.push(ConfigChange::McpUse(McpUseRequest {
                    name: name.clone(),
                    agent: reference.to_owned(),
                    server,
                }));
                continue;
            }
            Chosen::New { server, .. } => server,
        };
        let (Some(saves), Some(answers)) = (
            prompted.saves.get(server_name),
            prompted.inputs.get(server_name),
        ) else {
            continue;
        };
        let mut request = McpSetRequest {
            name: planned.configuration.clone().unwrap_or_default(),
            agent: reference.to_owned(),
            server,
            secrets: Vec::new(),
            formats: Vec::new(),
            values: Vec::new(),
            change: None,
        };
        for (input, source) in answers {
            // An answer that is not saved is for one run only.
            let Some(new_secret) = saves.get(input) else {
                continue;
            };
            match source {
                InputValueSource::Literal { value, .. } => {
                    request.values.push((input.clone(), value.clone()));
                }
                InputValueSource::Provided { name, format } => {
                    request.secrets.push((input.clone(), name.clone()));
                    if let Some(format) = format {
                        request.formats.push((input.clone(), format.clone()));
                    }
                    if let Some(new) = new_secret {
                        changes.push(new_input_secret(name, new, prompted));
                    }
                }
                _ => {}
            }
        }
        changes.push(ConfigChange::McpSet(request));
    }
    changes
}

/// The `SecretSet` of a secret an answer defines: a typed value given to the keychain, or a
/// source the questions already read.
fn new_input_secret(name: &SecretName, new: &NewSecret, prompted: &Prompted) -> ConfigChange {
    let (store, input) = match new {
        NewSecret::Keychain => (
            StoreChoice::Keychain,
            prompted
                .provided
                .get(name)
                .map_or(SecretInput::Prompt, |value| SecretInput::Given(copy(value))),
        ),
        NewSecret::Source(source) => (
            store_choice(source),
            SecretInput::AlreadyRead {
                length: None,
                warning: None,
            },
        ),
    };
    ConfigChange::SecretSet(SecretSetRequest {
        name: name.clone(),
        store: Some(store),
        replace: Replace::No,
        input,
    })
}

/// A copy of `value`, wiped when dropped as the value is: each list a frontend checks or saves
/// holds its own.
pub(crate) fn copy(value: &SecretValue) -> SecretValue {
    SecretValue::new(value.expose().to_owned())
}

/// The changes of the target choice: the agent's `target`, and for a new target its credential
/// secret, the target, and its credential's keys, as `config target set` writes them.
pub(crate) fn target_changes(
    reference: &str,
    target: &TargetChoice,
    credential: Option<(&'static CredentialMethod, &Resolved)>,
) -> Vec<ConfigChange> {
    let use_target = |name: &str| {
        ConfigChange::TargetUse(TargetUseRequest {
            name: name.to_owned(),
            agent: Some(reference.to_owned()),
        })
    };
    let new = match target {
        TargetChoice::Named(name) => return vec![use_target(name)],
        // The agent follows `defaults.target` from now on, also after it changes.
        TargetChoice::Default => {
            return vec![ConfigChange::Unset(UnsetRequest {
                scope: Scope::Agent(reference.to_owned()),
                key: "target".to_owned(),
            })];
        }
        TargetChoice::Kept(_) => return Vec::new(),
        TargetChoice::New(new) => new,
    };
    let mut changes = Vec::new();
    let mut request = new.request.clone();
    // The credential's keys follow the target's own, as `config target set` writes them; its
    // method is the one the question chose, which `--login` alone may not tell apart.
    let base_url = request.base_url.take();
    request.login = None;
    request.secret = None;
    let secret = credential.map(|(method, resolved)| {
        let name = match resolved {
            Resolved::Named(name) => name,
            Resolved::Source {
                name,
                source,
                warning,
            } => {
                changes.push(ConfigChange::SecretSet(SecretSetRequest {
                    name: name.clone(),
                    store: Some(store_choice(source)),
                    replace: Replace::No,
                    input: SecretInput::AlreadyRead {
                        length: None,
                        warning: warning.clone(),
                    },
                }));
                name
            }
            Resolved::Typed { name, value } => {
                changes.push(ConfigChange::SecretSet(SecretSetRequest {
                    name: name.clone(),
                    store: Some(StoreChoice::Keychain),
                    replace: Replace::No,
                    input: SecretInput::Given(copy(value)),
                }));
                name
            }
        };
        (method, name)
    });
    let table = Scope::Target(request.name.clone());
    changes.push(ConfigChange::TargetSet(request));
    if let Some((method, name)) = secret {
        // The base URL first: a gateway's token is refused without it, in the commands shown too.
        if let (Some(url), Some(variable)) = (base_url, method.base_url_variable) {
            changes.push(ConfigChange::Set(SetRequest {
                scope: table.clone(),
                key: format!("env.{variable}"),
                value: SetValue::Text(url),
            }));
        }
        changes.push(ConfigChange::Set(SetRequest {
            scope: table,
            key: format!("env.{}", method.variable),
            value: SetValue::Secret(name.clone()),
        }));
    }
    changes.push(use_target(&new.request.name));
    changes
}

/// Checks the changes `answers` make, as `config_apply` checks a list, held to the allowances
/// the setup's questions showed: the preview a frontend shows before [`finish_setup`].
///
/// # Errors
///
/// The errors of `config_apply`'s check, and `configuration_changed` when an MCP server would now
/// receive other values than its question showed.
pub async fn check_setup(cx: &Context, answers: &SetupAnswers) -> Result<ApplyOutcome, OpError> {
    apply_answers(cx, answers, ApplyMode::Check, None).await
}

/// The changes of `answers` staged from the package the questions read, then applied in `mode`,
/// held to the records the questions showed and, for a save, to `reviewed`.
async fn apply_answers(
    cx: &Context,
    answers: &SetupAnswers,
    mode: ApplyMode,
    reviewed: Option<&Reviewed>,
) -> Result<ApplyOutcome, OpError> {
    let changes = setup_changes(answers);
    let (identity, manifest) = &answers.package;
    // A stored reference that moved since the questions, as a pull of a newer revision moves a
    // tag, may give its servers other destinations than the answers allowed: the walk is asked
    // again. A project is not built a second time; its package is the one the questions read.
    if mode == ApplyMode::Save && !matches!(identity, Identity::LocalPath(_)) {
        let now = agent_package(cx, &answers.reference).await?;
        if now.manifest.mcp_servers != manifest.mcp_servers {
            return Err(OpError::new(
                ErrorCode::DigestMismatch,
                "the agent's MCP servers changed since the setup asked about them",
            )
            .with_remediation(Remediation {
                command: config_command(cx, ["setup", answers.reference.as_str()]),
                needs_user: true,
                description: "answer the setup's questions for the agent as it is now".to_owned(),
            }));
        }
    }
    let staged = stage_answers(cx, (identity, manifest, answers.code), &changes)?;
    // The servers saved are the ones the user allowed, in the order their changes come.
    let shown: Vec<AllowedServer> = answers
        .chosen
        .iter()
        .filter(|(name, choice)| {
            matches!(choice, Chosen::Saved { .. })
                || (answers.prompted.saves.contains_key(*name)
                    && answers.prompted.inputs.contains_key(*name))
        })
        .map(|(_, choice)| choice.record().clone())
        .collect();
    let expected = Expected {
        records: Some((
            &shown,
            "what an MCP server would receive changed since it was allowed",
        )),
        ..reviewed.map_or_default(Expected::of)
    };
    apply_staged(cx, &changes, &staged, mode, expected).await
}

/// Stages `changes` with the package `identity` and `manifest` already read, so the agent is not
/// found or built again, whose bundled servers' code `code` says whether to compare.
///
/// # Errors
///
/// The errors of staging each change.
pub(crate) fn stage_answers(
    cx: &Context,
    package: (&Identity, &Manifest, CodeCompared),
    changes: &[ConfigChange],
) -> Result<Vec<Staged>, OpError> {
    changes
        .iter()
        .map(|change| match change {
            ConfigChange::McpSet(McpSetRequest { server, .. })
            | ConfigChange::McpUse(McpUseRequest { server, .. })
            | ConfigChange::McpUseWhenAccepted(McpUseRequest { server, .. }) => {
                Ok(Staged::Mcp(stage_mcp_of(package, server)?))
            }
            other => stage_local(cx, other),
        })
        .collect()
}

/// Saves `answers` as `setup_changes` gives them, with `reviewed` as the save's expected review,
/// then installs a new target's harness when the user agreed, and returns the setup's document.
/// The answers stay the caller's, so a save refused over a changed file can be checked again.
///
/// # Errors
///
/// The errors of `config_apply`, `configuration_changed` for a review that no longer holds
/// included; `digest_mismatch` when a stored reference now names a package whose MCP servers
/// differ from those the questions asked about; and an installation's error after the save, its message prefixed `the settings were
/// saved; ` and its step `pandra harness install NAME`.
pub async fn finish_setup(
    cx: &Context,
    answers: &SetupAnswers,
    reviewed: Option<Reviewed>,
) -> Result<SetupDocument, OpError> {
    let applied = apply_answers(cx, answers, ApplyMode::Save, reviewed.as_ref()).await?;
    let mut installed = false;
    if let TargetChoice::New(new) = &answers.target
        && let (Some(harness), Some(newest)) = (new.request.harness, &new.install)
    {
        install_newest(cx, harness, newest, None)
            .await
            .map_err(|error| saved_but_not_installed(cx, harness, error))?;
        installed = true;
    }
    let mut secrets_written = secrets_written(&answers.prompted);
    if let Some((_, Resolved::Source { name, .. } | Resolved::Typed { name, .. })) =
        &answers.credential
    {
        secrets_written.push(name.as_str().to_owned());
    }
    // A variable or a file that is not there now is registered with its warning.
    let mut warnings = answers.warnings.clone();
    warnings.extend(applied.warnings);
    let next_steps = match &answers.target {
        TargetChoice::New(new) => {
            // The harness's own steps are done once the setup installed it.
            let missing = if installed { &[][..] } else { &new.missing[..] };
            new_target_steps(cx, answers.default_target.as_deref(), new, missing)
        }
        _ => Vec::new(),
    };
    Ok(SetupDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        needs_values: answers.needs_values,
        servers_allowed: answers
            .chosen
            .keys()
            .map(|name| name.as_str().to_owned())
            .collect(),
        servers_skipped: answers
            .skipped
            .iter()
            .map(|name| name.as_str().to_owned())
            .collect(),
        secrets_written,
        configurations_written: answers
            .chosen
            .values()
            .filter_map(|choice| match choice {
                Chosen::New { server, .. } => server.configuration.clone(),
                Chosen::Saved { .. } => None,
            })
            .collect(),
        target: reported_target(answers.default_target.clone(), &answers.target),
        next_steps,
        agent: answers.identity.clone(),
        warnings,
    })
}

/// The logical secrets the saved answers define, by name.
fn secrets_written(prompted: &Prompted) -> Vec<String> {
    prompted
        .saves
        .iter()
        .flat_map(|(server, saves)| {
            saves
                .iter()
                .filter(|(_, new_secret)| new_secret.is_some())
                .filter_map(
                    |(input, _)| match prompted.inputs.get(server)?.get(input)? {
                        InputValueSource::Provided { name, .. } => Some(name.as_str().to_owned()),
                        _ => None,
                    },
                )
        })
        .collect()
}

/// The target the agent's runs use once `choice` is written: the one chosen, created, or kept, or
/// the default, `default_target`, for the first choice and for an agent that kept none.
fn reported_target(default_target: Option<String>, choice: &TargetChoice) -> Option<SetupTarget> {
    let (name, origin) = match choice {
        TargetChoice::Named(name) | TargetChoice::Kept(Some(name)) => {
            (name.clone(), ValueOriginKind::Agent)
        }
        TargetChoice::New(new) => (new.request.name.clone(), ValueOriginKind::Agent),
        TargetChoice::Default | TargetChoice::Kept(None) => {
            (default_target?, ValueOriginKind::Defaults)
        }
    };
    Some(SetupTarget { name, origin })
}

/// The commands for what a setup that created a target did not do: make it every run's default
/// when the file sets none, and install its harness when nothing installed it.
fn new_target_steps(
    cx: &Context,
    default_target: Option<&str>,
    new: &NewTarget,
    missing: &[Remediation],
) -> Vec<pandra_protocol::RemediationStep> {
    let name = new.request.name.as_str();
    let mut steps = Vec::new();
    if default_target.is_none() {
        steps.push(Remediation {
            command: config_command(cx, ["target", "use", name]),
            needs_user: true,
            description: format!("use {name} for every agent"),
        });
    }
    steps.extend(missing.iter().cloned());
    steps.iter().map(Remediation::step).collect()
}
