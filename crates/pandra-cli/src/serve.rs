//! `pandra serve mcp`: the agents Pandra can run, served over MCP on standard input and output.

use std::env;
use std::ffi::OsString;
use std::io;
use std::process::ExitCode;

use clap::Subcommand;
use pandra_fs::EnvVars;
use pandra_mcp_server::ServeOptions;
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::context;
use crate::render::{self, Format, Style};
use crate::signals::SignalMode;

/// The subcommands of `pandra serve`.
#[derive(Debug, Subcommand)]
pub(crate) enum ServeCommand {
    /// Serve the agents Pandra can run over MCP on standard input and output.
    Mcp,
}

/// Serves MCP until the client closes the server's input or a signal stops it; a context that
/// cannot be built fails before anything is served, with the error on standard error.
pub(crate) fn serve_mcp(
    cli: &Cli,
    runtime: &Runtime,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    let env_vars = EnvVars::from_vars(env::vars_os());
    // Standard output carries only the protocol's messages, so the error is text on standard error
    // whatever `--json` says.
    let style = Style {
        format: Format::Text,
        ..context::style(cli, &env_vars)
    };
    let cx = match context::build_server(cli, env_vars, signals) {
        Ok(cx) => cx,
        Err(error) => return render::error(style, &error),
    };
    let options = ServeOptions {
        global_args: global_args(cli),
    };
    // The runtime ends without waiting for the read of the input, which cannot be cancelled.
    runtime.block_on(pandra_mcp_server::serve(
        &cx,
        options,
        tokio::io::stdin(),
        tokio::io::stdout(),
    ));
    Ok(ExitCode::SUCCESS)
}

/// The global options of `cli` that every command the server runs repeats.
fn global_args(cli: &Cli) -> Vec<OsString> {
    let mut args = Vec::new();
    if let Some(file) = &cli.config_file {
        let mut arg = OsString::from("--config-file=");
        arg.push(file);
        args.push(arg);
    }
    if cli.no_config {
        args.push("--no-config".into());
    }
    if cli.offline {
        args.push("--offline".into());
    }
    args
}
