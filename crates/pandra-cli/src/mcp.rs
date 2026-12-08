//! `pandra config mcp`: the requests its arguments make and how its results are shown.

use std::fmt::Write as _;
use std::io;
use std::path::Path;
use std::process::ExitCode;

use clap::{Args, Subcommand};
use pandra_ops::{
    Force, HeaderTemplate, KeyPath, McpInput, McpSetRequest, McpUnuseRequest, McpUseRequest,
    OpError, PackageKind, RemoteKind, ReplacementRequest, ServerChangeRequest, parse_mcp_input,
};
use pandra_package::{Escaped, ShownCommand, Untrusted};
use pandra_protocol::{
    CommandLine, ErrorCode, McpListDocument, McpRemoveDocument, McpSetDocument, McpUnuseDocument,
    McpUseDocument, SecretName,
};
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::config::{toml_literal, unset_lines, unuse_line};
use crate::execute::execute;
use crate::output;
use crate::render::{Shown, Style, comma_list, json_or_warnings, lines, terminal_table};

/// The subcommands of `pandra config mcp`.
#[derive(Debug, Subcommand)]
pub(crate) enum McpCommand {
    /// Create or update an MCP configuration for an agent's server.
    ///
    /// Assigns it to the server, and allows the server to receive it.
    Set(Box<McpSetArgs>),
    /// Use an MCP configuration for an agent's server.
    ///
    /// Assigns it to the server, and allows the server to receive it.
    Use {
        /// The MCP configuration.
        name: String,
        /// The agent: a name such as reviewer, a project directory such as ., a package file, or a
        /// remote identity such as ghcr.io/acme/reviewer.
        #[arg(long, value_name = "AGENT")]
        agent: String,
        /// The agent's server.
        #[arg(long, value_name = "SERVER")]
        server: String,
    },
    /// Stop using an MCP configuration for an agent's server.
    ///
    /// Removes the configuration the server is assigned, and its permission to receive the
    /// configuration's values.
    Unuse {
        /// The agent: a name such as reviewer, a project directory such as ., or a remote
        /// identity such as ghcr.io/acme/reviewer.
        #[arg(long, value_name = "AGENT")]
        agent: String,
        /// The agent's server.
        #[arg(long, value_name = "SERVER")]
        server: String,
    },
    /// List the MCP configurations.
    #[command(visible_alias = "ls")]
    List,
    /// Remove an MCP configuration.
    ///
    /// Without --force, only one that no agent uses can be removed.
    #[command(visible_alias = "rm")]
    Remove {
        /// The MCP configuration.
        name: String,
        /// Also unassign it from each agent's server.
        #[arg(short = 'f', long)]
        force: bool,
    },
}

/// The arguments of `pandra config mcp set`.
#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("runs").args(["package", "command"])))]
pub(crate) struct McpSetArgs {
    /// The MCP configuration.
    pub(crate) name: String,
    /// The agent: a name such as reviewer, a project directory such as ., a package file, or a
    /// remote identity such as ghcr.io/acme/reviewer.
    #[arg(long, value_name = "AGENT")]
    pub(crate) agent: String,
    /// The agent's server.
    #[arg(long, value_name = "SERVER")]
    pub(crate) server: String,
    /// An input's value from a logical secret, repeated.
    #[arg(long = "secret", value_name = "INPUT=SECRET")]
    pub(crate) secrets: Vec<String>,
    /// The whole-header template a `--secret` input is sent with, such as `Bearer {}`.
    #[arg(long = "format", value_name = "INPUT=TEMPLATE")]
    pub(crate) formats: Vec<String>,
    /// An input's literal value, repeated.
    #[arg(long = "value", value_name = "INPUT=TEXT", allow_hyphen_values = true)]
    pub(crate) values: Vec<String>,
    /// Another of the server's methods: a full id or a short form such as `npm`.
    #[arg(long, value_name = "ID", conflicts_with_all = ["package", "url", "command"])]
    pub(crate) method: Option<String>,
    /// Replace the server with a package: `npm:NAME[@VERSION]`, `pypi:...`, or `oci:IMAGE:TAG`.
    #[arg(long, value_name = "PACKAGE", conflicts_with_all = ["url", "command"])]
    pub(crate) package: Option<String>,
    /// Replace the server with a remote endpoint.
    #[arg(long, value_name = "URL", conflicts_with = "command")]
    pub(crate) url: Option<String>,
    /// A header of the replacement's URL, repeated.
    #[arg(long = "header", value_name = "NAME=VALUE", requires = "url")]
    pub(crate) headers: Vec<String>,
    /// The replacement URL's transport.
    #[arg(long, value_name = "TRANSPORT", requires = "url", value_parser = ["sse", "streamable-http"])]
    pub(crate) transport: Option<String>,
    /// Replace the server with a program, started directly.
    #[arg(long, value_name = "PROGRAM")]
    pub(crate) command: Option<String>,
    /// An environment variable of the replacement package or command, repeated.
    #[arg(long = "server-env", value_name = "NAME=VALUE", requires = "runs")]
    pub(crate) server_env: Vec<String>,
    /// The arguments of the replacement package or command.
    #[arg(last = true, value_name = "ARGS", requires = "runs")]
    pub(crate) args: Vec<String>,
}

/// Runs a subcommand of `pandra config mcp`.
pub(crate) fn config_mcp(
    cli: &Cli,
    runtime: &Runtime,
    command: &McpCommand,
) -> io::Result<ExitCode> {
    match command {
        McpCommand::Set(args) => execute(
            cli,
            |cx| {
                let request = mcp_set_request(args)?;
                runtime.block_on(pandra_ops::config_mcp_set(cx, request))
            },
            |style, document| render_set(style, document, cli.config_file.as_deref()),
        ),
        McpCommand::Use {
            name,
            agent,
            server,
        } => execute(
            cli,
            |cx| {
                let request = McpUseRequest {
                    name: name.clone(),
                    agent: agent.clone(),
                    server: server.clone(),
                };
                runtime.block_on(pandra_ops::config_mcp_use(cx, request))
            },
            render_use,
        ),
        McpCommand::Unuse { agent, server } => execute(
            cli,
            |cx| {
                let request = McpUnuseRequest {
                    agent: agent.clone(),
                    server: server.clone(),
                };
                runtime.block_on(pandra_ops::config_mcp_unuse(cx, request))
            },
            |style, document| render_unuse(style, document, server),
        ),
        McpCommand::List => execute(
            cli,
            |cx| runtime.block_on(pandra_ops::config_mcp_ls(cx)),
            render_ls,
        ),
        McpCommand::Remove { name, force } => execute(
            cli,
            |cx| {
                let force = if *force { Force::Yes } else { Force::No };
                runtime.block_on(pandra_ops::config_mcp_rm(cx, name.clone(), force))
            },
            render_rm,
        ),
    }
}

/// `NAME=VALUE` split at the first `=`.
fn pair(flag: &str, text: &str) -> Result<(String, String), OpError> {
    text.split_once('=')
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .ok_or_else(|| {
            OpError::new(
                ErrorCode::UsageError,
                format!("{flag} takes NAME=VALUE, got \"{}\"", Untrusted(text)),
            )
        })
}

/// The request `config mcp set`'s arguments make.
fn mcp_set_request(args: &McpSetArgs) -> Result<McpSetRequest, OpError> {
    let secrets = args
        .secrets
        .iter()
        .map(|text| {
            let (input, name) = pair("--secret", text)?;
            let name = SecretName::try_new(&name).map_err(|_| {
                OpError::usage("--secret takes INPUT=SECRET with a secret name of a-z, 0-9, and -")
            })?;
            Ok((input, name))
        })
        .collect::<Result<_, OpError>>()?;
    let formats = args
        .formats
        .iter()
        .map(|text| {
            let (input, template) = pair("--format", text)?;
            let template = HeaderTemplate::try_new(&template).map_err(|expected| {
                OpError::new(
                    ErrorCode::UsageError,
                    format!("--format {} needs {expected}", Untrusted(&input)),
                )
            })?;
            Ok((input, template))
        })
        .collect::<Result<_, OpError>>()?;
    let values = args
        .values
        .iter()
        .map(|text| pair("--value", text))
        .collect::<Result<_, _>>()?;
    let env: Vec<(String, String)> = args
        .server_env
        .iter()
        .map(|text| pair("--server-env", text))
        .collect::<Result<_, _>>()?;
    let change = if let Some(method) = &args.method {
        Some(ServerChangeRequest::Method(method.clone()))
    } else if let Some(package) = &args.package {
        let (kind, name, version) = match parse_mcp_input(package)? {
            McpInput::Npm { name, version } => (PackageKind::Npm, name, version),
            McpInput::Pypi { name, version } => (PackageKind::Pypi, name, version),
            McpInput::Oci { image, version } => (PackageKind::Oci, image, Some(version)),
            McpInput::Registry { .. } | McpInput::Remote { .. } => {
                return Err(OpError::usage(
                    "--package takes npm:NAME[@VERSION], pypi:NAME[@VERSION], or oci:IMAGE:TAG",
                ));
            }
        };
        Some(ServerChangeRequest::Replace(ReplacementRequest::Package {
            kind,
            name,
            version,
            env,
            args: args.args.clone(),
        }))
    } else if let Some(url) = &args.url {
        let headers = args
            .headers
            .iter()
            .map(|text| pair("--header", text))
            .collect::<Result<_, _>>()?;
        let transport = args
            .transport
            .as_deref()
            .and_then(RemoteKind::from_name)
            .unwrap_or(RemoteKind::StreamableHttp);
        Some(ServerChangeRequest::Replace(ReplacementRequest::Url {
            url: url.clone(),
            transport,
            headers,
        }))
    } else {
        args.command.as_ref().map(|program| {
            ServerChangeRequest::Replace(ReplacementRequest::Command {
                program: program.clone(),
                env,
                args: args.args.clone(),
            })
        })
    };
    Ok(McpSetRequest {
        name: args.name.clone(),
        agent: args.agent.clone(),
        server: args.server.clone(),
        secrets,
        formats,
        values,
        change,
    })
}

/// Shows `config mcp set`: the server allowed and what it receives, never a value, and the other
/// agents that must allow a shared configuration again.
/// `config_file` is `--config-file` as given, which each command repeats so that it changes the
/// same file.
fn render_set(
    style: Style,
    document: &McpSetDocument,
    config_file: Option<&Path>,
) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let mut text = allowed_text(&document.agent, &document.server.name, &document.lines);
    if !document.affected.is_empty() {
        let _ = writeln!(
            text,
            "Also used by {}; each must allow it again:",
            comma_list(document.affected.iter().map(Untrusted), ", ")
        );
        for user in &document.affected {
            let (agent, server) = user.rsplit_once(':').unwrap_or((user.as_str(), ""));
            let _ = writeln!(
                text,
                "  {}",
                ShownCommand(
                    CommandLine::new(
                        ["pandra".to_owned()]
                            .into_iter()
                            .chain(config_file.into_iter().flat_map(|file| {
                                ["--config-file".to_owned(), file.display().to_string()]
                            }))
                            .chain(
                                [
                                    "config",
                                    "mcp",
                                    "use",
                                    document.configuration.name.as_str(),
                                    "--agent",
                                    agent,
                                    "--server",
                                    server,
                                ]
                                .map(str::to_owned),
                            )
                    )
                    .render()
                )
            );
        }
    }
    output::stdout_text(&text)
}

/// Shows `config mcp unuse`: the key it removed with the configuration it named, or that the key
/// was not set. `server` is one segment of the key, quoted as TOML quotes it when it is not bare.
fn render_unuse(style: Style, document: &McpUnuseDocument, server: &str) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    let key = format!(
        "agents.{}.mcp.{}",
        toml_literal(&serde_json::json!(document.agent)),
        KeyPath::new([server])
    );
    output::stderr_text(&format!(
        "{}\n",
        unuse_line(&key, document.removed.as_deref())
    ))
}

/// Shows `config mcp use`, as `config mcp set` shows the server allowed.
fn render_use(style: Style, document: &McpUseDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stdout_text(&allowed_text(
        &document.agent,
        &document.server.name,
        &document.lines,
    ))
}

/// The block that tells which server of `agent` was allowed to receive its inputs: the server's
/// rows the operation composed, under the first line.
pub(crate) fn allowed_text(agent: &str, server: &str, lines: &[String]) -> String {
    let mut text = format!(
        "Allowed MCP server \"{}\" of {} to receive its inputs\n",
        Untrusted(server),
        Untrusted(agent)
    );
    for line in lines {
        let _ = writeln!(text, "{line}");
    }
    text
}

/// Shows `config mcp list` as a table.
fn render_ls(style: Style, document: &McpListDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    if style.quiet {
        let names = document
            .mcp_configurations
            .iter()
            .map(|shown| Escaped(&shown.name).to_string());
        return output::stdout_text(&lines(names));
    }
    if document.mcp_configurations.is_empty() {
        return output::stderr_text("No MCP configurations.\n");
    }
    let mut rows = vec![["MCP CONFIGURATION", "USED BY"].map(str::to_owned)];
    rows.extend(document.mcp_configurations.iter().map(|shown| {
        [
            Escaped(&shown.name).to_string(),
            if shown.used_by.is_empty() {
                "-".to_owned()
            } else {
                comma_list(shown.used_by.iter().map(Escaped), ", ")
            },
        ]
    }));
    // The agents that use a configuration are free text; its name stays whole.
    output::stdout_text(&terminal_table(style, rows, &[1]))
}

/// Shows `config mcp remove`.
fn render_rm(style: Style, document: &McpRemoveDocument) -> io::Result<()> {
    let Shown::Text = json_or_warnings(style, document, &document.warnings)? else {
        return Ok(());
    };
    output::stderr_text(&format!(
        "removed MCP configuration {}\n{}",
        Untrusted(&document.removed),
        unset_lines(&document.unset)
    ))
}
