//! `pandra` without a subcommand: the console on a terminal, and the usage error it gave before
//! everywhere else.

#[cfg(test)]
mod tests;

use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use clap::FromArgMatches as _;

use pandra_console::{ConsoleOptions, Handoff, HandoffCommand};
use pandra_fs::EnvVars;
use pandra_ops::is_nested_env;
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::commands::missing_subcommand;
use crate::context::{self, NO_INTERACTIVE};
use crate::help;
use crate::render::{self, Coloring};
use crate::signals::{self, SignalMode};

/// Opens the console when `cli` and the process allow it, and otherwise fails as `pandra` without
/// a subcommand always did. `raw` is the command line, whose words after the program are the
/// console's global options.
///
/// # Errors
///
/// When the usage error or the context's error cannot be written.
pub(crate) fn open(
    cli: &Cli,
    raw: &[OsString],
    runtime: &Runtime,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    let env_vars = EnvVars::from_vars(env::vars_os());
    if !opens(cli, &env_vars) {
        return render::usage_error(cli.format(), &missing_subcommand());
    }
    let style = context::style(cli, &env_vars);
    let cx = match context::console_context(cli, env_vars) {
        Ok(cx) => cx,
        Err(error) => return render::error(style, &error),
    };
    let current = match signals {
        SignalMode::Console { current } => Arc::clone(current),
        // `pandra` without a subcommand always watches its signals as the console.
        _ => Arc::default(),
    };
    let handoff = CliHandoff {
        globals: raw.get(1..).unwrap_or_default(),
        runtime,
        current,
    };
    let options = ConsoleOptions {
        color: style.stdout == Coloring::On,
    };
    match pandra_console::serve(cx, &handoff, options) {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(error) => {
            crate::output::stderr_text(&format!("pandra: the console failed: {error}\n"))?;
            Ok(ExitCode::FAILURE)
        }
    }
}

/// Whether `pandra` alone opens the console: neither `--json` nor `--no-interactive` nor
/// `PANDRA_NO_INTERACTIVE` asks for no screen, it is not a nested invocation, standard input and
/// standard output are terminals, and `TERM` is not `dumb`.
fn opens(cli: &Cli, env_vars: &EnvVars) -> bool {
    // A value that is neither true nor false keeps the usage error, as before the console.
    let no_interactive =
        cli.no_interactive || !matches!(env_vars.flag(NO_INTERACTIVE), Ok(None | Some(false)));
    !cli.json
        && !no_interactive
        && !is_nested_env(env_vars)
        && io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && env_vars.get("TERM") != Some("dumb".as_ref())
}

/// Runs a command the console hands the terminal to, in this process, as the same command would
/// run from a shell with the console's global options.
struct CliHandoff<'a> {
    /// The console's own arguments after the program, which are all global options.
    globals: &'a [OsString],
    runtime: &'a Runtime,
    /// The mode the signals follow while a handed command runs.
    current: Arc<Mutex<Option<SignalMode>>>,
}

impl Handoff for CliHandoff<'_> {
    fn words_for(&self, args: &[String]) -> Vec<String> {
        handed_words(self.globals, args)
            .iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect()
    }

    fn run(&self, command: &HandoffCommand) -> io::Result<()> {
        let (cli, words) = handed_cli(self.globals, command).map_err(io::Error::other)?;
        let mode = cli.signal_mode();
        let _signals = signals::handing_off(&self.current, mode.clone());
        // The command shows how it ended; its exit code is not the console's.
        crate::commands::run(&cli, &words, self.runtime, &mode).map(drop)
    }
}

/// The words of `pandra` with `args` after `globals` but `--yes`, which the console never hands on,
/// also from a group of short options such as `-qy`: what the console shows, names, and runs. The
/// words are the console's own, so nothing is parsed from a shell string.
fn handed_words(globals: &[OsString], args: &[String]) -> Vec<OsString> {
    // The options whose next word is their value, such as `--config-file -`, kept as given.
    let valued: Vec<String> = help::command()
        .get_arguments()
        .filter(|arg| arg.get_action().takes_values())
        .filter_map(|arg| arg.get_long().map(|long| format!("--{long}")))
        .collect();
    let mut words = vec![OsString::from("pandra")];
    let mut value_next = false;
    for word in globals {
        if std::mem::take(&mut value_next) {
            words.push(word.clone());
            continue;
        }
        if word == "--yes" {
            continue;
        }
        // Only flags take a short form among the global options, so every letter of a group is
        // one.
        match word.to_str() {
            Some(group) if group.starts_with('-') && !group.starts_with("--") => {
                let kept: String = group[1..].chars().filter(|&c| c != 'y').collect();
                if !kept.is_empty() {
                    words.push(OsString::from(format!("-{kept}")));
                }
            }
            _ => {
                value_next = valued.iter().any(|option| word == option.as_str());
                words.push(word.clone());
            }
        }
    }
    words.extend(args.iter().map(OsString::from));
    words
}

/// The command line of `command` run with `globals` but `--yes`, and the words it was parsed from.
///
/// # Errors
///
/// When the words do not parse, which only arguments the console was given that a command
/// refuses can cause.
fn handed_cli(
    globals: &[OsString],
    command: &HandoffCommand,
) -> Result<(Cli, Vec<OsString>), clap::Error> {
    let words = handed_words(globals, &command.args());
    let matches = help::command().try_get_matches_from(&words)?;
    let mut cli = Cli::from_arg_matches(&matches)?;
    // Whatever form it came in.
    cli.yes = false;
    Ok((cli, words))
}
