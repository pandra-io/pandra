//! `pandra config secret check`: reads a logical secret's value once, as a run reads it, and says
//! whether it resolves, never what it is.

use std::path::Path;

use pandra_package::{Untrusted, shell_command_escapes};
use pandra_protocol::{CommandLine, ErrorCode, SCHEMA_VERSION, SecretCheckDocument, SecretName};
use pandra_secrets::{SecretError, Secrets, StoreKind, Unreadable, ValueSource, secret_override};
use serde_json::json;

use super::load::load;
use super::secret::{define_secret_step, secrets_parts, shown};
use crate::run::secrets::{secret_error_code, store_unavailable, store_word};
use crate::{Context, OpError, Remediation};

/// Reads secret `name` once, `PANDRA_SECRET_<NAME>` first, and says that it resolves. Nothing is
/// written, so a nested invocation may run it.
///
/// # Errors
///
/// `usage_error` for a secret the file does not define; `configuration_not_found` and
/// `configuration_invalid` as reading the file gives them; and, for a value that cannot be read,
/// the code a run gives it, such as `secret_missing` for an `env` variable that is not set,
/// with the store's step or, for a `command` source, the step that runs it.
pub async fn config_secret_check(
    cx: &Context,
    name: SecretName,
) -> Result<SecretCheckDocument, OpError> {
    let read = load(cx)?;
    let config = read.configuration();
    let Some(secret) = config.and_then(|config| config.secrets.get(&name)) else {
        return Err(OpError::new(
            ErrorCode::UsageError,
            format!("no secret \"{}\" is defined", name.as_str()),
        )
        .with_remediation(define_secret_step(cx, &name)));
    };
    let source = &secret.value.source;
    match secret_override(&name, cx.env_vars()) {
        Ok(Some(_)) => {}
        Ok(None) => {
            let parts = secrets_parts(cx, config);
            let command_dir = parts.command_dir.clone();
            Secrets::new(parts)
                .resolve(source)
                .await
                .map_err(|error| check_failure(&name, (source, &command_dir), &error))?;
        }
        Err(error) => {
            let source = ValueSource::Env {
                var: name.env_var(),
            };
            return Err(check_failure(&name, (&source, Path::new("")), &error));
        }
    }
    Ok(SecretCheckDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        secret: name.as_str().to_owned(),
        resolves: true,
        shown: Some(shown(cx, &name, source, secret.at.line)),
    })
}

/// The error of a value `config secret check` could not read: the code a run gives it, a message
/// that names the store, the reference, and the kind of failure, and one step, to run a `command`
/// source itself or the store's own step. Nothing a child process wrote reaches it, since that
/// text can hold the value.
/// `command_dir` is where a `command` source runs, which its step changes to first.
fn check_failure(
    name: &SecretName,
    (source, command_dir): (&ValueSource, &Path),
    error: &SecretError,
) -> OpError {
    let kind = source.kind();
    let prefix = format!(
        "secret \"{}\" ({} {})",
        name.as_str(),
        store_word(kind),
        Untrusted(source.reference())
    );
    let problem = match error {
        SecretError::StoreUnavailable { state, .. } => {
            let (message, steps) = store_unavailable(name, source, state, &prefix);
            return failure(error, message, steps, name, kind);
        }
        SecretError::Missing { .. } => "no value there".to_owned(),
        SecretError::Unreadable { problem, .. } => unreadable_kind(problem),
        SecretError::InvalidReference { reason, .. } => {
            format!("the reference is not valid: {reason}")
        }
        SecretError::Exists { .. } => "a value already exists".to_owned(),
        SecretError::Offline { what, .. } => {
            format!("offline, and {} is not downloaded yet", Untrusted(what))
        }
        SecretError::Cancelled => "cancelled".to_owned(),
    };
    let steps = match (error, source) {
        (SecretError::Unreadable { .. }, ValueSource::Command { command }) => {
            vec![run_command_step(name, command, command_dir)]
        }
        _ => Vec::new(),
    };
    failure(error, format!("{prefix}: {problem}"), steps, name, kind)
}

/// The step that runs a failing `command` source itself, where it runs, so its own error shows:
/// `/bin/sh -c 'cd "$1" && exec /bin/sh -c "$2"' sh DIR COMMAND`, which runs nothing when the
/// directory is gone. A command or a
/// directory with a character that human output shows escaped, such as a line break, cannot be
/// copied from that output as one line, so the step then only says what to run and where.
fn run_command_step(name: &SecretName, command: &str, command_dir: &Path) -> Remediation {
    let dir = command_dir.to_string_lossy();
    if command
        .chars()
        .chain(dir.chars())
        .any(shell_command_escapes)
    {
        return Remediation {
            command: CommandLine::new(Vec::<String>::new()),
            needs_user: true,
            description: format!(
                "Run the command of [secrets.{}] in {} to see why it fails",
                name.as_str(),
                Untrusted(&dir)
            ),
        };
    }
    // The directory and the command are arguments of their own, so a failed `cd` runs no part of
    // a command that holds `;` or `&&`.
    Remediation {
        command: CommandLine::new([
            "/bin/sh",
            "-c",
            "cd \"$1\" && exec /bin/sh -c \"$2\"",
            "sh",
            &dir,
            command,
        ]),
        needs_user: true,
        description: "run the command to see why it fails".to_owned(),
    }
}

/// The error of [`check_failure`] from its parts.
fn failure(
    error: &SecretError,
    message: String,
    steps: Vec<Remediation>,
    name: &SecretName,
    kind: StoreKind,
) -> OpError {
    OpError::new(secret_error_code(error), message)
        .with_remediations(steps)
        .with_details(json!({ "secret": name.as_str(), "store": kind.as_str() }))
}

/// The kind of a failed read, without the standard error a command or a store's tool wrote.
fn unreadable_kind(problem: &Unreadable) -> String {
    match problem {
        Unreadable::NotUtf8 => "the value is not UTF-8".to_owned(),
        Unreadable::Empty { .. } => "the command printed nothing".to_owned(),
        Unreadable::Io(error) => Untrusted(&error.to_string()).to_string(),
        Unreadable::CommandFailed {
            exit: Some(code), ..
        } => {
            format!("the command failed (exit {code})")
        }
        Unreadable::CommandFailed { exit: None, .. } => {
            "the command was killed by a signal".to_owned()
        }
        Unreadable::Timeout { limit, .. } => {
            format!("no answer in {} seconds", limit.as_secs_f64())
        }
        Unreadable::Tool { program, .. } => format!("{program} failed"),
        Unreadable::Other(text) => Untrusted(text).to_string(),
    }
}
