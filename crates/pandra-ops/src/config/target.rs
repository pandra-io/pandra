//! `pandra config target set`, `use`, `list`, and `remove`: named choices of a harness with its
//! provider, model, effort, arguments, and credential.

use pandra_config::{
    ConfigEditor, Configuration, KeyPath, Located, Target, ValueSpec, providers_for, string_list,
};
use pandra_package::{EnvVarName, Untrusted};
use pandra_protocol::{
    CommandLine, CredentialMethod, Effort, ErrorCode, Event, HarnessKind, ListedTarget,
    LoginMethod, SCHEMA_VERSION, SecretName, ShownCredential, ShownTarget, TargetListDocument,
    TargetRemoveDocument, TargetSetDocument, TargetUseDocument, WriteAction,
};
use serde_json::json;

use pandra_secrets::ValueSource;

use super::load::{load, load_for_write, refuse_literal_credentials, refuse_still_used};
use super::nested::refuse_if_nested;
use super::part::remove_part;
use super::secret::secrets_for;
use super::secret_question::secret_row;
use super::secret_source::written_source;
use super::setup_target::answer_secret;
use super::target_credential::{
    CredentialAnswer, asked_secret, credential_method, credential_method_in, read_credential,
    store_credential, write_credential,
};
use super::users::{Reference, References, target_used_by};
use super::write::{validated, with_editor, with_editor_then};
use crate::harness::{HARNESS_PLACEHOLDER, adapter_for};
use crate::prompt::{Answer, Choice, Question, Selection};
use crate::remedy::config_command;
use crate::resolve::{stored_identity_of_reference, with_reference_steps};
use crate::run::credential::method_of;
use crate::{Context, Force, Interaction, OpError, Remediation};

/// What `pandra config target set` writes: the keys given, merged into the target.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetSetRequest {
    /// The target's name.
    pub name: String,
    /// `--harness`, required to create a target.
    pub harness: Option<HarnessKind>,
    /// `--provider`.
    pub provider: Option<String>,
    /// `--model`.
    pub model: Option<String>,
    /// `--effort`.
    pub effort: Option<Effort>,
    /// `--arg`, each in order; the list replaces the target's.
    pub args: Option<Vec<String>>,
    /// `--harness-feature`, each in order; the list replaces the target's.
    pub harness_features: Option<Vec<String>>,
    /// `--login`: how the credential `--secret` names logs in.
    pub login: Option<LoginMethod>,
    /// `--base-url`: where a gateway's credential goes, written beside it.
    pub base_url: Option<String>,
    /// `--secret NAME`: the credential's secret, under the variable its provider and login
    /// method use.
    pub secret: Option<SecretName>,
}

/// Reads `--secret TEXT` of `request`: the name of the credential's secret. The form
/// `env.<VAR>=SECRET` is refused with the commands that write the same: `request` without
/// `--secret`, when it creates the target or sets other keys, then any variable of a target.
///
/// # Errors
///
/// `usage_error` for text that is not a secret's name, with those steps for `env.<VAR>=SECRET`,
/// and the errors of reading the configuration, but `configuration_not_found`.
pub fn target_secret(
    cx: &Context,
    request: &TargetSetRequest,
    text: &str,
) -> Result<SecretName, OpError> {
    let Some((variable, secret)) = text
        .split_once('=')
        .and_then(|(key, secret)| Some((key.strip_prefix("env.")?, secret)))
        .filter(|(variable, secret)| {
            variable.parse::<EnvVarName>().is_ok() && SecretName::try_new(secret).is_ok()
        })
    else {
        return SecretName::try_new(text).map_err(|_| {
            OpError::new(
                ErrorCode::UsageError,
                format!(
                    "--secret takes a secret's name, not \"{}\"",
                    Untrusted(text)
                ),
            )
        });
    };
    let config = load_for_write(cx)?;
    let existing = config
        .configuration()
        .and_then(|config| config.target(&request.name));
    // A new target needs a harness, which the user chooses.
    let harness = request
        .harness
        .map(HarnessKind::as_str)
        .or(existing.is_none().then_some("<HARNESS>"));
    let mut steps: Vec<(CommandLine, String)> = Vec::new();
    if let Some(others) = other_keys(request, harness) {
        steps.push((
            config_command(cx, others),
            "set the target's other keys".to_owned(),
        ));
    }
    // A gateway's token is written only beside the gateway's URL.
    let url =
        request
            .harness
            .or_else(|| existing.map(|target| target.value.harness.value))
            .and_then(adapter_for)
            .and_then(|adapter| {
                adapter.rules().credential_methods.iter().find(|method| {
                    method.method == LoginMethod::Gateway && method.variable == variable
                })
            })
            .and_then(|method| method.base_url_variable)
            .filter(|url| existing.is_none_or(|target| !target.value.env.contains_key(*url)));
    if let Some(url) = url {
        let key = format!("env.{url}");
        steps.push((
            config_command(
                cx,
                [
                    "set",
                    "--target",
                    &request.name,
                    &key,
                    request
                        .base_url
                        .as_deref()
                        .filter(|url| !url.is_empty())
                        .unwrap_or("URL"),
                ],
            ),
            "set the gateway's URL".to_owned(),
        ));
    }
    let key = format!("env.{variable}");
    steps.push((
        config_command(
            cx,
            ["set", "--target", &request.name, &key, "--secret", secret],
        ),
        format!("set {variable} to the secret"),
    ));
    let count = steps.len();
    let error = steps.into_iter().enumerate().fold(
        OpError::new(
            ErrorCode::UsageError,
            "--secret names the credential's secret, which goes with --login",
        ),
        |error, (index, (command, description))| {
            let description = if count > 1 {
                format!("{description} ({} of {count})", index + 1)
            } else {
                description
            };
            error.with_remediation(Remediation {
                command,
                needs_user: true,
                description,
            })
        },
    );
    Err(error)
}

/// Whether the file defines the target `name`.
fn target_exists(cx: &Context, name: &str) -> Result<bool, OpError> {
    let config = load_for_write(cx)?;
    Ok(config
        .configuration()
        .is_some_and(|config| config.target(name).is_some()))
}

/// Whether the configuration file defines secret `name`.
fn secret_defined(cx: &Context, name: &SecretName) -> Result<bool, OpError> {
    let read = load_for_write(cx)?;
    Ok(read
        .configuration()
        .is_some_and(|config| config.secret(name).is_some()))
}

/// Asks a terminal which harness a new target uses; without one, [`needs_harness`].
fn ask_harness(cx: &Context, request: &TargetSetRequest) -> Result<HarnessKind, OpError> {
    if cx.interaction() != Interaction::Terminal {
        return Err(needs_harness(cx, request));
    }
    let question = Question::Select {
        message: format!(
            "Which harness does the target {} use?",
            Untrusted(request.name.as_str())
        ),
        header: vec!["HARNESS".to_owned()],
        choices: HarnessKind::ALL
            .iter()
            .map(|kind| Choice {
                cells: vec![crate::harness::label(*kind)],
            })
            .collect(),
        selection: Selection::One,
        cuttable: vec![0],
        checked: Vec::new(),
        kept: 0,
    };
    match cx.prompter().ask(&question) {
        Ok(Answer::Selected(picked)) => picked
            .first()
            .and_then(|index| HarnessKind::ALL.get(*index))
            .copied()
            .ok_or_else(|| needs_harness(cx, request)),
        Ok(_) => Err(OpError::new(
            ErrorCode::Interrupted,
            "no harness was chosen",
        )),
        Err(error) => Err(error.into()),
    }
}

/// `usage_error` for a new target without `--harness`, naming the harnesses, with the command
/// as `request` gave it and `--harness HARNESS`.
pub(crate) fn needs_harness(cx: &Context, request: &TargetSetRequest) -> OpError {
    let names = HarnessKind::ALL.map(HarnessKind::as_str);
    let mut words = other_keys(request, Some(HARNESS_PLACEHOLDER)).expect("--harness is a key");
    if let Some(login) = request.login {
        words.extend(["--login", login.as_str()].map(str::to_owned));
    }
    if let Some(secret) = &request.secret {
        words.extend(["--secret", secret.as_str()].map(str::to_owned));
    }
    if let Some(url) = &request.base_url {
        words.extend(["--base-url".to_owned(), url.clone()]);
    }
    OpError::new(
        ErrorCode::UsageError,
        format!("creating a target needs --harness ({})", names.join(", ")),
    )
    .with_details(json!({ "candidates": names }))
    .with_remediation(Remediation {
        command: config_command(cx, words),
        needs_user: false,
        description: "create the target with the harness it runs".to_owned(),
    })
}

/// `target set NAME` as `request` gave it, with `--model MODEL`: the step for a target the write
/// leaves without a model, which `config set` cannot reach in a file that does not have it.
fn with_model(
    cx: &Context,
    request: &TargetSetRequest,
    credential: Option<((HarnessKind, &CredentialMethod), Option<&SecretName>)>,
) -> CommandLine {
    let mut words =
        other_keys(request, request.harness.map(HarnessKind::as_str)).unwrap_or_else(|| {
            ["target", "set", request.name.as_str()]
                .map(str::to_owned)
                .to_vec()
        });
    if let Some(((_, method), secret)) = credential {
        words.extend(["--login", method.method.as_str()].map(str::to_owned));
        // Without the secret, a terminal asks for it again.
        if let Some(secret) = secret {
            words.extend(["--secret", secret.as_str()].map(str::to_owned));
        }
        if let Some(url) = &request.base_url {
            words.extend(["--base-url".to_owned(), url.clone()]);
        }
    }
    words.extend(["--model", "MODEL"].map(str::to_owned));
    config_command(cx, words)
}

/// `target set NAME` with `--harness harness` and the other keys of `request` but its credential;
/// `None` when there is nothing to set.
pub(crate) fn other_keys(request: &TargetSetRequest, harness: Option<&str>) -> Option<Vec<String>> {
    let mut words: Vec<String> = ["target", "set", request.name.as_str()]
        .map(str::to_owned)
        .to_vec();
    let mut flag = |name: &str, value: &str| {
        words.push(format!("--{name}"));
        words.push(value.to_owned());
    };
    if let Some(harness) = harness {
        flag("harness", harness);
    }
    if let Some(provider) = &request.provider {
        flag("provider", provider);
    }
    if let Some(model) = &request.model {
        flag("model", model);
    }
    if let Some(effort) = request.effort {
        flag("effort", effort.as_str());
    }
    for arg in request.args.iter().flatten() {
        flag("arg", arg);
    }
    for feature in request.harness_features.iter().flatten() {
        flag("harness-feature", feature);
    }
    (words.len() > COMMAND_WORDS).then_some(words)
}

/// The words of `target set NAME` before any flag.
const COMMAND_WORDS: usize = 3;

/// What `pandra config target use` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetUseRequest {
    /// The target.
    pub name: String,
    /// `--agent REF`: the agent whose runs use it; every run's default otherwise.
    pub agent: Option<String>,
}

/// What `pandra config target remove` removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetRemoveRequest {
    /// The target.
    pub name: String,
    /// Whether each key that names the target goes with it, rather than refusing the removal.
    pub force: Force,
}

/// Creates a target or merges the given keys into it. On a terminal, `--login` without
/// `--secret` asks for the credential's secret, a `--secret` the file does not define is asked
/// for as `config secret set NAME` asks, and a new secret is defined in the same edit: its source
/// is read before the configuration lock, and a typed value is written to the keychain under the
/// lock once the edited file is validated, after the keychain was looked up for its name.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config`, for a name that is
/// not a part name, for a new target without `--harness`, for `--login` without `--secret` where
/// nobody can be asked, and for a new secret another command defined while this one asked;
/// `interrupted` when a question is cancelled; `configuration_invalid` when the result breaks a
/// rule (a provider, a feature, or an argument the harness does not take), before a new secret
/// is read or stored, with the step `config secret set NAME` for a `--secret` the file does not
/// define where nobody can be asked; the errors of reading a new source, of looking up and writing
/// the keychain, and of writing the file.
pub async fn config_target_set(
    cx: &Context,
    request: TargetSetRequest,
) -> Result<TargetSetDocument, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    super::check_part_name(&request.name, "a target")?;
    let asks_secret = request.login.is_some() && request.secret.is_none();
    if asks_secret && cx.interaction() != Interaction::Terminal {
        return Err(OpError::new(
            ErrorCode::UsageError,
            "--login goes with --secret NAME, the credential's secret",
        ));
    }
    // The harness of a new target, then the method and its secret, are chosen and asked for
    // before the file is locked.
    let mut request = request;
    if request.harness.is_none() && !target_exists(cx, &request.name)? {
        request.harness = Some(ask_harness(cx, &request)?);
    }
    let method = if request.secret.is_some() || asks_secret {
        Some(credential_method(cx, &request)?)
    } else {
        None
    };
    if request.base_url.is_some() && method.is_none() {
        return Err(OpError::new(
            ErrorCode::UsageError,
            "--base-url goes with --secret, a gateway's token",
        ));
    }
    // A `--secret` the file does not define is asked for on a terminal; elsewhere the refusal
    // names the command that defines it.
    let undefined = request.secret.as_ref().filter(|name| {
        cx.interaction() == Interaction::Terminal && !secret_defined(cx, name).unwrap_or(true)
    });
    let secret = match (method, &request.secret) {
        (None, _) => None,
        (Some(method), Some(name)) if undefined.is_some() => {
            Some(Box::pin(asked_secret(cx, &request, method, Some(name))).await?)
        }
        (Some(_), Some(name)) => Some(CredentialAnswer::Saved(name.clone())),
        // Boxed, as the save below is.
        (Some(method), None) => Some(Box::pin(asked_secret(cx, &request, method, None)).await?),
    };
    let staged = StagedTarget {
        method,
        named: Vec::from_iter(request.secret.clone().filter(|_| undefined.is_none())),
        secret,
    };
    // The file is read only for a new secret's source, whose `[fnox] path` may serve the read.
    let secrets = match &staged.secret {
        Some(CredentialAnswer::New { .. }) => secrets_for(cx, load_for_write(cx)?.configuration())?,
        _ => secrets_for(cx, None)?,
    };
    let warning = read_target(&secrets, &staged).await?;
    // Boxed: the keychain write would otherwise grow every caller's future, such as a run's
    // harness question that creates a target.
    let ((created, target), (), saved) = Box::pin(with_editor_then(
        cx,
        &staged.named,
        |editor| edit_staged_target(cx, editor, &request, &staged),
        async || store_target(&secrets, &staged).await,
    ))
    .await
    .map_err(|error| {
        let named = match &staged.secret {
            Some(CredentialAnswer::Saved(name)) => Some(name),
            _ => None,
        };
        with_model_step(cx, &request, method.map(|method| (method, named)), error)
    })?;
    let mut warnings = Vec::new();
    if let Some(answer @ CredentialAnswer::New { .. }) = &staged.secret
        && let (name, Some(source)) = answer_secret(answer)
    {
        cx.emit(Event::Notice(vec![format!(
            "registered secret {}",
            secret_row(name, &source)
        )]));
        warnings.extend(warning);
    }
    Ok(TargetSetDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        target,
        action: if saved.changed {
            WriteAction::Set
        } else {
            WriteAction::Unchanged
        },
        created,
        wrote_credential: method.is_some(),
        warnings,
    })
}

/// A `TargetSet` change once its questions are answered: the credential's method, how its secret
/// is given, and the secrets the command's own `--secret` named. No `Debug`: a typed value is a
/// credential.
pub(crate) struct StagedTarget {
    /// The harness and method of the credential `--secret` or the question sets; `None` for a
    /// listed change, whose edit finds it.
    pub(crate) method: Option<(HarnessKind, &'static CredentialMethod)>,
    /// The credential's secret: one of the file's, or a new one with its value or source.
    pub(crate) secret: Option<CredentialAnswer>,
    /// The secret `--secret` named, whose step a refusal for an undefined secret gives.
    pub(crate) named: Vec<SecretName>,
}

/// Stages `request` as a list of changes gives it, asking nothing: a new target names its
/// harness, and a credential names its login and its secret.
///
/// # Errors
///
/// `usage_error` for a name that is not a part name, `--login` without `--secret`, `--secret`
/// without `--login`, and `--base-url` without a gateway's credential.
pub(crate) fn stage_target(request: &TargetSetRequest) -> Result<StagedTarget, OpError> {
    super::check_part_name(&request.name, "a target")?;
    match (&request.login, &request.secret) {
        (Some(_), None) => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                "--login goes with --secret NAME, the credential's secret",
            ));
        }
        (None, Some(_)) => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                "--secret goes with --login, the credential's method",
            ));
        }
        (None, None) if request.base_url.is_some() => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                "--base-url goes with --secret, a gateway's token",
            ));
        }
        _ => {}
    }
    // The method is resolved by the edit, against the target as the list's earlier changes leave it.
    Ok(StagedTarget {
        method: None,
        secret: request.secret.clone().map(CredentialAnswer::Saved),
        named: Vec::from_iter(request.secret.clone()),
    })
}

/// The registration read of a new credential secret's source, before the lock.
///
/// # Errors
///
/// The errors of reading the source.
pub(crate) async fn read_target(
    secrets: &pandra_secrets::Secrets,
    staged: &StagedTarget,
) -> Result<Option<pandra_protocol::Issue>, OpError> {
    match &staged.secret {
        Some(answer) => read_credential(secrets, answer).await,
        None => Ok(None),
    }
}

/// [`edit_target`] with the credential `staged` settled; a listed credential's method is found
/// from the target as `editor` holds it, so it can take the harness an earlier change set.
pub(crate) fn edit_staged_target(
    cx: &Context,
    editor: &mut ConfigEditor,
    request: &TargetSetRequest,
    staged: &StagedTarget,
) -> Result<(bool, ShownTarget), OpError> {
    let secret = staged.secret.as_ref().map(answer_secret);
    let method = match (staged.method, &secret) {
        (Some(method), _) => Some(method),
        (None, Some(_)) => {
            let config = validated(cx, editor)?;
            Some(credential_method_in(
                cx,
                request,
                config.target(&request.name),
            )?)
        }
        (None, None) => None,
    };
    let credential = method
        .zip(secret.as_ref())
        .map(|((harness, method), (name, source))| (harness, method, *name, source.as_ref()));
    edit_target(cx, editor, request, credential)
}

/// The keychain write of a typed credential value, under the lock after the validation.
///
/// # Errors
///
/// The errors of writing the keychain.
pub(crate) async fn store_target(
    secrets: &pandra_secrets::Secrets,
    staged: &StagedTarget,
) -> Result<(), OpError> {
    match &staged.secret {
        Some(answer) => store_credential(secrets, answer).await,
        None => Ok(()),
    }
}

/// The credential an edit writes: the harness, the method, the secret, and the source of a
/// secret the edit defines.
pub(crate) type Credential<'a> = (
    HarnessKind,
    &'a CredentialMethod,
    &'a SecretName,
    Option<&'a ValueSource>,
);

/// Writes the keys of `request` and its credential into the target, a new secret's table
/// first, and returns whether the target is new and the target as written.
pub(crate) fn edit_target(
    cx: &Context,
    editor: &mut ConfigEditor,
    request: &TargetSetRequest,
    credential: Option<Credential<'_>>,
) -> Result<(bool, ShownTarget), OpError> {
    let table = KeyPath::new(["targets", request.name.as_str()]);
    let key = |field: &str| table.join(&KeyPath::new([field]));
    let created = editor.get(&table).is_none();
    if created && request.harness.is_none() {
        return Err(needs_harness(cx, request));
    }
    if let Some((_, _, name, Some(source))) = credential {
        let secret = KeyPath::new(["secrets", name.as_str()]);
        if editor.get(&secret).is_some() {
            return Err(OpError::new(
                ErrorCode::UsageError,
                format!(
                    "secret \"{}\" was defined while the command asked; run it again",
                    name.as_str()
                ),
            ));
        }
        for (key, value) in written_source(source) {
            editor.set(&secret.join(&key), value)?;
        }
    }
    let text = |value: &str| toml_edit::Value::from(value);
    if let Some(harness) = request.harness {
        editor.set(&key("harness"), text(harness.as_str()))?;
    }
    if let Some(provider) = &request.provider {
        editor.set(&key("provider"), text(provider))?;
    }
    if let Some(model) = &request.model {
        editor.set(&key("model"), text(model))?;
    }
    if let Some(effort) = request.effort {
        editor.set(&key("effort"), text(effort.as_str()))?;
    }
    if let Some(args) = &request.args {
        editor.set(&key("args"), string_list(args))?;
    }
    if let Some(features) = &request.harness_features {
        editor.set(&key("harness-features"), string_list(features))?;
    }
    if let Some((harness, method, secret, _)) = credential {
        write_credential(
            editor,
            &table,
            harness,
            method,
            secret,
            request.base_url.as_deref(),
        )?;
    }
    // Read from the edited document, the one with_editor saves or check_edit only checks.
    let config = validated(cx, editor)?;
    let target = config
        .target(&request.name)
        .ok_or_else(|| target_not_found(cx, &request.name))?;
    Ok((created, shown(&request.name, target)))
}

/// `error` with the step `config set targets.NAME.model MODEL` replaced by [`with_model`]'s.
pub(crate) fn with_model_step(
    cx: &Context,
    request: &TargetSetRequest,
    credential: Option<((HarnessKind, &CredentialMethod), Option<&SecretName>)>,
    error: OpError,
) -> OpError {
    let table = KeyPath::new(["targets", request.name.as_str()]);
    let set_model = config_command(
        cx,
        [
            "set".to_owned(),
            format!("{table}.model"),
            "MODEL".to_owned(),
        ],
    );
    error.with_commands(|command| {
        if *command == set_model {
            with_model(cx, request, credential)
        } else {
            command.clone()
        }
    })
}

/// Makes a target the default of every run, or of one agent's runs.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config` and for a reference
/// that names no agent identity; `agent_not_found` for an agent the store holds no package of;
/// `target_not_found` for a target the file does not define; and the errors of writing.
///
pub async fn config_target_use(
    cx: &Context,
    request: TargetUseRequest,
) -> Result<TargetUseDocument, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    let agent = stage_target_use(cx, &request)?;
    let (previous, _) = with_editor(cx, &[], |editor| {
        edit_target_use(cx, editor, &request, agent.as_deref())
    })
    .await?;
    Ok(TargetUseDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        target: request.name,
        agent,
        previous,
        warnings: Vec::new(),
    })
}

/// The identity of the agent `--agent` names, or `None` for every run's default.
///
/// # Errors
///
/// `usage_error` for a reference that names no agent identity, and `agent_not_found` for an agent
/// the store holds no package of, each with the command repeated for the reference.
pub(crate) fn stage_target_use(
    cx: &Context,
    request: &TargetUseRequest,
) -> Result<Option<String>, OpError> {
    request
        .agent
        .as_deref()
        .map(|reference| {
            stored_identity_of_reference(cx, reference).map(|identity| identity.to_string())
        })
        .transpose()
        .map_err(|error| {
            with_reference_steps(error, |reference| {
                config_command(
                    cx,
                    ["target", "use", request.name.as_str(), "--agent", reference],
                )
            })
        })
}

/// Sets `defaults.target`, or the `target` of the agent `agent`, to the target, and returns the
/// value it replaced.
///
/// # Errors
///
/// `target_not_found` for a target the file does not define.
pub(crate) fn edit_target_use(
    cx: &Context,
    editor: &mut ConfigEditor,
    request: &TargetUseRequest,
    agent: Option<&str>,
) -> Result<Option<String>, OpError> {
    let key = match agent {
        Some(identity) => KeyPath::new(["agents", identity, "target"]),
        None => KeyPath::new(["defaults", "target"]),
    };
    // Refused here, as a wrong argument: validating the edited file would report the name as a
    // broken key of a file that is still as valid as it was.
    if editor
        .get(&KeyPath::new(["targets", request.name.as_str()]))
        .is_none()
    {
        return Err(target_not_found(cx, &request.name));
    }
    let previous = editor
        .get_json(&key)
        .and_then(|value| value.as_str().map(str::to_owned));
    editor.set(&key, toml_edit::Value::from(request.name.as_str()))?;
    Ok(previous)
}

/// Removes `[targets.NAME]`, refused while `defaults.target` or an agent's `target` names it
/// unless `force` is [`Force::Yes`], which removes those keys first. Returns the keys removed.
///
/// # Errors
///
/// `target_not_found` for a target the file does not define, and `configuration_invalid` with one
/// issue per reference that still names it.
pub(crate) fn edit_target_rm(
    cx: &Context,
    editor: &mut ConfigEditor,
    name: &str,
    force: Force,
) -> Result<Vec<String>, OpError> {
    // The references are named with their lines in the file as it is, which the refusal leaves
    // unchanged; validating after the removal would count lines without the table.
    let config = validated(cx, editor)?;
    let users = References::of(&config)
        .target(name)
        .iter()
        .map(Reference::key)
        .collect();
    remove_part(
        cx,
        editor,
        &KeyPath::new(["targets", name]),
        force,
        users,
        |editor| refuse_references(cx, editor, &config, name),
    )?
    .ok_or_else(|| target_not_found(cx, name))
}

/// Lists the targets by name. No store is read.
///
/// # Errors
///
/// `configuration_not_found` for a missing named file, and `configuration_invalid` for a file
/// that breaks a rule.
pub async fn config_target_ls(cx: &Context) -> Result<TargetListDocument, OpError> {
    let read = load(cx)?;
    // As `config show`: a credential written as text is refused, not shown as no credential.
    if let Some(config) = read.configuration() {
        refuse_literal_credentials(cx, config)?;
    }
    let targets = read.configuration().map_or_default(|config| {
        let references = References::of(config);
        config
            .targets
            .keys()
            .filter_map(|name| listed(config, &references, name))
            .collect()
    });
    Ok(TargetListDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        targets,
        warnings: Vec::new(),
    })
}

/// Target `name` as `config target list` lists it, or `None` when the file does not define it.
pub(crate) fn listed(
    config: &Configuration,
    references: &References<'_>,
    name: &str,
) -> Option<ListedTarget> {
    let target = config.targets.get(name)?;
    let default = config.defaults.target.as_ref().map(|t| t.value.as_str());
    Some(ListedTarget {
        target: shown(name, target),
        default: default == Some(name),
        used_by: target_used_by(references.target(name)),
        harness_provider: match providers_for(target.value.harness.value) {
            [only] => Some((*only).to_owned()),
            _ => None,
        },
    })
}

/// Removes a target with the comment lines above it, and with `force` each key that names it.
/// Sessions that recorded it are not looked at: resuming one fails then.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config`; `target_not_found`
/// for a target the file does not define; `configuration_invalid` with one issue per reference
/// that still names it without `force`, or for a file that breaks a rule; and the errors of
/// writing.
pub async fn config_target_rm(
    cx: &Context,
    request: TargetRemoveRequest,
) -> Result<TargetRemoveDocument, OpError> {
    refuse_if_nested(cx)?;
    let (unset, _) = with_editor(cx, &[], |editor| {
        edit_target_rm(cx, editor, &request.name, request.force)
    })
    .await?;
    Ok(TargetRemoveDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        removed: request.name,
        unset,
        warnings: Vec::new(),
    })
}

/// Refuses to remove target `name` while `defaults.target` or an agent's `target` names it, with
/// the removal with `--force` as its step when a trial of it on `editor`, which `config` was read
/// from, would be saved. The refusal leaves the trial's changes in `editor`, which no caller saves.
pub(crate) fn refuse_references(
    cx: &Context,
    editor: &mut ConfigEditor,
    config: &Configuration,
    name: &str,
) -> Result<(), OpError> {
    refuse_still_used(
        cx,
        editor,
        config,
        "target",
        name,
        References::of(config).target(name),
        |editor| edit_target_rm(cx, editor, name, Force::Yes),
    )
}

/// `target_not_found` for `name`, with the command that lists the targets.
pub(crate) fn target_not_found(cx: &Context, name: &str) -> OpError {
    OpError::new(
        ErrorCode::TargetNotFound,
        format!("target \"{}\" is not defined", Untrusted(name)),
    )
    .with_remediation(Remediation {
        command: config_command(cx, ["target", "list"]),
        needs_user: false,
        description: "list the targets".to_owned(),
    })
}

/// The target's credential: the secret in one of its harness's credential variables, with the
/// method that variable belongs to.
fn shown_credential(target: &Target) -> Option<ShownCredential> {
    let adapter = adapter_for(target.harness.value)?;
    target.env.iter().find_map(|(variable, spec)| {
        let ValueSpec::Secret { name, .. } = &spec.value else {
            return None;
        };
        let method = method_of(adapter, variable)?;
        Some(ShownCredential {
            login: method.method,
            provider: method.provider.to_owned(),
            variable: variable.clone(),
            secret: name.as_str().to_owned(),
        })
    })
}

/// A target as `list` and `set` show it.
pub(crate) fn shown(name: &str, target: &Located<Target>) -> ShownTarget {
    let value = &target.value;
    ShownTarget {
        name: name.to_owned(),
        harness: value.harness.value,
        provider: value.provider.as_ref().map(|p| p.value.clone()),
        model: value.model.as_ref().map(|m| m.value.clone()),
        effort: value.effort.as_ref().map(|e| e.value),
        credential: shown_credential(value),
        env: value.env.keys().cloned().collect(),
        harness_features: value
            .harness_features
            .as_ref()
            .map_or_default(|f| f.value.clone()),
        args: value.args.as_ref().map_or(0, |args| {
            u32::try_from(args.value.len()).unwrap_or(u32::MAX)
        }),
        line: target.at.line,
    }
}
