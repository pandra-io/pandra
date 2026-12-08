//! A logical secret's source: the one a `config secret set` request's store flags name, the flags
//! that name a source again, and the keys `[secrets.NAME]` holds for it.

use pandra_config::KeyPath;
use pandra_protocol::{ErrorCode, SecretName};
use pandra_secrets::{AwsSecret, ValueSource};
use toml_edit::{InlineTable, Value};

use super::secret::{StoreChoice, keychain_source};
use crate::OpError;
use crate::prompt::TextCheck;

/// The value source `choice` names for secret `name`.
///
/// # Errors
///
/// `usage_error` for an AWS name without a region, a variable name that is not one, and an empty
/// command.
pub(crate) fn source_of(choice: &StoreChoice, name: &SecretName) -> Result<ValueSource, OpError> {
    let usage = |message: String| OpError::new(ErrorCode::UsageError, message);
    Ok(match choice {
        StoreChoice::Keychain => keychain_source(name),
        StoreChoice::OnePassword { reference, account } => ValueSource::OnePassword {
            reference: reference.clone(),
            account: account.clone(),
        },
        StoreChoice::Bitwarden { item } => match item.split_once('/') {
            Some((item, field)) => ValueSource::Bitwarden {
                item: item.to_owned(),
                field: Some(field.to_owned()),
            },
            None => ValueSource::Bitwarden {
                item: item.clone(),
                field: None,
            },
        },
        StoreChoice::AwsSecretsManager {
            reference,
            json_key,
            region,
            profile,
        } => {
            let secret = if reference.starts_with("arn:") {
                AwsSecret::Arn(reference.clone())
            } else {
                let Some(region) = region else {
                    return Err(usage(format!(
                        "secret \"{}\" names an AWS secret by name; give --region, or use the secret's ARN",
                        name.as_str()
                    )));
                };
                AwsSecret::Named {
                    name: reference.clone(),
                    region: region.clone(),
                }
            };
            ValueSource::AwsSecretsManager {
                secret,
                json_key: json_key.clone(),
                profile: profile.clone(),
            }
        }
        StoreChoice::Env { var } => {
            TextCheck::VariableName.check(var).map_err(usage)?;
            ValueSource::Env { var: var.clone() }
        }
        StoreChoice::File { path } => ValueSource::File { path: path.clone() },
        StoreChoice::Command { command } => {
            if command.trim().is_empty() {
                return Err(usage("--command needs a command".to_owned()));
            }
            ValueSource::Command {
                command: command.clone(),
            }
        }
    })
}

/// The store flags that give `source`, the reverse of [`source_of`].
pub(crate) fn store_choice(source: &ValueSource) -> StoreChoice {
    match source {
        ValueSource::Keychain { .. } => StoreChoice::Keychain,
        ValueSource::OnePassword { reference, account } => StoreChoice::OnePassword {
            reference: reference.clone(),
            account: account.clone(),
        },
        ValueSource::Bitwarden { item, field } => StoreChoice::Bitwarden {
            item: field
                .as_ref()
                .map_or_else(|| item.clone(), |field| format!("{item}/{field}")),
        },
        ValueSource::AwsSecretsManager {
            secret,
            json_key,
            profile,
        } => {
            let (reference, region) = match secret {
                AwsSecret::Arn(arn) => (arn.clone(), None),
                AwsSecret::Named { name, region } => (name.clone(), Some(region.clone())),
            };
            StoreChoice::AwsSecretsManager {
                reference,
                json_key: json_key.clone(),
                region,
                profile: profile.clone(),
            }
        }
        ValueSource::Env { var } => StoreChoice::Env { var: var.clone() },
        ValueSource::File { path } => StoreChoice::File { path: path.clone() },
        ValueSource::Command { command } => StoreChoice::Command {
            command: command.clone(),
        },
    }
}

/// The keys of `[secrets.<name>]` that write `source`, as the specification's forms.
pub(crate) fn written_source(source: &ValueSource) -> Vec<(KeyPath, Value)> {
    let key = |text: &str| KeyPath::new([text]);
    let table = |pairs: &[(&str, &str)]| {
        let mut table = InlineTable::new();
        for (field, value) in pairs {
            table.insert(*field, Value::from(*value));
        }
        table.fmt();
        Value::InlineTable(table)
    };
    match source {
        ValueSource::Keychain { service, account } => vec![(
            key("keychain"),
            table(&[("service", service), ("account", account)]),
        )],
        ValueSource::OnePassword { reference, account } => vec![(
            key("1password"),
            match account {
                Some(account) => table(&[("reference", reference), ("account", account)]),
                None => Value::from(reference.as_str()),
            },
        )],
        ValueSource::Bitwarden { item, field } => vec![(
            key("bitwarden"),
            Value::from(match field {
                Some(field) => format!("{item}/{field}"),
                None => item.clone(),
            }),
        )],
        ValueSource::AwsSecretsManager {
            secret,
            json_key,
            profile,
        } => {
            let mut keys = vec![(
                key("aws-secrets-manager"),
                match secret {
                    AwsSecret::Arn(arn) => Value::from(arn.as_str()),
                    AwsSecret::Named { name, region } => {
                        table(&[("name", name), ("region", region)])
                    }
                },
            )];
            keys.extend(
                profile
                    .iter()
                    .map(|profile| (key("profile"), Value::from(profile.as_str()))),
            );
            keys.extend(
                json_key
                    .iter()
                    .map(|json_key| (key("json-key"), Value::from(json_key.as_str()))),
            );
            keys
        }
        ValueSource::Env { var } => vec![(key("env"), Value::from(var.as_str()))],
        ValueSource::File { path } => {
            vec![(key("file"), Value::from(path.to_string_lossy().as_ref()))]
        }
        ValueSource::Command { command } => vec![(key("command"), Value::from(command.as_str()))],
    }
}
