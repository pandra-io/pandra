//! The target question of `pandra config setup AGENT` (configuration.md, Setting up an agent,
//! steps 3 and 4): the default, one of the file's targets, or a new one, whose questions
//! (`new_target.rs`) continue the sequence. It asks and returns the answers; the setup checks,
//! stores, writes, and installs what was chosen.

use pandra_config::{AgentSettings, Configuration, Located};
use pandra_harness::managed::{Expected, ReleaseVersion};
use pandra_package::Untrusted;
use pandra_protocol::{CredentialMethod, Identity, Issue, SecretName};
use pandra_secrets::{SecretValue, Secrets, ValueSource};

use super::names::Proposed;
use super::new_target::{ask_new, credential_default};
use super::secret::{KEYCHAIN_SERVICE, keychain_source, registration_read};
use super::secret_question::{About, NameQuestion, ask_name, select_kept_or};
use super::target::TargetSetRequest;
use super::target_credential::{CredentialAnswer, NewValue, method_label};
use crate::harness::InstallWhen;
use crate::harness::models::ModelMemo;
use crate::prompt::SecretNames;
use crate::run::input_prompt::cancelled;
use crate::run::secrets::secret_failure;
use crate::{Context, OpError, Remediation};

/// The number the new target's credential holds its secret's name under among the setup's
/// [`SecretNames`]: past every input's.
pub(crate) const CREDENTIAL_INPUT: usize = usize::MAX;

/// The last row of the target question.
const NEW_TARGET: &str = "+ New target";

/// What the user chose for the agent's target.
#[derive(Debug)]
pub(crate) enum TargetChoice {
    /// The agent's own `target`, a target of the file.
    Named(String),
    /// The default: the agent's `target` is removed.
    Default,
    /// A new target, which becomes the agent's `target`.
    New(Box<NewTarget>),
    /// Not asked: the agent's `target` stays as the setup read it, its own target or none.
    Kept(Option<String>),
}

/// A new target as the questions gave it.
pub(crate) struct NewTarget {
    /// The target's name, harness, and the keys its login needs: a gateway's base URL, a model.
    pub(crate) request: TargetSetRequest,
    /// The login's method and how its secret is given; `None` for the harness's own login.
    pub(crate) credential: Option<(&'static CredentialMethod, CredentialAnswer)>,
    /// The newest release, to install once the file is written.
    pub(crate) install: Option<(ReleaseVersion, Expected)>,
    /// The steps that make the harness usable, as a run gives them, such as installing the
    /// version a pin names; empty once one was found or the setup installed it.
    pub(crate) missing: Vec<Remediation>,
}

/// Shows no typed value: a credential answer can hold one.
impl std::fmt::Debug for NewTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewTarget")
            .field("request", &self.request)
            .field(
                "credential",
                &self
                    .credential
                    .as_ref()
                    .map(|(method, _)| method_label(method)),
            )
            .field(
                "install",
                &self.install.as_ref().map(|(version, _)| version),
            )
            .field("missing", &self.missing.len())
            .finish()
    }
}

/// Asks which target runs the agent `identity` names, starting on its current choice: the
/// default, a target of the file, or a new one, whose questions follow in the sequence.
///
/// # Errors
///
/// `interrupted` when a question is cancelled; the errors of listing the harnesses.
pub(crate) async fn ask_target(
    cx: &Context,
    identity: &Identity,
    config: Option<&Configuration>,
    agent: Option<&Located<AgentSettings>>,
    (secrets, names): (&Secrets, &SecretNames),
    models: &ModelMemo,
) -> Result<TargetChoice, OpError> {
    let first = config
        .and_then(|config| config.defaults.target.as_ref())
        .map_or_else(
            || "Use no target (Pandra picks the harness)".to_owned(),
            |name| format!("Use the default ({})", name.value),
        );
    let targets: Vec<&String> = config.map_or_default(|config| config.targets.keys().collect());
    let rows: Vec<String> = std::iter::once(first)
        .chain(config.into_iter().flat_map(|config| {
            config.targets.iter().map(|(name, target)| {
                let target = &target.value;
                match &target.model {
                    Some(model) => format!("{name}: {}, {}", target.harness.value, model.value),
                    None => format!("{name}: {}", target.harness.value),
                }
            })
        }))
        .chain(std::iter::once(NEW_TARGET.to_owned()))
        .collect();
    // The agent's own target, even one equal to the default, since naming it differs from
    // following the default when the default changes.
    let current = agent
        .and_then(|agent| agent.value.target.as_ref())
        .and_then(|target| targets.iter().position(|name| **name == target.value))
        .map_or(0, |index| index + 1);
    let message = format!("Which target runs {}?", Untrusted(identity.to_string()));
    // `+ New target`, the last row, leads to the new target's questions.
    Ok(
        match select_kept_or(cx, message, &rows, current, 1, cancelled)? {
            0 => TargetChoice::Default,
            index if index <= targets.len() => TargetChoice::Named(targets[index - 1].clone()),
            _ => TargetChoice::New(Box::new(
                Box::pin(ask_new(
                    cx,
                    &identity.to_string(),
                    config,
                    (secrets, names),
                    models,
                    InstallWhen::AfterSetup,
                ))
                .await?,
            )),
        },
    )
}

/// The source the new target's credential secret is checked with before anything is stored: a
/// typed value's keychain item, or the source given; `None` for a saved secret.
pub(crate) fn answer_secret(
    answer: &CredentialAnswer,
) -> (&SecretName, Option<pandra_secrets::ValueSource>) {
    match answer {
        CredentialAnswer::Saved(name) => (name, None),
        CredentialAnswer::New {
            name,
            value: NewValue::Typed(_),
        } => (name, Some(keychain_source(name))),
        CredentialAnswer::New {
            name,
            value: NewValue::Source(source),
        } => (name, Some(source.clone())),
    }
}

/// When a new secret's source is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceRead {
    /// Once it is chosen, as `config setup` reads it among its questions.
    Chosen,
    /// By the save, as the console's save pop-up leaves it unread.
    Saved,
}

/// A new target's credential once its name is free in the keychain and its source read, or left
/// for the save to read, before anything is stored.
pub(crate) enum Resolved {
    /// A secret the file defines.
    Named(SecretName),
    /// A new secret whose source was read once.
    Source {
        name: SecretName,
        source: ValueSource,
        warning: Option<Issue>,
    },
    /// A new secret whose source the save reads.
    Unread {
        name: SecretName,
        source: ValueSource,
    },
    /// A new secret whose typed value the keychain does not hold under `name` yet. No `Debug`.
    Typed {
        name: SecretName,
        value: SecretValue,
    },
}

/// Settles a new target's credential before the setup writes any keychain item: a saved secret as
/// it is, a source read once, or left to the save when `read` is [`SourceRead::Saved`], and a
/// typed value's name looked up in the keychain, asked again while the keychain holds it, with `check` run on each new name. The name is then held among
/// `names` and `proposed`, so no later answer of the setup takes it.
///
/// # Errors
///
/// The errors of reading the source and of looking the keychain up, `interrupted` when the name
/// question is cancelled, and the errors of `check`.
pub(crate) async fn resolve_credential(
    cx: &Context,
    (target, method): (&str, &CredentialMethod),
    (answer, read): (CredentialAnswer, SourceRead),
    secrets: &Secrets,
    (names, proposed): (&mut SecretNames, &mut Proposed<'_>),
    check: impl Fn(&SecretName) -> Result<(), OpError>,
) -> Result<Resolved, OpError> {
    // Taken from here on, so no later answer of the setup takes it.
    fn hold(names: &mut SecretNames, proposed: &mut Proposed<'_>, name: &SecretName) {
        names.hold(name.clone(), CREDENTIAL_INPUT);
        proposed.hold(name);
    }
    Ok(match answer {
        CredentialAnswer::Saved(name) => Resolved::Named(name),
        CredentialAnswer::New {
            name,
            value: NewValue::Source(source),
        } => {
            if read == SourceRead::Saved {
                hold(names, proposed, &name);
                return Ok(Resolved::Unread { name, source });
            }
            let (_, warning) = registration_read(secrets, &name, &source).await?;
            hold(names, proposed, &name);
            Resolved::Source {
                name,
                source,
                warning,
            }
        }
        CredentialAnswer::New {
            mut name,
            value: NewValue::Typed(value),
        } => {
            while secrets
                .keychain_holds(KEYCHAIN_SERVICE, name.as_str())
                .await
                .map_err(|error| secret_failure(&name, &keychain_source(&name), &error))?
            {
                hold(names, proposed, &name);
                let reason = format!(
                    "The keychain already holds {KEYCHAIN_SERVICE}/{}",
                    name.as_str()
                );
                let taken = names.clone();
                let default = credential_default(target, method, &taken);
                name = ask_name(
                    cx,
                    &NameQuestion {
                        lead: None,
                        input: None,
                        about: About::default(),
                        reason: Some(&reason),
                        default: &default,
                        names: taken,
                        own: CREDENTIAL_INPUT,
                        cancelled,
                    },
                )?;
                check(&name)?;
            }
            hold(names, proposed, &name);
            Resolved::Typed { name, value }
        }
    })
}
