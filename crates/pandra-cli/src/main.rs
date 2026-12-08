//! The `pandra` binary.

mod acp;
mod agent;
mod answer_tool;
mod args;
mod change;
mod commands;
mod completion;
mod config;
mod config_file;
mod console;
mod context;
mod detach;
mod distribution;
mod execute;
mod guest;
mod guild;
mod harness;
mod help;
mod inspect_text;
mod logs;
mod mcp;
mod offline_arg;
mod output;
mod plugin;
mod policy;
mod progress;
mod project;
mod provenance;
mod quest;
#[cfg(test)]
mod reference;
mod render;
mod run;
mod schema;
mod search;
mod serve;
mod session;
mod signals;
mod skill;
mod skill_links;
mod sync;
mod system;
mod terminal;
mod tui_hook;

use std::ffi::OsString;
use std::io;
use std::process::ExitCode;

use clap::builder::OsStringValueParser;
use clap::error::ErrorKind;
use clap::{Arg, ArgAction, CommandFactory, FromArgMatches};
use tokio::runtime::Builder;

use args::Cli;
use render::Format;

/// Exit code of a command that failed because its output could not be written.
const EXIT_OUTPUT: u8 = 1;

/// The positional argument that collects stray words when a failed command line is read again.
const STRAY_WORDS: &str = "stray-words";

fn main() -> ExitCode {
    let raw: Vec<OsString> = std::env::args_os().collect();
    // Process 1 of a Pandra VM depends on nothing a command line or the environment holds.
    if raw.get(1).is_some_and(|arg| arg == "__guest") {
        return guest::guest_mode(&raw);
    }
    // Before anything else: it answers the shell and exits when the shell asks for candidates,
    // and removes its variable from the environment, which only a single thread may do.
    clap_complete::CompleteEnv::with_factory(|| completion::with_clean_paths(Cli::command()))
        .var(completion::COMPLETE_VAR)
        .complete();
    start(&raw).unwrap_or_else(|error| {
        // Without a message, a person whose output goes to a full disk sees nothing. If stderr
        // fails too, the exit code still reports the failure.
        let _ = output::stderr_text(&format!("pandra: cannot write output: {error}\n"));
        ExitCode::from(EXIT_OUTPUT)
    })
}

fn start(raw: &[OsString]) -> io::Result<ExitCode> {
    // The owner of a detached run has the command's own arguments after its first one.
    let mut raw = raw.to_vec();
    let detach_owner = raw.get(1).is_some_and(|arg| arg == detach::OWNER_ARG);
    if detach_owner {
        raw.remove(1);
    }
    let raw = raw.as_slice();
    let parsed = help::command()
        .try_get_matches_from(raw)
        .and_then(|matches| Cli::from_arg_matches(&matches));
    match parsed {
        Ok(mut cli) => {
            cli.detach_owner = detach_owner;
            // Watched before anything starts.
            let mode = cli.signal_mode();
            let _watcher = signals::start_watcher(mode.clone());
            // One thread is enough: operations wait on files and, later, sockets, never on each
            // other. A runtime that cannot start is reported like an output error.
            let runtime = Builder::new_current_thread().enable_all().build()?;
            let code = commands::run(&cli, raw, &runtime, &mode);
            // A blocking read of standard input cannot be cancelled, so nothing waits for one:
            // an ACP endpoint ends while its client keeps the input open.
            runtime.shutdown_background();
            code
        }
        Err(err) => match err.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                output::stdout_text(&err.to_string())?;
                Ok(ExitCode::SUCCESS)
            }
            _ => {
                let err = match err.kind() {
                    ErrorKind::MissingRequiredArgument => {
                        project::skill_given_a_source(raw).unwrap_or(err)
                    }
                    _ => err,
                };
                render::usage_error(requested_format(raw), &err)
            }
        },
    }
}

/// The output format that arguments which failed to parse ask for.
///
/// They are parsed again with clap, without stopping at errors, and the flag is read from what was
/// parsed, so an option value that looks like the flag, as in `--name --json`, is never taken for
/// it. Clap stops at the first error even then, so the grammar of this second parse is made to
/// accept what usually ends the parse early: every value is taken as it is, and a word that names
/// no subcommand or argument is collected, so that `--name Bad --json` and `bild --json` ask for
/// JSON too. An unknown option still ends the parse.
fn requested_format(raw: &[OsString]) -> Format {
    let json = lenient(Cli::command())
        .ignore_errors(true)
        .try_get_matches_from(raw)
        .is_ok_and(|matches| matches.get_flag("json"));
    if json { Format::Json } else { Format::Text }
}

/// `command` with every value taken as it is and, where it has no positional argument of its own,
/// one that collects stray words, in each of its subcommands too.
fn lenient(command: clap::Command) -> clap::Command {
    let command = command.mut_args(|arg| {
        if arg.get_action().takes_values() {
            arg.value_parser(OsStringValueParser::new())
        } else {
            arg
        }
    });
    // Clap allows only the last positional argument to take many values, so a command with
    // positional arguments of its own gets none.
    let command = if command.get_positionals().next().is_none() {
        command.arg(
            Arg::new(STRAY_WORDS)
                .num_args(0..)
                .action(ArgAction::Append)
                .value_parser(OsStringValueParser::new()),
        )
    } else {
        command
    };
    command.mut_subcommands(lenient)
}
