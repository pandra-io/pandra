//! The target question of `pandra config setup AGENT` (configuration.md, Setting up an agent,
//! steps 3 and 4): the default, one of the file's targets, or a new one, whose harness, install
//! offer, login, credential, and name continue the sequence. It asks and returns the answers; the
//! setup checks, stores, writes, and installs what was chosen.

use std::collections::BTreeSet;
use std::sync::Arc;

use pandra_config::{AgentSettings, Configuration, Located};
use pandra_harness::managed::{Expected, ReleaseVersion, SelectionProblem};
use pandra_package::Untrusted;
use pandra_protocol::{
    CredentialMethod, ErrorCode, HarnessKind, Identity, InUse, InstallationSource, Issue,
    LoginMethod, SecretName,
};
use pandra_secrets::{SecretValue, Secrets, ValueSource};

use super::names::{Proposed, proposed_part_name};
use super::secret::{KEYCHAIN_SERVICE, keychain_source, registration_read};
use super::secret_question::{
    About, NameQuestion, SecretChoice, SecretQuestion, ask_name, ask_secret, text_or, with_reason,
};
use super::target::TargetSetRequest;
use super::target_credential::{CredentialAnswer, NewValue, method_label};
use crate::harness::configured_selection;
use crate::harness::select::default_target_name;
use crate::harness::{
    InstallAnswer, InstallWhen, adapter_for, ask_install, harness_defaults, label, may_offer,
    newest_stable,
};
use crate::prompt::{Answer, PartFraming, Question, SecretNames, TextCheck};
use crate::run::input_prompt::{PromptContext, Saving, cancelled, select_from};
use crate::run::installation::{Selection, downloads_of, missing_reason, selection_issue};
use crate::run::secrets::secret_failure;
use crate::{Context, OpError, Remediation, harness_ls};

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
    Ok(match select_from(cx, message, &rows, current)? {
        0 => TargetChoice::Default,
        index if index <= targets.len() => TargetChoice::Named(targets[index - 1].clone()),
        _ => TargetChoice::New(Box::new(
            Box::pin(ask_new(cx, config, secrets, names)).await?,
        )),
    })
}

/// The questions of a new target: its harness, the install offer, its login, a gateway's base URL
/// or a model the login needs, the credential's secret, the target's name, and a new secret's
/// name.
async fn ask_new(
    cx: &Context,
    config: Option<&Configuration>,
    secrets: &Secrets,
    names: &SecretNames,
) -> Result<NewTarget, OpError> {
    let (kind, missing, install) = ask_harness(cx, config).await?;
    let adapter = adapter_for(kind).expect("a listed harness has an adapter");
    let methods = adapter.rules().credential_methods;
    let rows: Vec<String> = std::iter::once("Use the harness's own login".to_owned())
        .chain(methods.iter().map(method_label))
        .collect();
    let method = select_from(cx, "How does it log in?".to_owned(), &rows, 0)?
        .checked_sub(1)
        .map(|index| &methods[index]);
    let mut request = TargetSetRequest {
        harness: Some(kind),
        login: method.map(|method| method.method),
        ..TargetSetRequest::default()
    };
    if let Some(method) = method {
        if method.method == LoginMethod::Gateway && method.base_url_variable.is_some() {
            request.base_url = Some(text_or(cx, "Base URL", &TextCheck::NotBlank, cancelled)?);
        }
        let defaults = harness_defaults(cx.env_vars(), cx.dirs().home(), config);
        let has_default = defaults
            .iter()
            .any(|default| default.kind == kind && default.provider == method.provider);
        if adapter.rules().provider_requires_model && !has_default {
            request.model = Some(text_or(cx, "Model", &TextCheck::NotBlank, cancelled)?);
        }
    }
    let default = default_target_name(config, kind);
    // The login the credential's questions stand under, its name's question included.
    let login = method.map(|method| {
        Arc::new(PartFraming {
            label: "Login".to_owned(),
            name: format!(
                "{} {} ({})",
                method.provider, method.method, method.variable
            ),
            of: None,
            details: Vec::new(),
            rows: Vec::new(),
            server: None,
        })
    });
    let way = match (method, &login) {
        (Some(method), Some(login)) => Some((
            method,
            ask_way(
                cx,
                login,
                config,
                secrets,
                &credential_default(&default, method, names),
            )
            .await?,
        )),
        _ => None,
    };
    request.name = ask_target_name(cx, &default, config)?;
    let credential = match way {
        None => None,
        Some((method, Way::Saved(name))) => Some((method, CredentialAnswer::Saved(name))),
        Some((method, Way::New(value))) => {
            let default = credential_default(&request.name, method, names);
            let name = ask_name(
                cx,
                &NameQuestion {
                    lead: None,
                    input: None,
                    about: About {
                        part: login.as_ref(),
                        ..About::default()
                    },
                    reason: None,
                    default: &default,
                    names: names.clone(),
                    own: CREDENTIAL_INPUT,
                    cancelled,
                },
            )?;
            Some((method, CredentialAnswer::New { name, value }))
        }
    };
    Ok(NewTarget {
        request,
        credential,
        install,
        missing,
    })
}

/// Asks a new target's harness, each with the installation a run would use, then, for one that is
/// not installed, whether to install it after the setup, as a run asks: the steps that make it
/// usable when it is not, and the release to install.
async fn ask_harness(
    cx: &Context,
    config: Option<&Configuration>,
) -> Result<
    (
        HarnessKind,
        Vec<Remediation>,
        Option<(ReleaseVersion, Expected)>,
    ),
    OpError,
> {
    let listed = harness_ls(cx).await?.harnesses;
    let kinds: Vec<HarnessKind> = HarnessKind::ALL
        .into_iter()
        .filter(|kind| adapter_for(*kind).is_some())
        .collect();
    let installed: Vec<Option<String>> = kinds
        .iter()
        .map(|kind| {
            // The installation runs use, as `harness list` marks it; none means a run finds
            // nothing it can use, such as a pinned version that is missing.
            listed
                .iter()
                .find(|entry| entry.harness == *kind && entry.in_use != InUse::No)
                .map(|entry| {
                    let version = entry.version.as_deref().unwrap_or("unknown version");
                    match entry.source {
                        InstallationSource::SearchPath => format!("{version} on PATH"),
                        InstallationSource::Managed => format!("{version} managed"),
                        InstallationSource::PinnedPath => format!("{version} pinned"),
                    }
                })
        })
        .collect();
    let rows: Vec<String> = kinds
        .iter()
        .zip(&installed)
        .map(|(kind, found)| {
            format!(
                "{} ({})",
                label(*kind),
                found.as_deref().unwrap_or("not installed")
            )
        })
        .collect();
    let picked = select_from(cx, "Which harness does it use?".to_owned(), &rows, 0)?;
    let kind = kinds[picked];
    if installed[picked].is_some() {
        return Ok((kind, Vec::new(), None));
    }
    // What a run finds, as its own lookup says: nothing, or a pin of something that is missing,
    // whose own step installs or repairs what the pin names, never the newest release.
    let adapter = adapter_for(kind).expect("a listed harness has an adapter");
    let (problem, pin_at) = match configured_selection(cx, adapter, config) {
        Ok(Selection {
            result: Err(problem),
            pin_at,
            ..
        }) => (problem, pin_at),
        Ok(_) => (SelectionProblem::NotInstalled, None),
        // A pin no run can use, such as a version that is not exact, is refused as a run refuses
        // it, before anything is offered or saved.
        Err(issue) => {
            return Err(
                OpError::new(ErrorCode::ConfigurationInvalid, issue.message.clone())
                    .with_issue(issue),
            );
        }
    };
    let (_, missing) = selection_issue(cx, kind, &problem, None, pin_at.as_ref());
    let install = if matches!(problem, SelectionProblem::NotInstalled)
        && may_offer(cx)
        && missing_reason(cx, downloads_of(config)).is_none()
        // A lookup that fails asks nothing; the setup's last step installs it.
        && let Ok(newest) = newest_stable(cx, kind, None).await
    {
        match ask_install(cx, kind, &newest, InstallWhen::AfterSetup)? {
            InstallAnswer::Yes => Some(newest),
            InstallAnswer::No => None,
            InstallAnswer::Back => return Err(cancelled()),
        }
    } else {
        None
    };
    Ok((kind, missing, install))
}

/// How a new target's credential is given, before its secret's name is known.
enum Way {
    Saved(SecretName),
    New(NewValue),
}

/// Asks how the secret of a credential is given, as `config target set --login` asks it, under
/// `login`, the method it logs in with.
async fn ask_way(
    cx: &Context,
    login: &Arc<PartFraming>,
    config: Option<&Configuration>,
    secrets: &Secrets,
    proposed: &SecretName,
) -> Result<Way, OpError> {
    let context = PromptContext::of(config, Saving::Always, secrets).await;
    let lead = format!("The target logs in with {}", login.name);
    let question = SecretQuestion {
        lead: Some(&lead),
        input: None,
        about: About {
            part: Some(login),
            ..About::default()
        },
        value: "Value to store in the OS keychain",
        optional: false,
        saved: &context.saved_secrets,
        typed: context.has_keychain,
        held: None,
        // The name a source is built for; the secret's own name is asked once the target's is
        // known.
        proposed,
        cancelled,
    };
    Ok(match ask_secret(cx, &question)? {
        SecretChoice::Saved { name, .. } => Way::Saved(name.clone()),
        SecretChoice::Typed(value) => Way::New(NewValue::Typed(value)),
        SecretChoice::Source(source) => Way::New(NewValue::Source(source)),
        // Not offered: the question is not optional and names no keychain item.
        SecretChoice::Unset | SecretChoice::Held => return Err(cancelled()),
    })
}

/// Asks the new target's name, `default` on an empty line, again with the reason while the name
/// is not a target name or the file defines it, for a prompter that does not check.
fn ask_target_name(
    cx: &Context,
    default: &str,
    config: Option<&Configuration>,
) -> Result<String, OpError> {
    let check = TextCheck::TargetName {
        taken: Arc::new(config.map_or_else(BTreeSet::new, |config| {
            config.targets.keys().cloned().collect()
        })),
    };
    let mut message = "Target name".to_owned();
    loop {
        let answer = cx.prompter().ask(&Question::Text {
            message,
            default: Some(default.to_owned()),
            initial: String::new(),
            check: check.clone(),
        })?;
        let Answer::Text(text) = answer else {
            return Err(cancelled());
        };
        let name = if text.is_empty() { default } else { &text };
        match check.check(name) {
            Ok(()) => return Ok(name.to_owned()),
            Err(reason) => message = with_reason("Target name", &reason),
        }
    }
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

/// The first name `<target>-<method>`, numbered, that neither the file, another answer of the
/// setup, nor the keychain holds.
fn credential_default(target: &str, method: &CredentialMethod, names: &SecretNames) -> SecretName {
    let name = proposed_part_name(&[target, method.method.as_str()], |candidate| {
        SecretName::try_new(candidate).is_ok_and(|name| names.holder(&name).is_some())
    });
    SecretName::try_new(&name).expect("a proposed part name is a secret name")
}

/// A new target's credential once its name is free in the keychain and its source read, before
/// anything is stored.
pub(crate) enum Resolved {
    /// A secret the file defines.
    Named(SecretName),
    /// A new secret whose source was read once.
    Source {
        name: SecretName,
        source: ValueSource,
        warning: Option<Issue>,
    },
    /// A new secret whose typed value the keychain does not hold under `name` yet. No `Debug`.
    Typed {
        name: SecretName,
        value: SecretValue,
    },
}

/// Settles a new target's credential before the setup writes any keychain item: a saved secret as
/// it is, a source read once, and a typed value's name looked up in the keychain, asked again
/// while the keychain holds it, with `check` run on each new name. The name is then held among
/// `names` and `proposed`, so no later answer of the setup takes it.
///
/// # Errors
///
/// The errors of reading the source and of looking the keychain up, `interrupted` when the name
/// question is cancelled, and the errors of `check`.
pub(crate) async fn resolve_credential(
    cx: &Context,
    (target, method): (&str, &CredentialMethod),
    answer: CredentialAnswer,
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
