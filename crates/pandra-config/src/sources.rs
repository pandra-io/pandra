//! Value sources as the file writes them, and logical secrets.

use std::path::Path;

use pandra_protocol::SecretName;
use pandra_secrets::{AwsSecret, KEYCHAIN_SERVICE, ValueSource};
use toml_edit::{Item, TableLike};

use crate::HeaderTemplate;
use crate::model::resolve_path;
use crate::model::segment;
use crate::read::{Rule, Walk};

/// A value as the file writes it: a literal, or a logical secret by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueSpec {
    /// The text itself.
    Literal(String),
    /// `{ secret = NAME }`, with a header template under `[mcp.<name>] inputs`.
    Secret {
        /// The logical secret.
        name: SecretName,
        /// `format`: the whole-header template the value is sent with.
        format: Option<HeaderTemplate>,
    },
}

/// A logical secret: its name, where its value comes from, and the variable it reads when it is
/// an `env` source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalSecret {
    /// The name.
    pub name: SecretName,
    /// The source, with a `file` path already resolved.
    pub source: ValueSource,
    /// `Some(VAR)` when the source is `env = "VAR"`, read from the environment Pandra started
    /// with.
    pub env: Option<String>,
}

/// The keys of `[secrets.<name>]` that name a source.
const SOURCE_KEYS: &[&str] = &[
    "1password",
    "bitwarden",
    "keychain",
    "env",
    "file",
    "aws-secrets-manager",
    "command",
];

/// Reads `[secrets.<name>]` at `line`: exactly one source, and `profile` and `json-key` beside an
/// AWS source. Problems go to `walk`, and the secret is `None` then.
pub(crate) fn parse_secret(
    walk: &mut Walk<'_>,
    name: &SecretName,
    table: &dyn TableLike,
    line: u32,
    dir: &Path,
    home: &Path,
) -> Option<LogicalSecret> {
    let prefix = format!("secrets.{}", name.as_str());
    let mut sources = Vec::new();
    let mut aws_keys = Vec::new();
    for (key, item, key_line) in walk.entries(table) {
        if SOURCE_KEYS.contains(&key) {
            sources.push((key, item, key_line));
        } else if key == "profile" || key == "json-key" {
            aws_keys.push((key, item, key_line));
        } else {
            walk.issue(
                format!("{prefix}.{}", segment(key)),
                key_line,
                Rule::UnknownKey,
            );
        }
    }
    let [(kind, item, key_line)] = sources[..] else {
        walk.issue(prefix, line, Rule::OneSource);
        return None;
    };
    if kind != "aws-secrets-manager" {
        for (aws_key, _, aws_line) in &aws_keys {
            walk.issue(format!("{prefix}.{aws_key}"), *aws_line, Rule::UnknownKey);
        }
    }
    let (source, env) = source(walk, &prefix, (kind, item, key_line), aws_keys, dir, home)?;
    Some(LogicalSecret {
        name: name.clone(),
        source,
        env,
    })
}

/// The value source `kind` at `key_line`, with the variable it reads when it is `env`.
fn source(
    walk: &mut Walk<'_>,
    prefix: &str,
    (kind, item, key_line): (&str, &Item, u32),
    aws_keys: Vec<(&str, &Item, u32)>,
    dir: &Path,
    home: &Path,
) -> Option<(ValueSource, Option<String>)> {
    let key = format!("{prefix}.{kind}");
    let mut env = None;
    let source = match kind {
        "1password" => one_password(walk, &key, key_line, item)?,
        "bitwarden" => {
            let text = walk.string(&key, key_line, item)?;
            let (item, field) = match text.split_once('/') {
                Some((item, field)) => (item.to_owned(), Some(field.to_owned())),
                None => (text, None),
            };
            ValueSource::Bitwarden { item, field }
        }
        "keychain" => {
            let table = walk.table(&key, key_line, item)?;
            let [service, account] = walk.fields(&key, key_line, table, ["service", "account"], 2);
            let (service, account) = (service?, account?);
            if service != KEYCHAIN_SERVICE {
                walk.issue(
                    key,
                    key_line,
                    Rule::ForeignKeychainItem { service, account },
                );
                return None;
            }
            ValueSource::Keychain { service, account }
        }
        "env" => {
            let var = walk.string(&key, key_line, item)?;
            if var.is_empty() || var.contains(['=', '\0']) {
                walk.invalid(key, key_line, "a variable name");
                return None;
            }
            env = Some(var.clone());
            ValueSource::Env { var }
        }
        "file" => {
            let path = walk.string(&key, key_line, item)?;
            ValueSource::File {
                path: resolve_path(dir, Path::new(&path), home),
            }
        }
        "aws-secrets-manager" => {
            let secret = aws_secret(walk, &key, key_line, item)?;
            let mut json_key = None;
            let mut profile = None;
            for (aws_key, item, aws_line) in aws_keys {
                let value = walk.string(&format!("{prefix}.{aws_key}"), aws_line, item)?;
                if aws_key == "profile" {
                    profile = Some(value);
                } else {
                    json_key = Some(value);
                }
            }
            ValueSource::AwsSecretsManager {
                secret,
                json_key,
                profile,
            }
        }
        _ => {
            let command = walk.string(&key, key_line, item)?;
            if command.trim().is_empty() {
                walk.invalid(key, key_line, "a command");
                return None;
            }
            ValueSource::Command { command }
        }
    };
    Some((source, env))
}

/// `1password = "op://..."` or `{ reference, account }`.
fn one_password(walk: &mut Walk<'_>, key: &str, line: u32, item: &Item) -> Option<ValueSource> {
    if let Some(reference) = item.as_str() {
        return Some(ValueSource::OnePassword {
            reference: reference.to_owned(),
            account: None,
        });
    }
    let Some(table) = item.as_table_like() else {
        walk.shape(key, line, "a table or a string");
        return None;
    };
    let [reference, account] = walk.fields(key, line, table, ["reference", "account"], 1);
    Some(ValueSource::OnePassword {
        reference: reference?,
        account,
    })
}

/// `aws-secrets-manager = "arn:..."` or `{ name, region }`.
fn aws_secret(walk: &mut Walk<'_>, key: &str, line: u32, item: &Item) -> Option<AwsSecret> {
    if let Some(text) = item.as_str() {
        if text.starts_with("arn:") {
            return Some(AwsSecret::Arn(text.to_owned()));
        }
        walk.invalid(key, line, "an ARN, or a table { name, region }");
        return None;
    }
    let Some(table) = item.as_table_like() else {
        walk.shape(key, line, "a table or a string");
        return None;
    };
    let [name, region] = walk.fields(key, line, table, ["name", "region"], 2);
    Some(AwsSecret::Named {
        name: name?,
        region: region?,
    })
}
