//! 1Password, Bitwarden, and AWS Secrets Manager through the pinned fnox: the configuration of
//! one source, the checks of its reference, the classification of fnox's reports, and AWS's
//! `json-key`.

use pandra_fs::{CancelToken, EnvVars, find_program};

use crate::error::{SecretError, StripNewline, Unreadable, check_value};
use crate::fnox::run::{FNOX_SECRET_KEY, FnoxCall, FnoxRunner};
use crate::fnox::{FnoxStore, fnox_tool_name, report_message};
use crate::source::{AwsSecret, StoreState, ValueSource};
use crate::value::SecretValue;

/// The provider name of every configuration.
const PROVIDER: &str = "store";

/// The fnox configuration for one source: provider `store` and secret `PANDRA_VALUE`.
pub(crate) fn fnox_config(source: &ValueSource) -> Result<String, SecretError> {
    let mut provider = toml_edit::Table::new();
    let value = match source {
        ValueSource::OnePassword { reference, account } => {
            provider.insert("type", toml_edit::value("1password"));
            if let Some(account) = account {
                provider.insert("account", toml_edit::value(account.as_str()));
            }
            reference.clone()
        }
        ValueSource::Bitwarden { item, field } => {
            provider.insert("type", toml_edit::value("bitwarden"));
            match field {
                Some(field) => format!("{item}/{field}"),
                None => item.clone(),
            }
        }
        ValueSource::AwsSecretsManager {
            secret, profile, ..
        } => {
            provider.insert("type", toml_edit::value("aws-sm"));
            let region = aws_region(secret).map_err(|reason| invalid(source, reason))?;
            provider.insert("region", toml_edit::value(region));
            if let Some(profile) = profile {
                provider.insert("profile", toml_edit::value(profile.as_str()));
            }
            match secret {
                AwsSecret::Arn(arn) => arn.clone(),
                AwsSecret::Named { name, .. } => name.clone(),
            }
        }
        ValueSource::Keychain { .. }
        | ValueSource::Env { .. }
        | ValueSource::File { .. }
        | ValueSource::Command { .. } => {
            unreachable!("only the fnox stores are configured for fnox")
        }
    };
    let mut providers = toml_edit::Table::new();
    providers.insert(PROVIDER, toml_edit::Item::Table(provider));
    let mut secret = toml_edit::InlineTable::new();
    secret.insert("provider", PROVIDER.into());
    secret.insert("value", value.into());
    let mut secrets = toml_edit::Table::new();
    secrets.insert(FNOX_SECRET_KEY, toml_edit::value(secret));
    let mut document = toml_edit::DocumentMut::new();
    document.insert("providers", toml_edit::Item::Table(providers));
    document.insert("secrets", toml_edit::Item::Table(secrets));
    Ok(document.to_string())
}

/// Checks a fnox store's reference as the spec defines each store's references.
pub(crate) fn validate_reference(source: &ValueSource) -> Result<(), SecretError> {
    let reason = match source {
        ValueSource::OnePassword { reference, .. } => one_password_problem(reference),
        ValueSource::Bitwarden { item, field } => {
            if item.is_empty() || item.contains('/') {
                Some("the item must be non-empty and cannot contain '/'")
            } else if field
                .as_ref()
                .is_some_and(|f| f.is_empty() || f.contains('/'))
            {
                Some("the field must be non-empty and cannot contain '/'")
            } else {
                None
            }
        }
        ValueSource::AwsSecretsManager {
            secret, json_key, ..
        } => aws_region(secret).err().or_else(|| {
            json_key
                .as_ref()
                .is_some_and(String::is_empty)
                .then_some("json-key cannot be empty")
        }),
        ValueSource::Keychain { .. }
        | ValueSource::Env { .. }
        | ValueSource::File { .. }
        | ValueSource::Command { .. } => None,
    };
    reason.map_or(Ok(()), |reason| Err(invalid(source, reason)))
}

fn one_password_problem(reference: &str) -> Option<&'static str> {
    const FORMS: &str =
        "only op://vault/item/field and op://vault/item/section/field references are accepted";
    let Some(path) = reference.strip_prefix("op://") else {
        return Some(FORMS);
    };
    let segments: Vec<&str> = path.split('/').collect();
    let well_formed = matches!(segments.len(), 3 | 4)
        && segments.iter().all(|segment| !segment.is_empty())
        && !path.contains('?');
    (!well_formed).then_some(FORMS)
}

fn invalid(source: &ValueSource, reason: &'static str) -> SecretError {
    SecretError::InvalidReference {
        kind: source.kind(),
        reference: source.reference(),
        reason,
    }
}

/// The AWS region: the ARN's fourth segment, or the region the table names.
pub(crate) fn aws_region(secret: &AwsSecret) -> Result<&str, &'static str> {
    match secret {
        AwsSecret::Arn(arn) => {
            let parts: Vec<&str> = arn.split(':').collect();
            match parts.as_slice() {
                [
                    "arn",
                    partition,
                    "secretsmanager",
                    region,
                    account,
                    "secret",
                    name,
                ] if !partition.is_empty()
                    && !region.is_empty()
                    && !account.is_empty()
                    && !name.is_empty() =>
                {
                    Ok(region)
                }
                [_, _, _, _, _, _, _, _, ..] => {
                    Err("a version stage or id is not allowed; use the secret's ARN alone")
                }
                _ => Err(
                    "an ARN must have the form arn:<partition>:secretsmanager:<region>:<account>:secret:<name>",
                ),
            }
        }
        AwsSecret::Named { name, region } => {
            if name.is_empty() || region.is_empty() {
                Err("a secret named without its ARN needs a name and a region")
            } else {
                Ok(region)
            }
        }
    }
}

/// What a failed fnox call means.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FnoxFailure {
    /// The secret is not there.
    Missing,
    /// The store cannot be used, in this state.
    Store(StoreState),
    /// Anything else, shown with the report's message.
    Other,
}

/// Classifies a fnox report by its diagnostic code (recorded in `data/fnox/scenarios/`), matching
/// the message only for Bitwarden's missing item and its locked vault.
pub(crate) fn classify_failure(kind: FnoxStore, stderr: &str) -> FnoxFailure {
    let code = diagnostic_code(stderr);
    // A quoted reference is the user's own text and must not read as a failure kind, as fnox's
    // `op_failure` does for 1Password.
    let message = without_quoted_references(&report_message(stderr)).to_lowercase();
    match (kind, code) {
        (_, Some("secret_not_found")) => FnoxFailure::Missing,
        (FnoxStore::Bitwarden, Some("cli_failed")) if message.ends_with(": not found.") => {
            FnoxFailure::Missing
        }
        // `bw` prints `Vault is locked.`, which fnox matches only in lower case.
        (FnoxStore::Bitwarden, Some("cli_failed")) if message.contains("vault is locked") => {
            FnoxFailure::Store(StoreState::Locked)
        }
        (FnoxStore::Bitwarden, Some("auth_failed"))
            if ["vault is locked", "session key is invalid", "bw_session"]
                .iter()
                .any(|phrase| message.contains(phrase)) =>
        {
            FnoxFailure::Store(StoreState::Locked)
        }
        (FnoxStore::OnePassword | FnoxStore::Bitwarden, Some("auth_failed")) => {
            FnoxFailure::Store(StoreState::NeedsSignIn)
        }
        (FnoxStore::Aws, Some("auth_failed")) => FnoxFailure::Store(StoreState::NoCredentials),
        (FnoxStore::OnePassword, Some("cli_not_found")) => {
            FnoxFailure::Store(StoreState::NotInstalled { program: "op" })
        }
        (FnoxStore::Bitwarden, Some("cli_not_found")) => {
            FnoxFailure::Store(StoreState::NotInstalled { program: "bw" })
        }
        _ => FnoxFailure::Other,
    }
}

/// The `X` of the report's `fnox::provider::X` code.
fn diagnostic_code(stderr: &str) -> Option<&str> {
    let start = stderr.find("fnox::provider::")? + "fnox::provider::".len();
    let rest = &stderr[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

/// The message with every single-quoted `'op://...'` reference replaced by `''`.
fn without_quoted_references(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(start) = rest.find("'op://") {
        let after = &rest[start + 1..];
        let Some(end) = after.find('\'') else {
            break;
        };
        out.push_str(&rest[..start]);
        out.push_str("''");
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// The value of `key` in the secret's JSON object: a string as it is, a number or boolean as
/// JSON prints it; `null`, arrays, and objects are refused.
pub(crate) fn apply_json_key(value: SecretValue, key: &str) -> Result<SecretValue, Unreadable> {
    let not_an_object = || Unreadable::Other("the secret is not a JSON object".to_owned());
    let parsed: serde_json::Value =
        serde_json::from_str(value.expose()).map_err(|_| not_an_object())?;
    drop(value);
    let serde_json::Value::Object(mut object) = parsed else {
        return Err(not_an_object());
    };
    let text = match object.remove(key) {
        None => {
            return Err(Unreadable::Other(format!(
                "the secret has no key \"{key}\""
            )));
        }
        Some(serde_json::Value::String(text)) => text,
        Some(serde_json::Value::Number(number)) => number.to_string(),
        Some(serde_json::Value::Bool(flag)) => flag.to_string(),
        Some(_) => {
            return Err(Unreadable::Other(format!(
                "the key \"{key}\" holds no string, number, or boolean"
            )));
        }
    };
    Ok(SecretValue::new(text))
}

/// What a fnox store needs before the tool is obtained or run: a valid reference, `op` or `bw`
/// on `PATH`, and Bitwarden's `BW_SESSION`, so a missing one is refused before anything is
/// downloaded.
pub(crate) fn check_prerequisites(
    store: FnoxStore,
    source: &ValueSource,
    env: &EnvVars,
) -> Result<(), SecretError> {
    validate_reference(source)?;
    let state = match store {
        FnoxStore::OnePassword if find_program("op", env).is_none() => {
            StoreState::NotInstalled { program: "op" }
        }
        FnoxStore::Bitwarden if find_program("bw", env).is_none() => {
            StoreState::NotInstalled { program: "bw" }
        }
        FnoxStore::Bitwarden if env.get("BW_SESSION").is_none() => StoreState::Locked,
        _ => return Ok(()),
    };
    Err(SecretError::StoreUnavailable {
        kind: store.kind(),
        state,
    })
}

/// Reads a 1Password, Bitwarden, or AWS Secrets Manager source through fnox, once
/// [`check_prerequisites`] has passed.
pub(crate) async fn read_fnox_store(
    runner: &FnoxRunner,
    store: FnoxStore,
    source: &ValueSource,
    env: &EnvVars,
    cancel: &CancelToken,
) -> Result<SecretValue, SecretError> {
    let kind = store.kind();
    let unavailable = |state| SecretError::StoreUnavailable { kind, state };
    let reference = source.reference();
    let config = fnox_config(source)?;
    let output = runner
        .run(
            FnoxCall {
                kind: store,
                reference: &reference,
                config: &config,
            },
            env,
            cancel,
        )
        .await?;
    let unreadable = |problem| SecretError::Unreadable {
        kind,
        reference: reference.clone(),
        problem,
    };
    if output.status == Some(0) {
        let value = check_value(output.stdout, StripNewline::One).map_err(unreadable)?;
        return match source {
            ValueSource::AwsSecretsManager {
                json_key: Some(key),
                ..
            } => apply_json_key(value, key).map_err(unreadable),
            _ => Ok(value),
        };
    }
    Err(match classify_failure(store, &output.stderr_text()) {
        FnoxFailure::Missing => SecretError::Missing {
            kind,
            reference: reference.clone(),
        },
        FnoxFailure::Store(state) => unavailable(state),
        FnoxFailure::Other => unreadable(Unreadable::Tool {
            program: fnox_tool_name(store),
            stderr: report_message(&output.stderr_text()),
        }),
    })
}

#[cfg(test)]
mod tests;
