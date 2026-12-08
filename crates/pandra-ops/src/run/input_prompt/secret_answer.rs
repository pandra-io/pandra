//! The answer of an MCP server's secret input: a saved secret, a typed value, or a source, read
//! once as soon as it is chosen, except in the setup, which only registers where a value is.

use std::fmt::Write as _;

use pandra_package::ShownCommand;
use pandra_protocol::{CommandLine, ErrorCode, SecretName};
use pandra_secrets::{
    SecretError, SecretValue, Secrets, StoreKind, StoreState, ValueSource, secret_override,
};

use super::{
    Answered, MissingInput, NewSecret, PromptContext, Prompted, Questions, Saving, cancelled,
};
use crate::config::secret::not_here;
use crate::config::secret_question::{SecretChoice, SecretQuestion, ask_secret, ask_source_again};
use crate::prompt::sequence::ReadMemo;
use crate::run::secrets::secret_failure;
use crate::{Context, OpError, Remediation};

/// The answer of a secret input, with the secret a new value would define; `None` for one left
/// unset. A saved secret is read at once into `prompted`; a new value is returned to be held under
/// the name the user gives. The setup, which saves every answer, reads a source as `config secret
/// set` registers it and reads no saved secret, as the question for a target's credential does,
/// since a run reads the value where it runs; a source it cannot read is asked again, the reason
/// shown, so a failed read does not lose the answers given before.
pub(super) async fn secret_answer(
    cx: &Context,
    missing: &MissingInput,
    questions: &Questions<'_>,
    context: &PromptContext,
    secrets: &Secrets,
    memo: &ReadMemo,
    prompted: &mut Prompted,
) -> Result<Option<(Answered, Option<NewSecret>)>, OpError> {
    let value = match (context.saving, context.has_keychain) {
        (Saving::Ask, true) => "Value",
        (Saving::Always, _) => "Value to store in the OS keychain",
        _ => "Value for this run only",
    };
    let question = SecretQuestion {
        lead: questions.lead.take(),
        input: Some(&missing.input),
        about: questions.about,
        value,
        optional: !missing.decl.is_required,
        saved: &context.saved_secrets,
        typed: context.saving != Saving::Always || context.has_keychain,
        held: None,
        proposed: &missing.proposed_secret_name,
        cancelled,
    };
    let name = &missing.proposed_secret_name;
    match ask_secret(cx, &question)? {
        SecretChoice::Unset => Ok(None),
        SecretChoice::Saved {
            name: saved,
            source,
        } => {
            // Read once, even when chosen for several inputs; the override wins, as in a run.
            if context.saving != Saving::Always && !prompted.provided.contains_key(saved) {
                let value = match secret_override(saved, cx.env_vars()) {
                    Ok(Some(value)) => Some(value),
                    Ok(None) => {
                        let read = async { read(secrets, saved, source).await.map(Some) };
                        memo.get_or_read(source, Box::pin(read)).await?
                    }
                    Err(error) => return Err(secret_failure(saved, source, &error)),
                };
                if let Some(value) = value {
                    prompted.provided.insert(saved.clone(), value);
                }
            }
            Ok(Some((Answered::Secret(saved.clone()), None)))
        }
        SecretChoice::Typed(value) => Ok(Some((
            Answered::New(Some(value)),
            Some(NewSecret::Keychain),
        ))),
        // Not offered: the question names no keychain item.
        SecretChoice::Held => Err(cancelled()),
        SecretChoice::Source(mut source) => {
            let setup = context.saving == Saving::Always;
            let value = loop {
                // The setup registers a variable or a file that is not there, as `config secret
                // set` does; a run needs the value now.
                let registers = setup && matches!(source.kind(), StoreKind::Env | StoreKind::File);
                let read = async {
                    match secrets.resolve(&source).await {
                        Ok(value) => Ok(Some(value)),
                        Err(SecretError::Missing { .. }) if registers => Ok(None),
                        Err(error) if setup && needs_a_session(&error) => Err(secret_failure(
                            name, &source, &error,
                        )
                        .with_remediation(Remediation {
                            command: CommandLine::new(std::iter::empty::<&str>()),
                            needs_user: true,
                            description: SESSION_ELSEWHERE.to_owned(),
                        })),
                        Err(error) => Err(secret_failure(name, &source, &error)),
                    }
                };
                match memo.get_or_read(&source, Box::pin(read)).await {
                    Ok(value) => break value,
                    // The setup asks again rather than lose every answer given before; a read
                    // that a signal stopped still ends it.
                    Err(error) if setup && error.code() != ErrorCode::Interrupted => {
                        source = ask_source_again(cx, &question, &source, &refusal(&error))?;
                    }
                    Err(error) => return Err(error),
                }
            };
            if value.is_none() {
                prompted.warnings.push(not_here(&source));
            }
            Ok(Some((
                Answered::New(value),
                Some(NewSecret::Source(source)),
            )))
        }
    }
}

/// What the setup adds to a store's steps that end with a session the user exports in a shell.
const SESSION_ELSEWHERE: &str = "A session exported in another shell reaches only a setup started from that shell: choose another source, or run the setup again from there";

/// Whether `error` is a 1Password or Bitwarden that wants a sign-in or an unlock, whose session a
/// shell exports, where the running setup cannot read it.
fn needs_a_session(error: &SecretError) -> bool {
    matches!(
        error,
        SecretError::StoreUnavailable {
            kind: StoreKind::OnePassword | StoreKind::Bitwarden,
            state: StoreState::Locked | StoreState::NeedsSignIn,
        }
    )
}

/// Why a read failed, as the lines before the question asked again show it: the error's message,
/// then each of its steps, the command on a line of its own.
fn refusal(error: &OpError) -> String {
    let mut text = error.message().to_owned();
    for step in error.remediation() {
        let description = &step.description;
        if step.command.args().is_empty() {
            let _ = write!(text, "\n{description}");
        } else {
            let command = ShownCommand(step.command.render());
            let _ = write!(text, "\nTo {description}:\n  {command}");
        }
    }
    text
}

/// Reads `source` once for the secret `name`.
async fn read(
    secrets: &Secrets,
    name: &SecretName,
    source: &ValueSource,
) -> Result<SecretValue, OpError> {
    secrets
        .resolve(source)
        .await
        .map_err(|error| secret_failure(name, source, &error))
}
