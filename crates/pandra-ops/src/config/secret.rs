//! `pandra config secret set`, `list`, and `remove`: logical secrets, by the store and reference that
//! hold each value. Only the keychain is written; every other store is registered after one
//! successful read.

use std::path::PathBuf;

use pandra_config::{ConfigEditor, Configuration, KeyPath};
use pandra_package::Untrusted;
use pandra_protocol::{
    CommandLine, ErrorCode, Issue, IssueCode, ListedSecret, SCHEMA_VERSION, SecretListDocument,
    SecretName, SecretRemoveDocument, SecretSetDocument, ShownSecret, StoredValue, WriteAction,
};
use pandra_secrets::{
    KeychainAccess, SecretError, SecretValue, Secrets, SecretsParts, StoreKind, ValueSource,
    WriteMode, override_var,
};
use serde_json::json;
use zeroize::Zeroizing;

use super::load::{load, load_for_write, refuse_still_used};
use super::nested::refuse_if_nested;
use super::part::remove_part;
use super::secret_keychain::{RemovedItem, delete_removed, removed_item};
use super::secret_question::{About, SecretChoice, SecretQuestion, ask_secret};
use super::secret_source::{source_of, written_source};
use super::users::{Reference, References, secret_used_by};
use super::write::{validated, with_editor, with_editor_then};
use crate::prompt::sequence::in_sequence;
use crate::prompt::{PromptError, Prompter, SecretAnswer};
use crate::remedy::config_command;
use crate::run::secrets::secret_failure;
use crate::{Context, Force, OpError, Remediation};

pub(crate) use pandra_secrets::KEYCHAIN_SERVICE;

/// What `pandra config secret set` registers.
#[derive(Debug)]
pub struct SecretSetRequest {
    /// The logical secret.
    pub name: SecretName,
    /// The store and reference that hold the value; `None` asks for it on a terminal.
    pub store: Option<StoreChoice>,
    /// Whether a value is written to a keychain item that already holds one.
    pub replace: Replace,
    /// Where a value to write comes from.
    pub input: SecretInput,
}

/// Whether `pandra config secret set` writes a keychain item that already holds a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replace {
    /// Without `--replace`: an item that holds a value keeps it.
    No,
    /// `--replace`: the item is written whatever it holds.
    Yes,
    /// The item is written whatever it holds, but only while the file's secret already reads it,
    /// checked under the configuration lock: a frontend that offered to replace the value the
    /// secret reads never overwrites an item the file no longer reads.
    ItemRead,
}

impl Replace {
    /// Whether the item is written whatever it holds.
    pub(crate) fn replaces(self) -> bool {
        self != Self::No
    }
}

/// The store of `pandra config secret set`, with its flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreChoice {
    /// `--keychain`: the OS keychain, which Pandra writes.
    Keychain,
    /// `--aws-secrets-manager`.
    AwsSecretsManager {
        /// An ARN, or a name that needs `region`.
        reference: String,
        /// `--json-key`.
        json_key: Option<String>,
        /// `--region`.
        region: Option<String>,
        /// `--profile`.
        profile: Option<String>,
    },
    /// `--1password`.
    OnePassword {
        /// The `op://` reference.
        reference: String,
        /// `--account`.
        account: Option<String>,
    },
    /// `--bitwarden`: `ITEM` or `ITEM/FIELD`.
    Bitwarden {
        /// The item, and the field after the first `/`.
        item: String,
    },
    /// `--env`.
    Env {
        /// The variable.
        var: String,
    },
    /// `--file`, an absolute path.
    File {
        /// The file.
        path: PathBuf,
    },
    /// `--command`.
    Command {
        /// The command line `/bin/sh -c` runs.
        command: String,
    },
}

/// Where the value of `config secret set` comes from: a hidden prompt on a terminal, standard
/// input read before the command started, or a value already typed.
pub enum SecretInput {
    /// Ask on the terminal without echo.
    Prompt,
    /// The bytes of standard input: all of it for the keychain or a store still to be asked for,
    /// and for another store only what it already held, at most one byte, enough to refuse it.
    Stdin(Zeroizing<Vec<u8>>),
    /// A value the caller already holds, such as one typed at the question for the store.
    Given(SecretValue),
    /// A source other than the keychain that the caller's questions already read once, with
    /// the value's length and the warning that read gave: registering it reads nothing again.
    AlreadyRead {
        /// The value's length, when the read gave one.
        length: Option<u32>,
        /// The warning of a variable or a file that is not there.
        warning: Option<Issue>,
    },
}

/// Shows only which input it is: piped bytes and a given value can be a secret.
impl std::fmt::Debug for SecretInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Prompt => f.write_str("Prompt"),
            Self::Stdin(bytes) => write!(f, "Stdin({} bytes)", bytes.len()),
            Self::Given(_) => f.write_str("Given"),
            Self::AlreadyRead { .. } => f.write_str("AlreadyRead"),
        }
    }
}

/// How the question for a new secret's store was answered. No `Debug`: `Typed` holds a value.
pub(crate) enum NewSecret {
    /// A value typed at the hidden prompt, to store in the keychain item `pandra/NAME`.
    Typed(SecretValue),
    /// The value the keychain item `pandra/NAME` already holds.
    Held,
    /// A source, not read.
    Source(ValueSource),
}

/// Asks how the value of new secret `name` is given, the questions of `config secret set` without a
/// source flag, in one sequence: the value the keychain item `pandra/NAME` already holds, or a
/// value to type there when the keychain can take one, then a source. It looks the item up but
/// reads, stores, and writes nothing.
///
/// # Errors
///
/// `interrupted` with `no secret was registered` when a question is cancelled, and `usage_error`
/// for a source that is not one.
pub(crate) async fn ask_new_secret(
    cx: &Context,
    name: &SecretName,
    lead: &str,
    secrets: &Secrets,
) -> Result<NewSecret, OpError> {
    let held = matches!(
        secrets
            .keychain_holds(KEYCHAIN_SERVICE, name.as_str())
            .await,
        Ok(true)
    );
    // Before the hidden question, so nobody types a value the keychain cannot take.
    let typed =
        !held && secrets.has_keychain().await && secrets.check_keychain_writable().await.is_ok();
    let question = SecretQuestion {
        lead: Some(lead),
        input: None,
        about: About::default(),
        value: "Value to store in the OS keychain",
        optional: false,
        saved: &[],
        typed,
        held: held.then_some(name),
        proposed: name,
        cancelled: not_registered,
    };
    let question = &question;
    in_sequence(cx, |cx| async move {
        match ask_secret(&cx, question)? {
            SecretChoice::Typed(value) => Ok(NewSecret::Typed(value)),
            SecretChoice::Held => Ok(NewSecret::Held),
            SecretChoice::Source(source) => Ok(NewSecret::Source(source)),
            // Not offered: the question is not optional and offers no saved secret.
            SecretChoice::Unset | SecretChoice::Saved { .. } => Err(not_registered()),
        }
    })
    .await
}

/// Whether the OS keychain can take a value now, as `config secret set` decides before it offers
/// `Type or paste the value`. It writes nothing and reads no value.
pub async fn keychain_writable(cx: &Context) -> bool {
    match secrets_for(cx, None) {
        Ok(secrets) => {
            secrets.has_keychain().await && secrets.check_keychain_writable().await.is_ok()
        }
        Err(_) => false,
    }
}

/// The step that defines secret `name`, which a command whose `--secret` names an undefined
/// secret gives; on a terminal it asks for the source.
pub(crate) fn define_secret_step(cx: &Context, name: &SecretName) -> Remediation {
    Remediation {
        command: config_command(cx, ["secret", "set", name.as_str()]),
        needs_user: true,
        description: "register where the secret's value is; on a terminal the command asks"
            .to_owned(),
    }
}

/// The error of a cancelled question for a new secret.
fn not_registered() -> OpError {
    OpError::new(ErrorCode::Interrupted, "no secret was registered")
}

/// The read that registers a source other than the keychain, as `config secret set` does it: an
/// environment variable or a file that is not there is a warning and gives no length; any
/// other store gives the value's length.
///
/// # Errors
///
/// The errors of reading the source, through [`secret_failure`].
pub(crate) async fn registration_read(
    secrets: &Secrets,
    name: &SecretName,
    source: &ValueSource,
) -> Result<(Option<u32>, Option<Issue>), OpError> {
    match source.kind() {
        StoreKind::Env | StoreKind::File => match secrets.resolve(source).await {
            Ok(_) => Ok((None, None)),
            Err(SecretError::Missing { .. }) => Ok((None, Some(not_here(source)))),
            Err(error) => Err(secret_failure(name, source, &error)),
        },
        _ => {
            let value = secrets
                .resolve(source)
                .await
                .map_err(|error| secret_failure(name, source, &error))?;
            Ok((Some(chars(&value)), None))
        }
    }
}

/// Registers a logical secret, writing its value to the keychain when needed. Without a store, a
/// terminal is asked for it, the keychain's own item or a value to type there first, before anything
/// is read or written. A source is read before the configuration lock; a value is written to the
/// keychain under the lock, once the edited file is validated, so a refused file leaves the
/// keychain untouched.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `interrupted` when the question for the store is
/// cancelled; `usage_error` with `--no-config` and for flags that
/// do not fit the store; `secret_store_read_only` for a value offered to a store Pandra does not
/// write; `secret_value_missing` when no value was given; the secret's error when the
/// registration read fails; `configuration_invalid` when the result breaks a rule; and the
/// errors of writing the keychain and the file.
pub async fn config_secret_set(
    cx: &Context,
    request: SecretSetRequest,
) -> Result<SecretSetDocument, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    let mut request = request;
    let given = request
        .store
        .is_some()
        .then(|| stage_secret(&request))
        .transpose()?;
    // The file as it is before the write: its `[fnox] path` serves the registration read.
    let read = load_for_write(cx)?;
    let secrets = secrets_for(cx, read.configuration())?;
    let source = if let Some(source) = given {
        source
    } else {
        let name = &request.name;
        let lead = format!("Secret \"{}\"", name.as_str());
        match ask_new_secret(cx, name, &lead, &secrets).await? {
            NewSecret::Typed(value) => {
                request.input = SecretInput::Given(value);
                keychain_source(name)
            }
            NewSecret::Held => keychain_source(name),
            NewSecret::Source(source) => source,
        }
    };
    let secret_read = read_secret(cx, &secrets, &request, &source).await?;
    let (secret, stored, saved) = with_editor_then(
        cx,
        &[],
        |editor| edit_secret(cx, editor, &request, &source),
        async || store_secret(&secrets, &request, &secret_read).await,
    )
    .await?;
    let (read_length, warnings) = match secret_read {
        SecretRead::Kept(length) => (length, Vec::new()),
        SecretRead::Write(_) => (None, Vec::new()),
        SecretRead::Registered { length, warning } => (length, Vec::from_iter(warning)),
    };
    Ok(SecretSetDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        secret,
        action: if saved.changed {
            WriteAction::Set
        } else {
            WriteAction::Unchanged
        },
        stored,
        read_length,
        warnings,
    })
}

/// The source a `SecretSet` change registers, from the request's store flags, asking nothing.
///
/// # Errors
///
/// `usage_error` without a store and for flags that do not fit it, and `secret_store_read_only`
/// for piped bytes offered to a store Pandra does not write.
pub(crate) fn stage_secret(request: &SecretSetRequest) -> Result<ValueSource, OpError> {
    let Some(store) = &request.store else {
        return Err(OpError::new(
            ErrorCode::UsageError,
            format!("secret \"{}\" needs its store", request.name.as_str()),
        ));
    };
    let source = source_of(store, &request.name)?;
    if source.kind() != StoreKind::Keychain
        && let SecretInput::Stdin(bytes) = &request.input
        && !bytes.is_empty()
    {
        return Err(read_only(source.kind()));
    }
    Ok(source)
}

/// What registering a secret read before the configuration lock. No `Debug`: it can hold a value.
pub(crate) enum SecretRead {
    /// The keychain item already holds a value, of this length, which is kept.
    Kept(Option<u32>),
    /// A value to write to the keychain item; `None` for the request's own given value.
    Write(Option<SecretValue>),
    /// A source other than the keychain, read once: the value's length and the warning of a
    /// variable or file that is not there.
    Registered {
        length: Option<u32>,
        warning: Option<Issue>,
    },
}

/// The reads that register `source` for `request`, before the lock: for the keychain, the item's
/// value when it holds one and the value to write otherwise, asked for on a terminal; for any
/// other store, the registration read, once.
///
/// # Errors
///
/// `usage_error` for a value given where the keychain already holds one, without `--replace`;
/// `secret_value_missing` for an empty value; the errors of reading the keychain and the source.
pub(crate) async fn read_secret(
    cx: &Context,
    secrets: &Secrets,
    request: &SecretSetRequest,
    source: &ValueSource,
) -> Result<SecretRead, OpError> {
    let name = &request.name;
    if let SecretInput::AlreadyRead { length, warning } = &request.input {
        return Ok(SecretRead::Registered {
            length: *length,
            warning: warning.clone(),
        });
    }
    if source.kind() != StoreKind::Keychain {
        let (length, warning) = registration_read(secrets, name, source).await?;
        return Ok(SecretRead::Registered { length, warning });
    }
    let given = match &request.input {
        SecretInput::Given(_) => true,
        SecretInput::Stdin(bytes) => !bytes.is_empty(),
        SecretInput::Prompt | SecretInput::AlreadyRead { .. } => false,
    };
    if !request.replace.replaces() && given {
        // A value to store needs only to know the item is free: no value is read.
        let held = secrets
            .keychain_holds(KEYCHAIN_SERVICE, name.as_str())
            .await
            .map_err(|error| secret_failure(name, source, &error))?;
        if held {
            refuse_dropped(cx, request)?;
        }
    } else if !request.replace.replaces() {
        // Without a value, an item that holds one is registered with its length.
        match secrets.resolve(source).await {
            Ok(value) => return Ok(SecretRead::Kept(Some(chars(&value)))),
            Err(SecretError::Missing { .. }) => {}
            Err(error) => return Err(secret_failure(name, source, &error)),
        }
    }
    // Before the value is asked for, so nobody types a secret that cannot be stored.
    secrets
        .check_keychain_writable()
        .await
        .map_err(|error| secret_failure(name, source, &error))?;
    let value = match &request.input {
        SecretInput::Given(value) if value.expose().is_empty() => {
            return Err(OpError::new(
                ErrorCode::SecretValueMissing,
                "no value was given",
            ));
        }
        SecretInput::Given(_) | SecretInput::AlreadyRead { .. } => None,
        SecretInput::Stdin(bytes) => Some(value_from_input(
            SecretInput::Stdin(bytes.clone()),
            cx.prompter(),
            name,
        )?),
        SecretInput::Prompt => Some(value_from_input(SecretInput::Prompt, cx.prompter(), name)?),
    };
    Ok(SecretRead::Write(value))
}

/// Refuses a value given or piped for a keychain item that already holds one, without
/// `--replace`: dropping it would leave the user believing it was stored.
fn refuse_dropped(cx: &Context, request: &SecretSetRequest) -> Result<(), OpError> {
    let dropped = match &request.input {
        SecretInput::Stdin(bytes) if !bytes.is_empty() => "the value on standard input",
        SecretInput::Given(_) => "the value typed",
        _ => return Ok(()),
    };
    let name = &request.name;
    Err(OpError::new(
        ErrorCode::UsageError,
        format!(
            "the keychain already holds a value for secret \"{}\", so {dropped} was not stored",
            name.as_str()
        ),
    )
    .with_remediation(Remediation {
        command: config_command(
            cx,
            ["secret", "set", name.as_str(), "--keychain", "--replace"],
        ),
        needs_user: true,
        description: "replace the value, giving it again".to_owned(),
    }))
}

/// The refusal [`read_secret`] gives for a value the keychain item would not take, found by
/// looking the item up, which only reads: a check of a list reads no value.
///
/// # Errors
///
/// As [`refuse_dropped`], and the errors of looking the keychain up.
pub(crate) async fn check_secret(
    cx: &Context,
    secrets: &Secrets,
    request: &SecretSetRequest,
    source: &ValueSource,
) -> Result<(), OpError> {
    if source.kind() != StoreKind::Keychain || request.replace.replaces() {
        return Ok(());
    }
    let name = &request.name;
    let held = secrets
        .keychain_holds(KEYCHAIN_SERVICE, name.as_str())
        .await
        .map_err(|error| secret_failure(name, source, &error))?;
    if held {
        refuse_dropped(cx, request)?;
    }
    Ok(())
}

/// Writes `[secrets.NAME]` for `source` in place, so a changed source keeps the table's position
/// and comments, and returns the secret as written.
///
/// # Errors
///
/// The errors of editing and of validating the edited file.
pub(crate) fn edit_secret(
    cx: &Context,
    editor: &mut ConfigEditor,
    request: &SecretSetRequest,
    source: &ValueSource,
) -> Result<ShownSecret, OpError> {
    let name = &request.name;
    if request.replace == Replace::ItemRead {
        refuse_unread_item(cx, editor, name)?;
    }
    let table = KeyPath::new(["secrets", name.as_str()]);
    editor.clear_table(&table);
    for (key, value) in written_source(source) {
        editor.set(&table.join(&key), value)?;
    }
    let line = validated(cx, editor)?
        .secret(name)
        .map_or(0, |secret| secret.at.line);
    Ok(shown(cx, name, source, line))
}

/// Refuses [`Replace::ItemRead`] for a secret that the file, as the edit finds it, no longer
/// reads from the keychain item `pandra/NAME`, such as one a command moved to a variable after a
/// frontend showed it: its value would overwrite an item nothing reads.
fn refuse_unread_item(
    cx: &Context,
    editor: &ConfigEditor,
    name: &SecretName,
) -> Result<(), OpError> {
    let reads = validated(cx, editor)?
        .secret(name)
        .is_some_and(|secret| secret.value.source == keychain_source(name));
    if reads {
        return Ok(());
    }
    Err(OpError::new(
        ErrorCode::ConfigurationChanged,
        format!(
            "secret \"{}\" no longer reads the keychain item {KEYCHAIN_SERVICE}/{}, so its value is not replaced",
            name.as_str(),
            name.as_str()
        ),
    ))
}

/// The keychain write `read` calls for, under the lock after the validation: `Replace` with
/// `--replace`, `Create` otherwise. Returns what was stored.
///
/// # Errors
///
/// The errors of writing the keychain.
pub(crate) async fn store_secret(
    secrets: &Secrets,
    request: &SecretSetRequest,
    read: &SecretRead,
) -> Result<Option<StoredValue>, OpError> {
    let SecretRead::Write(value) = read else {
        return Ok(None);
    };
    let ((Some(value), _) | (None, SecretInput::Given(value))) = (value, &request.input) else {
        return Ok(None);
    };
    let name = &request.name;
    let mode = if request.replace.replaces() {
        WriteMode::Replace
    } else {
        WriteMode::Create
    };
    secrets
        .write_keychain(KEYCHAIN_SERVICE, name.as_str(), value, mode)
        .await
        .map_err(|error| secret_failure(name, &keychain_source(name), &error))?;
    Ok(Some(StoredValue {
        store: StoreKind::Keychain.as_str().to_owned(),
        length_chars: chars(value),
    }))
}

/// Lists the logical secrets by name, with their stores, their references, and the parts of the
/// file that refer to each. No store is read.
///
/// # Errors
///
/// `configuration_not_found` for a missing named file, and `configuration_invalid` for a file
/// that breaks a rule.
pub async fn config_secret_ls(cx: &Context) -> Result<SecretListDocument, OpError> {
    let read = load(cx)?;
    let secrets = read.configuration().map_or_default(|config| {
        let references = References::of(config);
        config
            .secrets
            .iter()
            .map(|(name, secret)| ListedSecret {
                secret: shown(cx, name, &secret.value.source, secret.at.line),
                used_by: secret_used_by(references.secret(name)),
            })
            .collect()
    });
    Ok(SecretListDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        secrets,
        warnings: Vec::new(),
    })
}

/// Removes a logical secret from the file, and with `force` each key that names it; once the
/// file is saved, deletes the keychain item its `keychain` source names, unless another secret of
/// the file names it too. A deletion that fails is a warning.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config` and for a secret
/// the file does not define; `configuration_invalid` with one issue per reference that still
/// names it without `force`, or for a file that breaks a rule; and the errors of writing.
pub async fn config_secret_rm(
    cx: &Context,
    name: SecretName,
    force: Force,
) -> Result<SecretRemoveDocument, OpError> {
    refuse_if_nested(cx)?;
    let ((unset, item), _) =
        with_editor(cx, &[], |editor| edit_secret_rm(cx, editor, &name, force)).await?;
    let (value, warning) = delete_removed(&secrets_for(cx, None)?, &name, &item).await;
    Ok(SecretRemoveDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        removed: name.as_str().to_owned(),
        unset,
        warnings: Vec::from_iter(warning),
        value,
    })
}

/// Removes `[secrets.NAME]`, refused while the file still names it unless `force` is
/// [`Force::Yes`], which removes those keys first. Returns the keys removed, and the keychain
/// item the removal leaves.
///
/// # Errors
///
/// `usage_error` for a secret the file does not define, and `configuration_invalid` with one
/// issue per reference that still names it.
pub(crate) fn edit_secret_rm(
    cx: &Context,
    editor: &mut ConfigEditor,
    name: &SecretName,
    force: Force,
) -> Result<(Vec<String>, RemovedItem), OpError> {
    // The references are named with their lines in the file as it is.
    let config = validated(cx, editor)?;
    let users = References::of(&config)
        .secret(name)
        .iter()
        .map(Reference::key)
        .collect();
    let table = KeyPath::new(["secrets", name.as_str()]);
    let unset = remove_part(cx, editor, &table, force, users, |editor| {
        refuse_references(cx, editor, &config, name)
    })?
    .ok_or_else(|| {
        OpError::new(
            ErrorCode::UsageError,
            format!("no secret \"{}\" is defined", name.as_str()),
        )
    })?;
    Ok((unset, removed_item(&config, name)))
}

/// The resolver of a command's secrets: the context's environment and network, the file's
/// `[fnox] path`, and `command` sources run in the configuration file's directory.
#[expect(
    clippy::unnecessary_wraps,
    reason = "the run path calls it beside fallible steps and propagates one error type"
)]
pub(crate) fn secrets_for(
    cx: &Context,
    config: Option<&Configuration>,
) -> Result<Secrets, OpError> {
    Ok(Secrets::new(secrets_parts(cx, config)))
}

/// What [`secrets_for`] resolves with, for a caller that only prepares the stores' tool.
pub(crate) fn secrets_parts(cx: &Context, config: Option<&Configuration>) -> SecretsParts {
    // A command runs where the configuration file is, or in the home directory before there is
    // one, as when a run's prompt reads a command typed there.
    let command_dir = cx
        .config_path()
        .and_then(|path| path.path().parent())
        .filter(|dir| dir.is_dir())
        .map_or_else(|| cx.dirs().home().to_owned(), ToOwned::to_owned);
    SecretsParts {
        env: cx.env_vars().clone(),
        dirs: cx.dirs().clone(),
        network: cx.network(),
        fnox_path: config
            .and_then(|config| config.fnox.path.as_ref().map(|path| path.value.clone())),
        command_dir,
        cancel: cx.cancel().child(),
        keychain: keychain_access(cx),
    }
}

/// The machine's keychain, except in builds with failure points: there the test's fake keychain,
/// or none, so that no test reads or writes the keychain of the machine running it.
fn keychain_access(cx: &Context) -> KeychainAccess {
    #[cfg(feature = "failpoints")]
    {
        cx.keychain_program()
            .map_or(KeychainAccess::Unavailable, |program| {
                KeychainAccess::Program(program.to_owned())
            })
    }
    #[cfg(not(feature = "failpoints"))]
    {
        let _ = cx;
        KeychainAccess::Host
    }
}

/// The keychain item of Pandra's that holds the logical secret `name`.
pub(crate) fn keychain_source(name: &SecretName) -> ValueSource {
    ValueSource::Keychain {
        service: KEYCHAIN_SERVICE.to_owned(),
        account: name.as_str().to_owned(),
    }
}

/// The value to write: standard input with one line ending removed, or the hidden prompt.
///
/// # Errors
///
/// `secret_value_missing` for empty input, input that is not UTF-8 (on standard input or typed),
/// and a prompt nobody can answer without the value being shown; `interrupted` when the prompt is cancelled.
pub(crate) fn value_from_input(
    input: SecretInput,
    prompter: &dyn Prompter,
    name: &SecretName,
) -> Result<SecretValue, OpError> {
    let missing = |message: &str| OpError::new(ErrorCode::SecretValueMissing, message);
    let value = match input {
        SecretInput::Given(value) => value,
        SecretInput::Stdin(bytes) => {
            let line = bytes
                .strip_suffix(b"\n")
                .map_or(&bytes[..], |line| line.trim_suffix(b"\r"));
            let Ok(text) = std::str::from_utf8(line) else {
                return Err(missing(
                    "the value on standard input is not UTF-8, so it cannot be stored",
                ));
            };
            if text.is_empty() {
                return Err(missing("no value was given on standard input"));
            }
            SecretValue::new(text.to_owned())
        }
        SecretInput::AlreadyRead { .. } => {
            return Err(missing("a source that was read gives no value to store"));
        }
        SecretInput::Prompt => {
            let message = format!("Value for secret {}", name.as_str());
            match prompter.ask_secret(&message) {
                Ok(SecretAnswer::Value(value)) => value,
                Ok(SecretAnswer::Cancelled | SecretAnswer::Back) => {
                    return Err(OpError::new(
                        ErrorCode::Interrupted,
                        "the question was cancelled",
                    ));
                }
                Err(PromptError::NotInteractive) => {
                    return Err(missing(
                        "a value is never read from a terminal that shows what is typed; pipe it on standard input",
                    ));
                }
                Err(PromptError::Io { source })
                    if source.kind() == std::io::ErrorKind::InvalidData =>
                {
                    return Err(missing(
                        "the value typed is not UTF-8, so it cannot be stored",
                    ));
                }
                Err(error) => return Err(error.into()),
            }
        }
    };
    if value.expose().is_empty() {
        return Err(missing("no value was given"));
    }
    Ok(value)
}

/// `secret_store_read_only` for a value offered to a store Pandra does not write.
fn read_only(kind: StoreKind) -> OpError {
    let (store, value) = match kind {
        StoreKind::OnePassword => ("1Password", "token"),
        StoreKind::Bitwarden => ("Bitwarden", "value"),
        StoreKind::AwsSecretsManager => ("AWS Secrets Manager", "value"),
        StoreKind::Env => ("an environment variable", "value"),
        StoreKind::File => ("a file", "value"),
        StoreKind::Command | StoreKind::Keychain => ("a command", "value"),
    };
    OpError::new(
        ErrorCode::SecretStoreReadOnly,
        format!("Pandra does not write to {store}"),
    )
    .with_remediation(Remediation {
        command: CommandLine::new(Vec::<String>::new()),
        needs_user: true,
        description: format!(
            "save the {value} in {store} first, then run this command without input"
        ),
    })
}

/// The warning that an `env` or `file` source holds no value here.
pub(crate) fn not_here(source: &ValueSource) -> Issue {
    let reference = Untrusted(source.reference());
    let message = match source {
        ValueSource::Env { .. } => {
            format!("{reference} is not set here; the secret can be read where it is")
        }
        _ => format!("{reference} does not exist here; the secret can be read where it does"),
    };
    Issue {
        code: IssueCode::SecretMissing,
        message,
        details: Some(json!({ "reference": source.reference() })),
    }
}

/// Refuses to remove secret `name` while a target's credential, an `env` value, or an MCP
/// configuration's input names it, each reference with its line in the file as it is, and with
/// the removal with `--force` as its step when a trial of it on `editor`, which `config` was read
/// from, would be saved. The refusal leaves the trial's changes in `editor`, which no caller
/// saves.
pub(crate) fn refuse_references(
    cx: &Context,
    editor: &mut ConfigEditor,
    config: &Configuration,
    name: &SecretName,
) -> Result<(), OpError> {
    refuse_still_used(
        cx,
        editor,
        config,
        "secret",
        name.as_str(),
        References::of(config).secret(name),
        |editor| edit_secret_rm(cx, editor, name, Force::Yes),
    )
}

/// A secret as `list`, `set`, and `check` show it.
pub(crate) fn shown(
    cx: &Context,
    name: &SecretName,
    source: &ValueSource,
    line: u32,
) -> ShownSecret {
    ShownSecret {
        name: name.as_str().to_owned(),
        store: source.kind().as_str().to_owned(),
        reference: source.reference(),
        override_set: override_var(name, cx.env_vars()).is_some(),
        line,
    }
}

/// A value's length in characters.
fn chars(value: &SecretValue) -> u32 {
    u32::try_from(value.expose().chars().count()).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::NoPrompter;

    fn name() -> SecretName {
        SecretName::try_new("gh").expect("a name")
    }

    fn stdin(bytes: &[u8]) -> SecretInput {
        SecretInput::Stdin(Zeroizing::new(bytes.to_vec()))
    }

    #[test]
    fn value_from_input_rows() {
        let rows: [(&str, SecretInput, Result<&str, &str>); 7] = [
            ("one newline", stdin(b"tok\n"), Ok("tok")),
            ("one CRLF", stdin(b"tok\r\n"), Ok("tok")),
            ("only one line ending", stdin(b"tok\n\n"), Ok("tok\n")),
            (
                "empty",
                stdin(b""),
                Err("no value was given on standard input"),
            ),
            (
                "only a line ending",
                stdin(b"\n"),
                Err("no value was given on standard input"),
            ),
            (
                "not UTF-8",
                stdin(b"\xff\n"),
                Err("the value on standard input is not UTF-8, so it cannot be stored"),
            ),
            (
                "no terminal that hides the value",
                SecretInput::Prompt,
                Err(
                    "a value is never read from a terminal that shows what is typed; pipe it on standard input",
                ),
            ),
        ];
        for (row, input, expected) in rows {
            let found = value_from_input(input, &NoPrompter, &name());
            match (found, expected) {
                (Ok(value), Ok(text)) => assert_eq!(value.expose(), text, "{row}"),
                (Err(error), Err(message)) => {
                    assert_eq!(error.code(), ErrorCode::SecretValueMissing, "{row}");
                    assert_eq!(error.to_string(), message, "{row}");
                }
                (found, _) => panic!("{row}: {found:?}"),
            }
        }
    }

    /// A terminal that reads bytes which are not UTF-8.
    #[derive(Debug)]
    struct NotUtf8;

    impl Prompter for NotUtf8 {
        fn ask(&self, _: &crate::prompt::Question) -> Result<crate::prompt::Answer, PromptError> {
            Err(PromptError::NotInteractive)
        }

        fn ask_secret(&self, _: &str) -> Result<SecretAnswer, PromptError> {
            Err(PromptError::Io {
                source: std::io::ErrorKind::InvalidData.into(),
            })
        }
    }

    #[test]
    fn typed_value_not_utf8_is_missing() {
        let error = value_from_input(SecretInput::Prompt, &NotUtf8, &name()).expect_err("refused");
        assert_eq!(error.code(), ErrorCode::SecretValueMissing);
        assert_eq!(
            error.to_string(),
            "the value typed is not UTF-8, so it cannot be stored"
        );
    }
}
