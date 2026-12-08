//! `pandra config`, apart from `config mcp`: the arguments, the requests they make, and how the
//! results are shown.

use std::fmt::Write as _;
use std::io::{self};
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::Ordering;

use clap::{Args, Subcommand};
use pandra_ops::{EditRequest, ListRequest, Scope, SetRequest, SetValue, UnsetRequest};
use pandra_package::{Escaped, ShellCommand};
use pandra_protocol::{
    ConfigEditDocument, ConfigShowDocument, ConfigWriteDocument, EditAction, SecretName,
    ValueOriginKind, WriteAction,
};
use tokio::runtime::Runtime;

mod secret;
mod setup;
mod show_agent;
mod target;

use secret::{SecretCommand, config_secret};
use setup::render_setup;
use show_agent::render_config_show_agent;
use target::{TargetCommand, config_target};

use crate::args::Cli;
use crate::config_file;
use crate::execute::execute;
use crate::mcp::McpCommand;
use crate::render::{Shown, Style, comma_list, json_or_warnings};
use crate::{mcp, output};

/// The subcommands of `pandra config`.
#[derive(Debug, Subcommand)]
pub(crate) enum ConfigCommand {
    /// Show the configuration.
    ///
    /// Shows every value the file writes, with its line, and the defaults it leaves out; with
    /// --agent, whether that agent's configuration is complete.
    Show {
        /// Show what the agent needs next to what is set and allowed. The agent is a name such as
        /// reviewer, a project directory such as ., a package file, or a remote identity such as
        /// ghcr.io/acme/reviewer.
        #[arg(long, value_name = "AGENT")]
        agent: Option<String>,
    },
    /// Configure what an agent needs.
    ///
    /// Asks on a terminal for the agent's MCP servers, declared variables, and target.
    Setup {
        /// The agent: a name such as reviewer, a project directory such as ., a package file, or a
        /// pulled remote reference such as ghcr.io/acme/reviewer:1.2.0.
        #[arg(value_name = "AGENT")]
        reference: String,
    },
    /// Set a key.
    ///
    /// Reads the value by the key's kind; a list key takes the whole list, written as a TOML list,
    /// and a token's table, vm.tokens.NAME, the whole table, written as a TOML inline table.
    Set {
        #[command(flatten)]
        scope: ScopeArgs,
        /// The dotted key, from the root of the file or of the scope.
        key: String,
        /// The value.
        #[arg(
            required_unless_present = "secret",
            conflicts_with = "secret",
            allow_hyphen_values = true
        )]
        value: Option<String>,
        /// Write `{ secret = NAME }`, for `env.*` keys of a target or an agent.
        #[arg(long, value_name = "NAME")]
        secret: Option<SecretName>,
    },
    /// Add values to a list key.
    ///
    /// Adds each value the list does not hold yet, checked by the key's rule; a target's args
    /// keeps every value given. A value that starts with - follows --.
    Add {
        #[command(flatten)]
        scope: ScopeArgs,
        /// The dotted key, from the root of the file or of the scope.
        key: String,
        /// The values, in order.
        #[arg(required = true, num_args = 1..)]
        values: Vec<String>,
    },
    /// Remove values from a list key.
    ///
    /// Removes every entry equal to one of the values. A list left empty is removed with its key,
    /// except an agent's instruction-sources, skill-sources, and preload-skills, kept as [].
    #[command(visible_alias = "rm")]
    Remove {
        #[command(flatten)]
        scope: ScopeArgs,
        /// The dotted key, from the root of the file or of the scope.
        key: String,
        /// The values to remove.
        #[arg(required = true, num_args = 1..)]
        values: Vec<String>,
    },
    /// Remove a key.
    ///
    /// Also removes the tables it leaves empty.
    Unset {
        #[command(flatten)]
        scope: ScopeArgs,
        /// The dotted key, from the root of the file or of the scope.
        key: String,
    },
    /// Edit the configuration file.
    ///
    /// Opens a copy in $VISUAL or $EDITOR, and checks it before it is saved.
    Edit,
    /// Print the path of the configuration file.
    ///
    /// The file that commands read and write, for editing with another tool; it may not exist yet.
    Path,
    /// Check the configuration file.
    ///
    /// Reports each problem with its line, without printing the file's values.
    Validate,
    /// Manage targets.
    #[command(subcommand)]
    Target(TargetCommand),
    /// Manage logical secrets.
    #[command(subcommand)]
    Secret(SecretCommand),
    /// Manage MCP configurations.
    ///
    /// An MCP configuration holds input values, a method switch, or a replacement for an agent's
    /// server.
    #[command(subcommand)]
    Mcp(McpCommand),
}

/// Where `config set` and `unset` put a key.
#[derive(Debug, Args)]
pub(crate) struct ScopeArgs {
    /// The key is in the table of this agent: a name such as reviewer, a project directory
    /// such as ., or a remote identity such as ghcr.io/acme/reviewer.
    #[arg(long, value_name = "AGENT", conflicts_with = "target")]
    pub(crate) agent: Option<String>,
    /// The key is in the table of target NAME.
    #[arg(long, value_name = "NAME")]
    pub(crate) target: Option<String>,
}

/// Runs a subcommand of `pandra config`.
pub(crate) fn config(
    cli: &Cli,
    runtime: &Runtime,
    command: &ConfigCommand,
) -> io::Result<ExitCode> {
    match command {
        ConfigCommand::Show { agent: None } => execute(
            cli,
            |cx| runtime.block_on(pandra_ops::config_show(cx)),
            render_config_show,
        ),
        ConfigCommand::Show { agent: Some(agent) } => execute(
            cli,
            |cx| runtime.block_on(pandra_ops::config_show_agent(cx, agent.clone())),
            render_config_show_agent,
        ),
        ConfigCommand::Setup { reference } => execute(
            cli,
            |cx| runtime.block_on(pandra_ops::config_setup(cx, reference.clone())),
            render_setup,
        ),
        ConfigCommand::Set {
            scope,
            key,
            value,
            secret,
        } => execute(
            cli,
            |cx| {
                let value = match secret {
                    Some(name) => SetValue::Secret(name.clone()),
                    None => SetValue::Text(value.clone().unwrap_or_default()),
                };
                let request = SetRequest {
                    scope: config_scope(scope),
                    key: key.clone(),
                    value,
                };
                runtime.block_on(pandra_ops::config_set(cx, request))
            },
            render_config_write,
        ),
        ConfigCommand::Add { .. } | ConfigCommand::Remove { .. } => {
            config_list(cli, runtime, command)
        }
        ConfigCommand::Unset { scope, key } => execute(
            cli,
            |cx| {
                let request = UnsetRequest {
                    scope: config_scope(scope),
                    key: key.clone(),
                };
                runtime.block_on(pandra_ops::config_unset(cx, request))
            },
            render_config_write,
        ),
        ConfigCommand::Edit => execute(
            cli,
            |cx| {
                // The shell reads the editor text, so it is passed whole, as Git passes
                // core.editor.
                let editor = ["VISUAL", "EDITOR"]
                    .into_iter()
                    .find_map(|name| cx.env_vars().get(name).filter(|value| !value.is_empty()))
                    .map_or_else(|| "vi".into(), ToOwned::to_owned);
                crate::signals::EDITING.store(true, Ordering::SeqCst);
                let result = runtime.block_on(pandra_ops::config_edit(cx, EditRequest { editor }));
                crate::signals::EDITING.store(false, Ordering::SeqCst);
                result
            },
            render_config_edit,
        ),
        ConfigCommand::Path => execute(cli, pandra_ops::config_path, config_file::render_path),
        ConfigCommand::Validate => execute(
            cli,
            pandra_ops::config_validate,
            config_file::render_validate,
        ),
        ConfigCommand::Target(command) => config_target(cli, runtime, command),
        ConfigCommand::Secret(command) => config_secret(cli, runtime, command),
        ConfigCommand::Mcp(command) => mcp::config_mcp(cli, runtime, command),
    }
}

/// The scope of `config set` and `unset`.
fn config_scope(scope: &ScopeArgs) -> Scope {
    match (&scope.agent, &scope.target) {
        (Some(agent), _) => Scope::Agent(agent.clone()),
        (None, Some(target)) => Scope::Target(target.clone()),
        (None, None) => Scope::Root,
    }
}

/// Runs `pandra config add` or `pandra config remove`.
fn config_list(cli: &Cli, runtime: &Runtime, command: &ConfigCommand) -> io::Result<ExitCode> {
    let (ConfigCommand::Add { scope, key, values } | ConfigCommand::Remove { scope, key, values }) =
        command
    else {
        unreachable!("config_list runs config add and config remove");
    };
    let add = matches!(command, ConfigCommand::Add { .. });
    execute(
        cli,
        |cx| {
            let request = ListRequest {
                scope: config_scope(scope),
                key: key.clone(),
                values: values.clone(),
            };
            if add {
                runtime.block_on(pandra_ops::config_add(cx, request))
            } else {
                runtime.block_on(pandra_ops::config_remove(cx, request))
            }
        },
        render_config_write,
    )
}

/// The `USED BY` cell of a listing: the users separated by commas, or `-`.
fn used_by_cell(used_by: &[String]) -> String {
    if used_by.is_empty() {
        "-".to_owned()
    } else {
        comma_list(used_by.iter().map(Escaped), ", ")
    }
}

/// The column where `config show` starts each origin, counted from 1.
const ORIGIN_COLUMN: usize = 64;

/// A line `unset KEY` for each key a forced removal took with its part.
pub(crate) fn unset_lines(keys: &[String]) -> String {
    let mut lines = String::new();
    for key in keys {
        let _ = writeln!(lines, "unset {}", inert(key));
    }
    lines
}

/// Text from the configuration file made inert, its quotes and backslashes kept as TOML writes
/// them so that a value reads as the file has it.
fn inert(text: &str) -> String {
    ShellCommand(text).to_string()
}

/// Shows `config show`: each value as `KEY = VALUE`, its origin from character 64.
pub(crate) fn render_config_show(style: Style, document: &ConfigShowDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let mut text = String::new();
    for value in &document.values {
        let left = format!("{} = {}", inert(&value.key), inert(&value.text));
        let origin = if value.origin.kind == ValueOriginKind::Default {
            "(default)".to_owned()
        } else {
            let file = value
                .origin
                .file
                .as_deref()
                .map(Path::new)
                .and_then(Path::file_name)
                .map_or_default(|name| Escaped(name.to_string_lossy()).to_string());
            format!("{file}:{}", value.origin.line.unwrap_or(0))
        };
        let width = left.chars().count();
        let gap = if width + 1 >= ORIGIN_COLUMN {
            2
        } else {
            ORIGIN_COLUMN - 1 - width
        };
        let _ = writeln!(text, "{left}{}{origin}", " ".repeat(gap));
    }
    output::stdout_text(&text)
}

/// Shows `config set` and `config unset`.
pub(crate) fn render_config_write(style: Style, document: &ConfigWriteDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let key = inert(&document.key);
    let line = match (document.action, &document.value) {
        (WriteAction::Unchanged, _) => format!("{key} unchanged"),
        (WriteAction::Unset, _) | (WriteAction::Set, None) => format!("unset {key}"),
        (WriteAction::Set, Some(value)) => format!("set {key} = {}", inert(&toml_literal(value))),
    };
    output::stderr_text(&format!("{line}\n"))
}

/// The line an `unuse` command prints on stderr: `removed KEY = "NAME"`, or `KEY is not set`.
/// `key` is TOML-encoded already, and the whole line is made inert once, so it names the key as
/// the file holds it.
pub(crate) fn unuse_line(key: &str, removed: Option<&str>) -> String {
    match removed {
        Some(name) => format!(
            "removed {} = {}",
            inert(key),
            inert(&toml_literal(&serde_json::json!(name)))
        ),
        None => format!("{} is not set", inert(key)),
    }
}

/// A JSON value as TOML writes it: strings, numbers, booleans, and `{ secret = "x" }` tables.
pub(crate) fn toml_literal(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(fields) => {
            let fields: Vec<String> = fields
                .iter()
                .map(|(key, value)| format!("{key} = {}", toml_literal(value)))
                .collect();
            format!("{{ {} }}", fields.join(", "))
        }
        serde_json::Value::Array(items) => {
            let items: Vec<String> = items.iter().map(toml_literal).collect();
            format!("[{}]", items.join(", "))
        }
        other => other.to_string(),
    }
}

/// Shows `config edit`.
pub(crate) fn render_config_edit(style: Style, document: &ConfigEditDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let line = match document.action {
        EditAction::Saved => format!("saved {}", Escaped(&document.file)),
        EditAction::Unchanged => "nothing changed".to_owned(),
        EditAction::Discarded => "discarded".to_owned(),
    };
    output::stderr_text(&format!("{line}\n"))
}

#[cfg(test)]
mod tests;
