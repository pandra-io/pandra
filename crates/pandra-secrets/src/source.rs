//! Where a secret's value comes from, and the states of the stores that hold values.

use std::path::PathBuf;

/// The source of one secret's value, as the configuration names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueSource {
    /// An item of the OS keychain.
    Keychain {
        /// The item's service.
        service: String,
        /// The item's account.
        account: String,
    },
    /// An environment variable of the snapshot.
    Env {
        /// The variable's name.
        var: String,
    },
    /// A file, read whole.
    File {
        /// The file's path.
        path: PathBuf,
    },
    /// A shell command whose standard output is the value.
    Command {
        /// The command line `/bin/sh -c` runs.
        command: String,
    },
    /// A 1Password field.
    OnePassword {
        /// The `op://` secret reference.
        reference: String,
        /// The 1Password account to use, when not the default.
        account: Option<String>,
    },
    /// A Bitwarden item, or one field of it.
    Bitwarden {
        /// The item's name or ID.
        item: String,
        /// The field, when not the password.
        field: Option<String>,
    },
    /// An AWS Secrets Manager secret, or one key of its JSON.
    AwsSecretsManager {
        /// The secret.
        secret: AwsSecret,
        /// The key of the secret's JSON object whose value is the value.
        json_key: Option<String>,
        /// The AWS profile, when not the default.
        profile: Option<String>,
    },
}

/// How an AWS Secrets Manager secret is named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AwsSecret {
    /// Its ARN, which carries the region.
    Arn(String),
    /// Its name and region.
    Named {
        /// The secret's name.
        name: String,
        /// The region it is in.
        region: String,
    },
}

impl ValueSource {
    /// The kind of store the source reads.
    pub fn kind(&self) -> StoreKind {
        match self {
            Self::Keychain { .. } => StoreKind::Keychain,
            Self::Env { .. } => StoreKind::Env,
            Self::File { .. } => StoreKind::File,
            Self::Command { .. } => StoreKind::Command,
            Self::OnePassword { .. } => StoreKind::OnePassword,
            Self::Bitwarden { .. } => StoreKind::Bitwarden,
            Self::AwsSecretsManager { .. } => StoreKind::AwsSecretsManager,
        }
    }

    /// The text an error shows for the source: the variable, path, command, `op://` reference,
    /// `item/field`, `service/account`, ARN, or name. Never a value.
    pub fn reference(&self) -> String {
        match self {
            Self::Keychain { service, account } => format!("{service}/{account}"),
            Self::Env { var } => var.clone(),
            Self::File { path } => path.display().to_string(),
            Self::Command { command } => command.clone(),
            Self::OnePassword { reference, .. } => reference.clone(),
            Self::Bitwarden { item, field } => match field {
                Some(field) => format!("{item}/{field}"),
                None => item.clone(),
            },
            Self::AwsSecretsManager { secret, .. } => match secret {
                AwsSecret::Arn(arn) => arn.clone(),
                AwsSecret::Named { name, .. } => name.clone(),
            },
        }
    }
}

/// The kinds of store a value can come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StoreKind {
    /// The OS keychain.
    Keychain,
    /// An environment variable.
    Env,
    /// A file.
    File,
    /// A command.
    Command,
    /// 1Password.
    OnePassword,
    /// Bitwarden.
    Bitwarden,
    /// AWS Secrets Manager.
    AwsSecretsManager,
}

impl StoreKind {
    /// The configuration key that names the kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keychain => "keychain",
            Self::Env => "env",
            Self::File => "file",
            Self::Command => "command",
            Self::OnePassword => "1password",
            Self::Bitwarden => "bitwarden",
            Self::AwsSecretsManager => "aws-secrets-manager",
        }
    }
}

/// Why a store cannot be used, as [`SecretError::StoreUnavailable`](crate::SecretError) carries
/// it. There is no state check, so there is no `Ready`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreState {
    /// The store's tool is installed but not signed in.
    NeedsSignIn,
    /// The store is locked.
    Locked,
    /// The store's program is not installed.
    NotInstalled {
        /// The program as the user knows it.
        program: &'static str,
    },
    /// The store has no credentials to use.
    NoCredentials,
    /// The store cannot be used here, whatever the cause: no keychain that can be reached, a tool
    /// that did not start, a failed download.
    Unavailable {
        /// What went wrong.
        reason: String,
    },
}

/// Whether a write may replace an existing value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteMode {
    /// Fail when a value exists.
    Create,
    /// Replace an existing value.
    Replace,
}
