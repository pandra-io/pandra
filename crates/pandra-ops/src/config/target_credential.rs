//! A target's credential in `config target set`: its method, from `--login` or asked on a
//! terminal, and the keys that write it; and the question a terminal asks when `--login` comes
//! without `--secret` (configuration.md, Asking for the credential's secret): the way the secret is
//! given, a new secret's name, and the keychain write or the source's read once the edit is known
//! to pass.

use pandra_config::{Configuration, KeyPath, Located, Target, secret_ref};
use pandra_package::Untrusted;
use pandra_protocol::{
    CredentialMethod, ErrorCode, Event, HarnessKind, Issue, LoginMethod, SecretName,
};
use pandra_secrets::{SecretValue, Secrets, ValueSource, WriteMode};

use crate::config::load::load_for_write;
use crate::config::names::proposed_part_name;
use crate::config::secret::{
    KEYCHAIN_SERVICE, NewSecret, ask_new_secret, keychain_source, registration_read, secrets_for,
};
use crate::config::secret_question::{
    About, NameQuestion, SecretChoice, SecretQuestion, ask_name, ask_secret,
};
use crate::config::target::{TargetSetRequest, edit_target, needs_harness, with_model_step};
use crate::config::write::check_edit;
use crate::harness::adapter_for;
use crate::prompt::sequence::in_sequence;
use crate::prompt::{Answer, Choice, Question, Selection};
use crate::run::input_prompt::{PromptContext, Saving, command_names};
use crate::run::secrets::secret_failure;
use crate::{Context, Interaction, OpError};

/// What the user answered. No `Debug`: a typed value is a credential.
pub(crate) enum CredentialAnswer {
    /// A logical secret of the file, written without a read.
    Saved(SecretName),
    /// A new logical secret under `name`.
    New { name: SecretName, value: NewValue },
}

/// The value of a new secret. No `Debug`: a typed value is a credential.
pub(crate) enum NewValue {
    /// Typed at the hidden prompt, for the keychain.
    Typed(SecretValue),
    /// A source, read once before it is registered.
    Source(ValueSource),
}

/// Asks how the credential's secret is given and, for a new secret, its name. It reads, stores,
/// and writes nothing.
///
/// # Errors
///
/// `interrupted` with `no secret was chosen` when a question is cancelled, and `usage_error`
/// for a source that is not one.
pub(crate) async fn ask_credential_secret(
    cx: &Context,
    target: &str,
    method: &CredentialMethod,
    config: Option<&Configuration>,
    secrets: &Secrets,
) -> Result<CredentialAnswer, OpError> {
    let context = PromptContext::of(config, Saving::Always, secrets).await;
    let lead = lead(target, method);
    let default = default_name(target, method, config, &[]);
    let question = SecretQuestion {
        lead: Some(&lead),
        input: None,
        about: About::default(),
        value: "Value to store in the OS keychain",
        optional: false,
        saved: &context.saved_secrets,
        typed: context.has_keychain,
        held: None,
        proposed: &default,
        cancelled: no_secret,
    };
    let name_question = NameQuestion {
        lead: None,
        input: None,
        about: About::default(),
        reason: None,
        default: &default,
        names: command_names(config, []),
        own: 0,
        cancelled: no_secret,
    };
    let (question, name_question) = (&question, &name_question);
    in_sequence(cx, |cx| async move {
        let value = match ask_secret(&cx, question)? {
            SecretChoice::Saved { name, .. } => return Ok(CredentialAnswer::Saved(name.clone())),
            SecretChoice::Typed(value) => NewValue::Typed(value),
            SecretChoice::Source(source) => NewValue::Source(source),
            // Not offered: the question is not optional and names no keychain item.
            SecretChoice::Unset | SecretChoice::Held => return Err(no_secret()),
        };
        let name = ask_name(&cx, name_question)?;
        Ok(CredentialAnswer::New { name, value })
    })
    .await
}

/// The line every question starts with: the target, its provider, method, and variable.
fn lead(target: &str, method: &CredentialMethod) -> String {
    format!(
        "Target \"{}\" logs in with {} {} ({})",
        Untrusted(target),
        method.provider,
        method.method,
        method.variable
    )
}

/// The error of a cancelled question.
fn no_secret() -> OpError {
    OpError::new(ErrorCode::Interrupted, "no secret was chosen")
}

/// `<target>-<method>`, numbered past a secret the file defines and a name in `held`.
pub(crate) fn default_name(
    target: &str,
    method: &CredentialMethod,
    config: Option<&Configuration>,
    held: &[SecretName],
) -> SecretName {
    let name = proposed_part_name(&[target, method.method.as_str()], |candidate| {
        let defined = |config: &Configuration| {
            SecretName::try_new(candidate).is_ok_and(|name| config.secrets.contains_key(&name))
        };
        config.is_some_and(defined) || held.iter().any(|name| name.as_str() == candidate)
    });
    SecretName::try_new(&name).expect("a proposed part name is a secret name")
}

/// Asks a terminal for the secret of `method`'s credential and checks the edit with it before
/// anything changes. With `undefined`, the secret `--secret` named that the file does not define,
/// it says so and asks only how that secret's value is given, as `config secret set NAME` without a
/// source flag asks. A typed value's name is looked up in the keychain, which only reads, and asked
/// again while the keychain holds it, each new name checked; nothing is read, stored, or written.
pub(crate) async fn asked_secret(
    cx: &Context,
    request: &TargetSetRequest,
    (harness, method): (HarnessKind, &'static CredentialMethod),
    undefined: Option<&SecretName>,
) -> Result<CredentialAnswer, OpError> {
    let read = load_for_write(cx)?;
    let config = read.configuration();
    let secrets = secrets_for(cx, config)?;
    let mut answer = if let Some(name) = undefined {
        cx.emit(Event::Notice(vec![format!(
            "Secret \"{}\" is not defined yet",
            name.as_str()
        )]));
        let lead = format!("Secret \"{}\"", name.as_str());
        let value = match ask_new_secret(cx, name, &lead, &secrets).await? {
            NewSecret::Typed(value) => NewValue::Typed(value),
            // Read once when it is registered, as `--keychain` reads an entry that holds one.
            NewSecret::Held => NewValue::Source(keychain_source(name)),
            NewSecret::Source(source) => NewValue::Source(source),
        };
        CredentialAnswer::New {
            name: name.clone(),
            value,
        }
    } else {
        ask_credential_secret(cx, &request.name, method, config, &secrets).await?
    };
    // A new secret (one with a source) is not in the file yet, so the step to add a model leaves
    // it out and asks for it again; a saved one stays in the step.
    let check = |name: &SecretName, source: Option<&ValueSource>| {
        check_edit(cx, &[], |editor| {
            edit_target(cx, editor, request, Some((harness, method, name, source)))
        })
        .map(drop)
        .map_err(|error| {
            let named = source.is_none().then_some(name);
            with_model_step(cx, request, Some(((harness, method), named)), error)
        })
    };
    match &answer {
        CredentialAnswer::Saved(name) => check(name, None)?,
        CredentialAnswer::New {
            name,
            value: NewValue::Typed(_),
        } => check(name, Some(&keychain_source(name)))?,
        CredentialAnswer::New {
            name,
            value: NewValue::Source(source),
        } => check(name, Some(source))?,
    }
    if let CredentialAnswer::New {
        name,
        value: NewValue::Typed(_),
    } = &mut answer
    {
        // The names the keychain was found to hold, which the next default skips.
        let mut held = Vec::new();
        while secrets
            .keychain_holds(KEYCHAIN_SERVICE, name.as_str())
            .await
            .map_err(|error| secret_failure(name, &keychain_source(name), &error))?
        {
            let reason = format!(
                "The keychain already holds {KEYCHAIN_SERVICE}/{}",
                name.as_str()
            );
            held.push(name.clone());
            let default = default_name(&request.name, method, config, &held);
            let lead = lead(&request.name, method);
            let question = NameQuestion {
                lead: Some(&lead),
                input: None,
                about: About::default(),
                reason: Some(&reason),
                default: &default,
                names: command_names(config, []),
                own: 0,
                cancelled: no_secret,
            };
            let asked = ask_name(cx, &question)?;
            check(&asked, Some(&keychain_source(&asked)))?;
            *name = asked;
        }
    }
    Ok(answer)
}

/// The registration read of a new credential secret's source, once, as `config secret set` reads
/// it; nothing for a saved secret or a typed value.
///
/// # Errors
///
/// The errors of reading the source.
pub(crate) async fn read_credential(
    secrets: &Secrets,
    answer: &CredentialAnswer,
) -> Result<Option<Issue>, OpError> {
    match answer {
        CredentialAnswer::New {
            name,
            value: NewValue::Source(source),
        } => Ok(registration_read(secrets, name, source).await?.1),
        _ => Ok(None),
    }
}

/// Writes a typed credential value to the keychain item its name settled on, never replacing an
/// item: one made since the look-up is refused.
///
/// # Errors
///
/// The errors of writing the keychain.
pub(crate) async fn store_credential(
    secrets: &Secrets,
    answer: &CredentialAnswer,
) -> Result<(), OpError> {
    if let CredentialAnswer::New {
        name,
        value: NewValue::Typed(value),
    } = answer
    {
        secrets
            .write_keychain(KEYCHAIN_SERVICE, name.as_str(), value, WriteMode::Create)
            .await
            .map_err(|error| secret_failure(name, &keychain_source(name), &error))?;
    }
    Ok(())
}

/// Writes the credential of `method` in the target at `table`, of `harness`: the secret's
/// reference under the method's variable, with the base URL a gateway goes to, and without the
/// harness's other credentials.
pub(crate) fn write_credential(
    editor: &mut pandra_config::ConfigEditor,
    table: &KeyPath,
    harness: HarnessKind,
    method: &CredentialMethod,
    secret: &SecretName,
    base_url: Option<&str>,
) -> Result<(), OpError> {
    let env = |variable: &str| table.join(&KeyPath::new(["env", variable]));
    let written = editor
        .get(&table.join(&KeyPath::new(["harness"])))
        .and_then(toml_edit::Item::as_str);
    if written != Some(harness.as_str()) {
        // Another command changed the harness after the method was chosen for it.
        return Err(OpError::new(
            ErrorCode::UsageError,
            "the target's harness changed while choosing its login; run the command again",
        ));
    }
    editor.set(&env(method.variable), secret_ref(secret.as_str(), None))?;
    // One credential: the others of the harness go.
    let others = adapter_for(harness).map_or_default(|adapter| adapter.rules().credential_methods);
    for other in others
        .iter()
        .filter(|other| other.variable != method.variable)
    {
        // A gateway's base URL goes with its token, so a new login does not send its
        // credential to the gateway.
        if other.method == LoginMethod::Gateway
            && method.method != LoginMethod::Gateway
            && editor.get(&env(other.variable)).is_some()
            && let Some(variable) = other.base_url_variable
        {
            editor.remove(&env(variable))?;
        }
        editor.remove(&env(other.variable))?;
    }
    if let (Some(url), Some(variable)) = (base_url, method.base_url_variable) {
        editor.set(&env(variable), toml_edit::Value::from(url))?;
    }
    Ok(())
}

/// The method of the credential `request` sets: the one of the target's harness with `--login`
/// and the provider (`--provider`, the target's, or the harness's only one), or on a terminal the
/// one picked from the harness's methods.
///
/// # Errors
///
/// `usage_error` for a target with no harness yet, a combination the harness lacks (listing its
/// methods), `--secret` without `--login` where nobody can be asked, and `--base-url` for a
/// method other than a gateway.
pub(crate) fn credential_method(
    cx: &Context,
    request: &TargetSetRequest,
) -> Result<(HarnessKind, &'static CredentialMethod), OpError> {
    let config = load_for_write(cx)?;
    credential_method_in(
        cx,
        request,
        config
            .configuration()
            .and_then(|config| config.target(&request.name)),
    )
}

/// [`credential_method`] with the target as `existing`, the file being edited, defines it.
///
/// # Errors
///
/// As [`credential_method`], without the errors of reading the file.
pub(crate) fn credential_method_in(
    cx: &Context,
    request: &TargetSetRequest,
    existing: Option<&Located<Target>>,
) -> Result<(HarnessKind, &'static CredentialMethod), OpError> {
    let Some(harness) = request
        .harness
        .or_else(|| existing.map(|target| target.value.harness.value))
    else {
        return Err(needs_harness(cx, request));
    };
    let adapter = adapter_for(harness).expect("every harness has an adapter");
    let methods = adapter.rules().credential_methods;
    // The provider named, else the target's, else the one its credential variable logs in to.
    let provider = request.provider.clone().or_else(|| {
        let target = &existing?.value;
        target
            .provider
            .as_ref()
            .map(|p| p.value.clone())
            .or_else(|| {
                methods
                    .iter()
                    .find(|method| target.env.contains_key(method.variable))
                    .map(|method| method.provider.to_owned())
            })
    });
    let offered: Vec<&'static CredentialMethod> = methods
        .iter()
        .filter(|method| provider.as_deref().is_none_or(|p| method.provider == p))
        .collect();
    let method = match request.login {
        Some(login) => {
            let found: Vec<_> = offered.iter().filter(|m| m.method == login).collect();
            match found.as_slice() {
                [only] => **only,
                [] => return Err(no_such_method(harness, methods)),
                several => {
                    let mut providers: Vec<&str> = several.iter().map(|m| m.provider).collect();
                    let last = providers.pop().expect("several");
                    return Err(OpError::new(
                        ErrorCode::UsageError,
                        format!(
                            "{login} on {harness} logs in to {}, or {last}; name one with --provider",
                            providers.join(", ")
                        ),
                    ));
                }
            }
        }
        None => pick_method(cx, harness, &offered, methods)?,
    };
    // Only a gateway's token goes to a URL the user names.
    if request.base_url.is_some()
        && (method.method != LoginMethod::Gateway || method.base_url_variable.is_none())
    {
        return Err(OpError::new(
            ErrorCode::UsageError,
            format!(
                "--base-url does not apply to {} {} on {harness}",
                method.provider, method.method
            ),
        ));
    }
    // A gateway's token goes only to the gateway, whose URL the user names; an empty one would
    // send it to the provider's own API.
    if request.base_url.as_deref().is_none_or(str::is_empty)
        && method.method == LoginMethod::Gateway
        && method.base_url_variable.is_some()
    {
        return Err(OpError::new(
            ErrorCode::UsageError,
            format!(
                "{} {} on {harness} needs --base-url, the gateway's URL",
                method.provider, method.method
            ),
        ));
    }
    Ok((harness, method))
}

/// Asks which of `offered` to use; without a terminal, `--login` is required.
fn pick_method(
    cx: &Context,
    harness: HarnessKind,
    offered: &[&'static CredentialMethod],
    methods: &'static [CredentialMethod],
) -> Result<&'static CredentialMethod, OpError> {
    if offered.is_empty() {
        return Err(no_such_method(harness, methods));
    }
    if cx.interaction() != Interaction::Terminal {
        return Err(OpError::new(
            ErrorCode::UsageError,
            format!(
                "--secret needs --login; {harness} has: {}",
                method_list(methods)
            ),
        ));
    }
    let question = Question::Select {
        message: format!("How does the credential log {harness} in?"),
        header: vec!["METHOD".to_owned()],
        choices: offered
            .iter()
            .map(|method| Choice {
                cells: vec![method_label(method)],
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
            .and_then(|index| offered.get(*index))
            .copied()
            .ok_or_else(|| no_such_method(harness, methods)),
        Ok(_) => Err(OpError::new(ErrorCode::Interrupted, "no method was chosen")),
        Err(error) => Err(error.into()),
    }
}

/// The credentials a target of `kind` can log in with, in the order `config target set` lists
/// them: the rows a frontend's login field offers after the harness's own login.
pub fn credential_methods(kind: HarnessKind) -> &'static [CredentialMethod] {
    adapter_for(kind).map_or(&[], |adapter| adapter.rules().credential_methods)
}

/// `<provider> <method> (<variables>)`, as the picker and the errors list a method.
pub fn method_label(method: &CredentialMethod) -> String {
    let variables: Vec<&str> = std::iter::once(method.variable)
        .chain(
            method
                .base_url_variable
                .filter(|_| method.method == LoginMethod::Gateway),
        )
        .collect();
    format!(
        "{} {} ({})",
        method.provider,
        method.method,
        variables.join(", ")
    )
}

/// The methods of a harness, joined for a message.
fn method_list(methods: &[CredentialMethod]) -> String {
    let labels: Vec<String> = methods.iter().map(method_label).collect();
    labels.join("; ")
}

/// `usage_error` for a provider and method `harness` does not have, listing the ones it has.
pub(crate) fn no_such_method(harness: HarnessKind, methods: &[CredentialMethod]) -> OpError {
    OpError::new(
        ErrorCode::UsageError,
        format!(
            "{harness} has no such login; it has: {}",
            method_list(methods)
        ),
    )
}
