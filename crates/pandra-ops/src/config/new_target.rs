//! A new target's questions, which `pandra config setup` and the console's new target both ask
//! (configuration.md, Setting up an agent, step 4; console.md, A new target), and the operation
//! that asks them on their own: the questions, the credential settled before anything is stored,
//! then a check, and a save that writes beside the target what opened it and installs the harness
//! the answers chose.

use std::collections::BTreeSet;
use std::sync::Arc;

use pandra_config::{Configuration, Scope};
use pandra_harness::managed::{Expected as ReleaseExpected, ReleaseVersion, SelectionProblem};
use pandra_protocol::{
    CredentialMethod, Effort, ErrorCode, HarnessKind, InUse, InstallationSource, Issue,
    LoginMethod, SecretName,
};
use pandra_secrets::{SecretValue, Secrets};

use super::apply::{ApplyMode, ApplyOutcome, Expected, Reviewed, apply_staged, check_changes};
use super::change::{ConfigChange, Staged, stage_local};
use super::load::load;
use super::names::{Proposed, proposed_part_name};
use super::nested::refuse_if_nested;
use super::secret::{Replace, SecretInput, SecretSetRequest, StoreChoice, secrets_for};
use super::secret_question::{
    About, NameQuestion, SecretChoice, SecretQuestion, ask_name, ask_secret, text_or, with_reason,
};
use super::secret_source::store_choice;
use super::set::{SetRequest, SetValue};
use super::setup::saved_but_not_installed;
use super::setup_changes::copy;
use super::setup_target::{CREDENTIAL_INPUT, NewTarget, Resolved, SourceRead, resolve_credential};
use super::target::{TargetSetRequest, TargetUseRequest};
use super::target_credential::{CredentialAnswer, NewValue, method_label};
use crate::harness::models::{ModelListing, ModelMemo};
use crate::harness::select::default_target_name;
use crate::harness::{
    InstallAnswer, InstallWhen, adapter_for, ask_install, configured_selection, harness_defaults,
    install_newest, label, may_offer, newest_stable,
};
use crate::prompt::sequence::in_sequence;
use crate::prompt::{
    Answer, Choice, PartFraming, Question, SecretNames, Selection as PromptSelection, TextCheck,
};
use crate::resolve::stored_identity_of_reference;
use crate::run::input_prompt::literal::LISTED_CHOICES;
use crate::run::input_prompt::{PromptContext, Saving, cancelled, command_names, select_from};
use crate::run::installation::{Selection, downloads_of, missing_reason, selection_issue};
use crate::{Context, Interaction, OpError, Remediation, harness_ls};

/// What a new target's save writes beside the target: what the walk was opened for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewTargetFor {
    /// The agent's `target`, as an agent's target picker opens it.
    Agent(String),
    /// `defaults.target`, as the default target's picker opens it.
    Defaults,
    /// Nothing, as the Targets panel opens it.
    Nothing,
}

/// The answers of a new target's questions, its credential settled, with nothing written.
pub struct NewTargetAnswers {
    new: NewTarget,
    credential: Option<(&'static CredentialMethod, Resolved)>,
    used_for: NewTargetFor,
}

/// Names the target and what it is for, never a value.
impl std::fmt::Debug for NewTargetAnswers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewTargetAnswers")
            .field("target", &self.new.request.name)
            .field("used_for", &self.used_for)
            .finish_non_exhaustive()
    }
}

/// Asks a new target's questions on their own, as `config setup` asks them, the install offer
/// ending with `after the save?`, then settles its credential: the edit checked, and a typed
/// value's name looked up in the keychain. Nothing is read from a new source, which the save
/// reads, and nothing is written.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config` or without a
/// terminal; the errors of resolving an agent's reference, `agent_not_found` for an agent the
/// store does not hold included; the errors of reading the configuration; `interrupted` when a
/// question is cancelled, Escape at the first included; the errors of the edit's check and of
/// looking the keychain up.
pub async fn ask_new_target(
    cx: &Context,
    used_for: NewTargetFor,
) -> Result<NewTargetAnswers, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    if cx.interaction() != Interaction::Terminal {
        return Err(OpError::new(
            ErrorCode::UsageError,
            "a new target's questions need a terminal; use `pandra config target set`",
        ));
    }
    // The harnesses' model listings, stopped once the walk ends on any path.
    let models = ModelMemo::default();
    let asked = Box::pin(ask_walk(cx, used_for, &models)).await;
    models.stop().await;
    asked
}

/// The questions of [`ask_new_target`], once its refusals passed.
async fn ask_walk(
    cx: &Context,
    used_for: NewTargetFor,
    models: &ModelMemo,
) -> Result<NewTargetAnswers, OpError> {
    // The agent's identity, as the save's `TargetUse` resolves the reference, so a run's version
    // probe gets that agent's settings.
    let identity = match &used_for {
        NewTargetFor::Agent(reference) => stored_identity_of_reference(cx, reference)?.to_string(),
        NewTargetFor::Defaults | NewTargetFor::Nothing => String::new(),
    };
    let identity = identity.as_str();
    let read = match load(cx) {
        Err(error) if error.code() == ErrorCode::ConfigurationNotFound => None,
        read => Some(read?),
    };
    let config = read.as_ref().and_then(|read| read.configuration());
    let secrets = secrets_for(cx, config)?;
    let mut names = command_names(config, []);
    let held = (&secrets, &names);
    // Every question, Escape going back through them.
    let mut new = in_sequence(cx, |cx| async move {
        Box::pin(ask_new(
            &cx,
            identity,
            config,
            held,
            models,
            InstallWhen::AfterSave,
        ))
        .await
    })
    .await?;
    let answer = new.credential.take();
    let mut proposed = Proposed::new(config);
    let credential = settle_credential(
        cx,
        (&[], &[]),
        |credential| new_target_changes(&new, credential, &used_for),
        (&new.request.name, answer),
        // The save pop-up reads no secret: the save reads a new source.
        SourceRead::Saved,
        &secrets,
        (&mut names, &mut proposed),
    )
    .await?;
    Ok(NewTargetAnswers {
        new,
        credential,
        used_for,
    })
}

/// Checks what `answers` would write, as `config_apply` checks a list: the preview a frontend
/// shows before [`finish_new_target`].
///
/// # Errors
///
/// The errors of `config_apply`'s check.
pub async fn check_new_target(
    cx: &Context,
    answers: &NewTargetAnswers,
) -> Result<ApplyOutcome, OpError> {
    apply_new_target(cx, answers, ApplyMode::Check, None).await
}

/// What [`finish_new_target`] did once its save was written.
#[derive(Debug)]
pub struct NewTargetSaved {
    /// The save's warnings.
    pub warnings: Vec<Issue>,
    /// The installation the answers chose, after the save: its error, its message prefixed `the
    /// settings were saved; ` and its one step `pandra harness install NAME`; `Ok` once it
    /// installed, or when none was chosen.
    pub installed: Result<(), OpError>,
}

/// Saves what `answers` write, held to `reviewed`, then installs the harness when the answers
/// chose to.
///
/// # Errors
///
/// The errors of `config_apply`, `configuration_changed` for a review that no longer holds
/// included; an installation's error comes with the save, in [`NewTargetSaved::installed`].
pub async fn finish_new_target(
    cx: &Context,
    answers: &NewTargetAnswers,
    reviewed: Option<Reviewed>,
) -> Result<NewTargetSaved, OpError> {
    let applied = apply_new_target(cx, answers, ApplyMode::Save, reviewed.as_ref()).await?;
    let installed = match (answers.new.request.harness, &answers.new.install) {
        (Some(harness), Some(newest)) => install_newest(cx, harness, newest, None)
            .await
            .map(drop)
            .map_err(|error| saved_but_not_installed(cx, harness, error)),
        _ => Ok(()),
    };
    Ok(NewTargetSaved {
        warnings: applied.warnings,
        installed,
    })
}

/// The changes of `answers`, staged, then applied in `mode`, held to `reviewed` for a save.
async fn apply_new_target(
    cx: &Context,
    answers: &NewTargetAnswers,
    mode: ApplyMode,
    reviewed: Option<&Reviewed>,
) -> Result<ApplyOutcome, OpError> {
    let credential = answers
        .credential
        .as_ref()
        .map(|(method, resolved)| (*method, resolved));
    let changes = new_target_changes(&answers.new, credential, &answers.used_for);
    let staged = changes
        .iter()
        .map(|change| stage_local(cx, change))
        .collect::<Result<Vec<_>, _>>()?;
    apply_staged(
        cx,
        &changes,
        &staged,
        mode,
        reviewed.map_or_default(Expected::of),
    )
    .await
}

/// The changes of a new target, as `config target set` writes them: its credential's secret, the
/// target, and its credential's keys, then its use by what `used_for` names.
pub(crate) fn new_target_changes(
    new: &NewTarget,
    credential: Option<(&'static CredentialMethod, &Resolved)>,
    used_for: &NewTargetFor,
) -> Vec<ConfigChange> {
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
            Resolved::Unread { name, source } => {
                // Registered as `config secret set` registers a source: the save reads it once.
                changes.push(ConfigChange::SecretSet(SecretSetRequest {
                    name: name.clone(),
                    store: Some(store_choice(source)),
                    replace: Replace::No,
                    input: SecretInput::Prompt,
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
    let agent = match used_for {
        NewTargetFor::Agent(agent) => Some(Some(agent.clone())),
        NewTargetFor::Defaults => Some(None),
        NewTargetFor::Nothing => None,
    };
    if let Some(agent) = agent {
        changes.push(ConfigChange::TargetUse(TargetUseRequest {
            name: new.request.name.clone(),
            agent,
        }));
    }
    changes
}

/// Settles a new target's credential before anything is stored: the edit `changes` gives for it,
/// beside the staged changes `beside`, is checked with the credential as answered, then its
/// source read once, when `read` is [`SourceRead::Chosen`], or its typed value's name looked up in
/// the keychain, each new name checked the same way, and the name held among `held`, so no later
/// answer takes it.
///
/// # Errors
///
/// The errors of the check, of reading the source, and of looking the keychain up, and
/// `interrupted` when the name question is cancelled.
pub(crate) async fn settle_credential(
    cx: &Context,
    beside: (&[ConfigChange], &[Staged]),
    changes: impl Fn(Option<(&'static CredentialMethod, &Resolved)>) -> Vec<ConfigChange>,
    (target, answer): (&str, Option<(&'static CredentialMethod, CredentialAnswer)>),
    read: SourceRead,
    secrets: &Secrets,
    held: (&mut SecretNames, &mut Proposed<'_>),
) -> Result<Option<(&'static CredentialMethod, Resolved)>, OpError> {
    let check = |credential: Option<(&'static CredentialMethod, &Resolved)>| {
        let changes = changes(credential);
        let more = changes
            .iter()
            .map(|change| stage_local(cx, change))
            .collect::<Result<Vec<_>, _>>()?;
        let all: Vec<(&ConfigChange, &Staged)> = beside
            .0
            .iter()
            .zip(beside.1)
            .chain(changes.iter().zip(&more))
            .collect();
        check_changes(cx, &all)
    };
    // The edit, its new secret included, is checked before anything is read.
    let answered = answer
        .as_ref()
        .map(|(method, answer)| (*method, provisional(answer)));
    check(answered.as_ref().map(|(method, answer)| (*method, answer)))?;
    let Some((method, answer)) = answer else {
        return Ok(None);
    };
    // Every name and source settled before the first keychain write, so a refusal or a cancel
    // at a question stores nothing.
    let checked = |name: &SecretName| {
        let typed = Resolved::Typed {
            name: name.clone(),
            value: SecretValue::new(String::new()),
        };
        check(Some((method, &typed)))
    };
    let settled =
        resolve_credential(cx, (target, method), (answer, read), secrets, held, checked).await?;
    Ok(Some((method, settled)))
}

/// The credential as answered, for the check before its name and source are settled.
fn provisional(answer: &CredentialAnswer) -> Resolved {
    match answer {
        CredentialAnswer::Saved(name) => Resolved::Named(name.clone()),
        CredentialAnswer::New {
            name,
            value: NewValue::Typed(value),
        } => Resolved::Typed {
            name: name.clone(),
            value: copy(value),
        },
        CredentialAnswer::New {
            name,
            value: NewValue::Source(source),
        } => Resolved::Source {
            name: name.clone(),
            source: source.clone(),
            warning: None,
        },
    }
}

/// The questions of a new target, for a run of the agent `identity` (empty for none): its harness,
/// the install offer, after `when`, its login, a gateway's base URL, the credential's secret, its
/// model from the harness's list, which `models` starts reading once the harness is chosen, its
/// effort, the target's name, and a new secret's name.
///
/// # Errors
///
/// `interrupted` when a question is cancelled; the errors of listing the harnesses and of
/// looking up the program a run would start.
pub(crate) async fn ask_new(
    cx: &Context,
    identity: &str,
    config: Option<&Configuration>,
    (secrets, names): (&Secrets, &SecretNames),
    models: &ModelMemo,
    when: InstallWhen,
) -> Result<NewTarget, OpError> {
    let (kind, missing, install) = ask_harness(cx, config, when).await?;
    models.start(cx, kind, config, identity).await?;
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
    let mut needs_model = false;
    if let Some(method) = method {
        if method.method == LoginMethod::Gateway && method.base_url_variable.is_some() {
            request.base_url = Some(text_or(cx, "Base URL", &TextCheck::NotBlank, cancelled)?);
        }
        let defaults = harness_defaults(cx.env_vars(), cx.dirs().home(), config);
        let has_default = defaults
            .iter()
            .any(|default| default.kind == kind && default.provider == method.provider);
        needs_model = adapter.rules().provider_requires_model && !has_default;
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
    let listing = models.wait(cx, kind).await?;
    let default_model = (!needs_model).then(|| format!("{kind}'s default"));
    request.model = ask_model(cx, default_model.as_deref(), &listing)?;
    request.effort = ask_effort(cx)?;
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
/// not installed, whether to install it after `when`, as a run asks: the steps that make it
/// usable when it is not, and the release to install.
async fn ask_harness(
    cx: &Context,
    config: Option<&Configuration>,
    when: InstallWhen,
) -> Result<
    (
        HarnessKind,
        Vec<Remediation>,
        Option<(ReleaseVersion, ReleaseExpected)>,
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
        // A lookup that fails asks nothing; the closing steps install it.
        && let Ok(newest) = newest_stable(cx, kind, None).await
    {
        match ask_install(cx, kind, &newest, when)? {
            InstallAnswer::Yes => Some(newest),
            InstallAnswer::No => None,
            InstallAnswer::Back => return Err(cancelled()),
        }
    } else {
        None
    };
    Ok((kind, missing, install))
}

/// The row of `Model` that asks for a model's name.
const TYPE_A_MODEL: &str = "+ Type a model name";

/// The `Model` question of `listing`: the harness's `default` row first, when there is one, the
/// listed models, each with its description, and `+ Type a model name`, with why the list is short
/// above the question; its cursor is on the first row.
#[must_use]
pub fn model_question(default: Option<&str>, listing: &ModelListing) -> Question {
    let choices: Vec<Choice> = default
        .iter()
        .map(|row| Choice {
            cells: vec![(*row).to_owned()],
        })
        .chain(listing.models.iter().map(|model| Choice {
            cells: vec![model.name.clone(), model.description.clone()],
        }))
        .chain(std::iter::once(Choice {
            cells: vec![TYPE_A_MODEL.to_owned()],
        }))
        .collect();
    let rows = choices.len();
    let message = match &listing.problem {
        Some(problem) => with_reason("Model", problem),
        None => "Model".to_owned(),
    };
    Question::Select {
        message,
        header: Vec::new(),
        choices,
        selection: if rows > LISTED_CHOICES {
            PromptSelection::Narrowed
        } else {
            PromptSelection::One
        },
        cuttable: vec![1],
        checked: vec![0],
        // The type row leads to `Model name`.
        kept: 1,
    }
}

/// Asks a new target's model from `listing`, as [`model_question`] lists it; `None` is the
/// harness's default.
fn ask_model(
    cx: &Context,
    default: Option<&str>,
    listing: &ModelListing,
) -> Result<Option<String>, OpError> {
    let question = model_question(default, listing);
    let Answer::Selected(picked) = cx.prompter().ask(&question)? else {
        return Err(cancelled());
    };
    let index = picked.first().copied().ok_or_else(cancelled)?;
    let listed = index.checked_sub(usize::from(default.is_some()));
    match listed {
        None => Ok(None),
        Some(listed) if listed < listing.models.len() => {
            Ok(Some(listing.models[listed].name.clone()))
        }
        Some(_) => text_or(cx, "Model name", &TextCheck::NotBlank, cancelled).map(Some),
    }
}

/// Asks a new target's effort: the model's default, or one of Pandra's levels.
fn ask_effort(cx: &Context) -> Result<Option<Effort>, OpError> {
    let rows: Vec<&str> = std::iter::once("The model's default")
        .chain(Effort::ALL.iter().map(|effort| effort.as_str()))
        .collect();
    let index = select_from(cx, "Effort".to_owned(), &rows, 0)?;
    Ok(index.checked_sub(1).map(|level| Effort::ALL[level]))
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

/// The first name `<target>-<method>`, numbered, that neither the file, another answer of the
/// setup, nor the keychain holds.
pub(crate) fn credential_default(
    target: &str,
    method: &CredentialMethod,
    names: &SecretNames,
) -> SecretName {
    let name = proposed_part_name(&[target, method.method.as_str()], |candidate| {
        SecretName::try_new(candidate).is_ok_and(|name| names.holder(&name).is_some())
    });
    SecretName::try_new(&name).expect("a proposed part name is a secret name")
}
