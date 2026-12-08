//! `pandra config secret`: the arguments, the requests they make, and how the results are shown.

use std::env;
use std::io::{self, IsTerminal, Read};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::error::ErrorKind;
use clap::{Args, CommandFactory as _, Subcommand};
use pandra_fs::EnvVars;
use pandra_ops::{Context, Force, OpError, Replace, SecretInput, SecretSetRequest, StoreChoice};
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{
    ErrorCode, RemovedValue, SecretCheckDocument, SecretListDocument, SecretName,
    SecretRemoveDocument, SecretSetDocument,
};
use tokio::runtime::Runtime;
use zeroize::Zeroizing;

use crate::args::Cli;
use crate::execute::execute;
use crate::render::{Format, Shown, Style, json_or_warnings, listing, plural, warnings};
use crate::{output, render, terminal};

use super::{unset_lines, used_by_cell};

/// The subcommands of `pandra config secret`.
#[derive(Debug, Subcommand)]
pub(crate) enum SecretCommand {
    /// Register a logical secret.
    ///
    /// Also writes its value when the store is the keychain. Without a source flag, a terminal
    /// asks how the value is given; without a terminal, and with --json or --no-interactive, a
    /// source flag is required.
    Set(Box<SecretSetArgs>),
    /// List the logical secrets.
    #[command(visible_alias = "ls")]
    List,
    /// Check that a logical secret's value can be read.
    ///
    /// Reads the value once, `PANDRA_SECRET_<NAME>` first, as a run reads it, and never shows it.
    Check {
        /// The logical secret.
        name: SecretName,
    },
    /// Remove a logical secret.
    ///
    /// Removes it from the file, then deletes its value in the OS keychain, unless another secret
    /// names the same item. A value in any other store is kept.
    #[command(visible_alias = "rm")]
    Remove {
        /// The logical secret.
        name: SecretName,
        /// Also remove each key that names the secret.
        #[arg(short = 'f', long)]
        force: bool,
    },
}

/// The arguments of `pandra config secret set`. Without a source flag, a terminal is asked for the
/// store.
#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("store").args([
    "keychain", "aws_secrets_manager", "one_password", "bitwarden", "env", "file", "command",
])))]
pub(crate) struct SecretSetArgs {
    /// The logical secret.
    pub(crate) name: SecretName,
    /// The OS keychain; the value comes from standard input or a hidden prompt.
    #[arg(long)]
    pub(crate) keychain: bool,
    /// An AWS Secrets Manager secret: its ARN, or a name with --region.
    #[arg(long, value_name = "REF")]
    pub(crate) aws_secrets_manager: Option<String>,
    /// The key of the AWS secret's JSON object.
    #[arg(long, value_name = "KEY")]
    pub(crate) json_key: Option<String>,
    /// The region of an AWS secret given by name.
    #[arg(long)]
    pub(crate) region: Option<String>,
    /// The AWS profile.
    #[arg(long)]
    pub(crate) profile: Option<String>,
    /// A 1Password `op://` reference.
    #[arg(long = "1password", id = "one_password", value_name = "REF")]
    pub(crate) one_password: Option<String>,
    /// The 1Password account.
    #[arg(long)]
    pub(crate) account: Option<String>,
    /// A Bitwarden item, or ITEM/FIELD.
    #[arg(long, value_name = "ITEM")]
    pub(crate) bitwarden: Option<String>,
    /// An environment variable.
    #[arg(long, value_name = "VAR")]
    pub(crate) env: Option<String>,
    /// A file, read whole.
    #[arg(long, value_name = "PATH")]
    pub(crate) file: Option<PathBuf>,
    /// A shell command whose standard output is the value.
    #[arg(long, value_name = "CMD", allow_hyphen_values = true)]
    pub(crate) command: Option<String>,
    /// Write the keychain even when it holds a value.
    #[arg(long)]
    pub(crate) replace: bool,
}

/// Runs a subcommand of `pandra config secret`.
pub(super) fn config_secret(
    cli: &Cli,
    runtime: &Runtime,
    command: &SecretCommand,
) -> io::Result<ExitCode> {
    match command {
        SecretCommand::Set(args)
            if args.store().is_none()
                && !cli
                    .asks_on_terminal(&EnvVars::from_vars(env::vars_os()))
                    .unwrap_or(true) =>
        {
            render::usage_error(cli.format(), &missing_store())
        }
        SecretCommand::Set(args) => execute(
            cli,
            |cx| {
                let request = secret_set_request(args, cx)?;
                runtime.block_on(pandra_ops::config_secret_set(cx, request))
            },
            render_secret_set,
        ),
        SecretCommand::List => execute(
            cli,
            |cx| runtime.block_on(pandra_ops::config_secret_ls(cx)),
            render_secret_ls,
        ),
        SecretCommand::Check { name } => execute(
            cli,
            |cx| runtime.block_on(pandra_ops::config_secret_check(cx, name.clone())),
            render_secret_check,
        ),
        SecretCommand::Remove { name, force } => execute(
            cli,
            |cx| {
                let force = if *force { Force::Yes } else { Force::No };
                runtime.block_on(pandra_ops::config_secret_rm(cx, name.clone(), force))
            },
            render_secret_rm,
        ),
    }
}

impl SecretSetArgs {
    /// The store its flags name, its path as given, or `None` without a source flag.
    fn store(&self) -> Option<StoreChoice> {
        Some(if self.keychain {
            StoreChoice::Keychain
        } else if let Some(reference) = &self.aws_secrets_manager {
            StoreChoice::AwsSecretsManager {
                reference: reference.clone(),
                json_key: self.json_key.clone(),
                region: self.region.clone(),
                profile: self.profile.clone(),
            }
        } else if let Some(reference) = &self.one_password {
            StoreChoice::OnePassword {
                reference: reference.clone(),
                account: self.account.clone(),
            }
        } else if let Some(item) = &self.bitwarden {
            StoreChoice::Bitwarden { item: item.clone() }
        } else if let Some(var) = &self.env {
            StoreChoice::Env { var: var.clone() }
        } else if let Some(path) = &self.file {
            StoreChoice::File { path: path.clone() }
        } else {
            StoreChoice::Command {
                command: self.command.clone()?,
            }
        })
    }
}

/// The usage error of `config secret set` without a source flag where nothing can ask for the
/// store, as clap raises it for a required group.
fn missing_store() -> clap::Error {
    let mut grammar = Cli::command();
    grammar.build();
    let set = ["config", "secret", "set"]
        .into_iter()
        .try_fold(&mut grammar, |command, name| {
            command.find_subcommand_mut(name)
        })
        .expect("the grammar has config secret set");
    set.error(
        ErrorKind::MissingRequiredArgument,
        "the following required arguments were not provided:\n  \
         <--keychain|--aws-secrets-manager <REF>|--1password <REF>|--bitwarden <ITEM>|--env <VAR>|--file <PATH>|--command <CMD>>",
    )
}

/// The request of `config secret set`. Standard input that is not a terminal is read here, before
/// the operation starts: to its end for the keychain or a store still to be asked for, and for
/// another store only what it already holds, without waiting. A terminal gets the hidden prompt
/// instead.
fn secret_set_request(args: &SecretSetArgs, cx: &Context) -> Result<SecretSetRequest, OpError> {
    // Checked here, since clap's `requires` counts a member of the `store` group as present when
    // another member is.
    let one_password = ("--1password", args.one_password.is_some());
    let aws = ("--aws-secrets-manager", args.aws_secrets_manager.is_some());
    let keychain = ("--keychain", args.keychain);
    let options = [
        ("--account", args.account.is_some(), one_password),
        ("--json-key", args.json_key.is_some(), aws),
        ("--region", args.region.is_some(), aws),
        ("--profile", args.profile.is_some(), aws),
        ("--replace", args.replace, keychain),
    ];
    if let Some((option, _, (source, _))) = options
        .iter()
        .find(|(_, given, (_, source_given))| *given && !*source_given)
    {
        return Err(OpError::new(
            ErrorCode::UsageError,
            format!("{option} goes with {source}"),
        ));
    }
    let store = args.store().map(|store| match store {
        // Lexically, as `config set` writes a path: `.` segments go, nothing is resolved on disk.
        StoreChoice::File { path } => StoreChoice::File {
            path: pandra_ops::absolute_path(cx, &path),
        },
        store => store,
    });
    let stdin = io::stdin();
    let cannot_read = |error: io::Error| {
        OpError::new(
            ErrorCode::IoError,
            format!("cannot read standard input: {error}"),
        )
    };
    let input = if stdin.is_terminal() {
        SecretInput::Prompt
    } else if store
        .as_ref()
        .is_some_and(|store| !matches!(store, StoreChoice::Keychain))
    {
        // Only to refuse a value there, so never waited for: an agent's shell, `ssh`, and CI
        // leave standard input open with nothing in it. One byte tells a value from none, read
        // past std's buffer, which would keep up to 8 KiB of the value unwiped.
        let mut bytes = Zeroizing::new(vec![0; 1]);
        let read = if terminal::readable(Duration::ZERO).map_err(cannot_read)? {
            terminal::read_stdin(&mut bytes).map_err(cannot_read)?
        } else {
            0
        };
        bytes.truncate(read);
        SecretInput::Stdin(bytes)
    } else {
        // Room for any usual value up front, so no unwiped copy is freed while the buffer grows.
        let mut bytes = Zeroizing::new(Vec::with_capacity(4096));
        stdin.lock().read_to_end(&mut bytes).map_err(cannot_read)?;
        SecretInput::Stdin(bytes)
    };
    Ok(SecretSetRequest {
        name: args.name.clone(),
        store,
        replace: if args.replace {
            Replace::Yes
        } else {
            Replace::No
        },
        input,
    })
}

/// Shows `config secret set`: what was read or stored, never a value.
pub(crate) fn render_secret_set(style: Style, document: &SecretSetDocument) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    let secret = &document.secret;
    let name = Untrusted(&secret.name);
    let line = match (&document.stored, secret.store.as_str()) {
        (Some(stored), _) => format!(
            "stored {} in the keychain; registered secret {name}",
            plural(stored.length_chars, "character")
        ),
        (None, "command") => format!(
            "ran `{}` ({}); registered secret {name}",
            Untrusted(&secret.reference),
            plural(document.read_length.unwrap_or(0), "character")
        ),
        (None, "env") => format!(
            "registered secret {name}, read from {}",
            Untrusted(&secret.reference)
        ),
        (None, _) => format!("registered secret {name}"),
    };
    output::stderr_text(&format!("{line}\n"))?;
    warnings(style, &document.warnings)
}

/// Shows `config secret list` as a table.
pub(crate) fn render_secret_ls(style: Style, document: &SecretListDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let secrets = &document.secrets;
    listing(
        style,
        secrets
            .iter()
            .map(|listed| Escaped(&listed.secret.name).to_string()),
        "No secrets.\n",
        ["SECRET", "STORE", "REFERENCE", "OVERRIDE", "USED BY"],
        secrets.iter().map(|listed| {
            let secret = &listed.secret;
            [
                Escaped(&secret.name).to_string(),
                secret.store.clone(),
                Escaped(&secret.reference).to_string(),
                if secret.override_set { "set" } else { "-" }.to_owned(),
                used_by_cell(&listed.used_by),
            ]
        }),
        // The reference and the users are free text; the other columns stay whole.
        &[2, 4],
    )
}

/// Shows `config secret check`: that the value resolves, and from where, never the value.
pub(crate) fn render_secret_check(style: Style, document: &SecretCheckDocument) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    let from = match &document.shown {
        Some(shown) if shown.override_set => {
            SecretName::try_new(&shown.name).map_or_else(|_| String::new(), |name| name.env_var())
        }
        Some(shown) => format!("{} {}", shown.store, Escaped(&shown.reference)),
        None => String::new(),
    };
    output::stdout_text(&format!(
        "secret {} resolves ({from})\n",
        Untrusted(&document.secret)
    ))
}

/// Shows `config secret remove`: what went, the keys unset with it, then the warning of a
/// keychain value that stays.
pub(crate) fn render_secret_rm(style: Style, document: &SecretRemoveDocument) -> io::Result<()> {
    if style.format == Format::Json {
        return output::stdout_json(document);
    }
    let removed = Untrusted(&document.removed);
    let first = match &document.value {
        RemovedValue::Untouched => format!("removed secret {removed}"),
        RemovedValue::Deleted => {
            format!("removed secret {removed} and its value in the OS keychain")
        }
        RemovedValue::KeptFor(other) => format!(
            "removed secret {removed} (its value in the OS keychain stays for secret {})",
            Untrusted(other)
        ),
    };
    output::stderr_text(&format!("{first}\n{}", unset_lines(&document.unset)))?;
    warnings(style, &document.warnings)
}
