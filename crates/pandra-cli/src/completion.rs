//! Shell completion: the shell asks the binary for candidates as the user types
//! (`PANDRA_COMPLETE=<shell> pandra -- <words>`), and `pandra completion SHELL` prints the script
//! that registers that request with the shell.
//!
//! The completers read only local state, through listings that create, lock, and fetch nothing.
//! A completer that cannot read something offers nothing for it, so completion never fails the
//! shell. The shells' scripts put candidates on the command line as they are, and bash also
//! expands them as globs, so only a candidate that is one inert word in every shell is offered:
//! letters, digits, and the punctuation of paths and references. A file name or a record that
//! holds anything else (a space, a control character, shell or glob syntax) is left out, as is
//! help text with such a character.

use std::env;
use std::ffi::OsStr;
use std::io;
use std::process::ExitCode;

use clap::builder::StyledStr;
use clap::{ValueEnum, ValueHint};
use clap_complete::engine::ValueCompleter as _;
use clap_complete::env::{Bash, EnvCompleter, Fish, Powershell, Zsh};
use clap_complete::{ArgValueCompleter, CompletionCandidate, PathCompleter};
use pandra_fs::{Dirs, EnvVars};
use pandra_protocol::command_reference;

/// The variable whose value names the shell asking for candidates.
pub(crate) const COMPLETE_VAR: &str = "PANDRA_COMPLETE";

/// The program's name, which the registration script registers and calls.
const PROGRAM: &str = "pandra";

/// The shells `pandra completion` registers with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Shell {
    Bash,
    Zsh,
    Fish,
    Powershell,
}

/// Prints the script that registers completion with `shell`.
pub(crate) fn completion(shell: Shell) -> io::Result<ExitCode> {
    let completer: &dyn EnvCompleter = match shell {
        Shell::Bash => &Bash,
        Shell::Zsh => &Zsh,
        Shell::Fish => &Fish,
        Shell::Powershell => &Powershell,
    };
    completer.write_registration(
        COMPLETE_VAR,
        PROGRAM,
        PROGRAM,
        PROGRAM,
        &mut io::stdout().lock(),
    )?;
    Ok(ExitCode::SUCCESS)
}

/// Local names, unique short names of installed agents, and installed references for a REF
/// argument, or paths for a word that starts like one.
pub(crate) fn complete_ref(current: &OsStr) -> Vec<CompletionCandidate> {
    if current
        .to_str()
        .is_some_and(|word| word.starts_with(['/', '.']))
    {
        return complete_path(current);
    }
    let Some(dirs) = dirs() else {
        return Vec::new();
    };
    let words = pandra_ops::list_local_names(&dirs)
        .into_iter()
        .chain(pandra_ops::list_short_names(&dirs))
        .chain(pandra_ops::list_references(&dirs));
    candidates(current, words.map(|value| (value, None)))
}

/// Paths that are one inert word, as [`is_inert`] says.
fn complete_path(current: &OsStr) -> Vec<CompletionCandidate> {
    PathCompleter::any()
        .complete(current)
        .into_iter()
        .filter(|candidate| candidate.get_value().to_str().is_some_and(is_inert))
        .collect()
}

/// `command` with the path completion of [`complete_path`] on every argument that would
/// otherwise get clap's own, which writes file names to the shell as they are, in each of its
/// subcommands too.
pub(crate) fn with_clean_paths(command: clap::Command) -> clap::Command {
    command
        .mut_args(|arg| {
            let path = matches!(
                arg.get_value_hint(),
                ValueHint::AnyPath | ValueHint::FilePath | ValueHint::DirPath
            );
            if path && arg.get::<ArgValueCompleter>().is_none() {
                arg.add(ArgValueCompleter::new(complete_path))
            } else {
                arg
            }
        })
        .mut_subcommands(with_clean_paths)
}

/// Session names and short IDs, each with its agent as help.
pub(crate) fn complete_session(current: &OsStr) -> Vec<CompletionCandidate> {
    let Some(dirs) = dirs() else {
        return Vec::new();
    };
    let words = pandra_ops::listed_sessions(&dirs)
        .into_iter()
        .flat_map(|session| {
            let agent = command_reference(&session.agent);
            let name = session
                .name
                .map(|name| (name.to_string(), Some(agent.clone())));
            name.into_iter().chain([(session.id.short(), Some(agent))])
        });
    candidates(current, words)
}

/// The harnesses this build has an adapter for.
pub(crate) fn complete_harness(current: &OsStr) -> Vec<CompletionCandidate> {
    let names = pandra_ops::adapter_names().into_iter().map(str::to_owned);
    candidates(current, names.map(|name| (name, None)))
}

/// The names `pandra schema NAME` takes.
pub(crate) fn complete_schema(current: &OsStr) -> Vec<CompletionCandidate> {
    let names = pandra_ops::schema_list().schemas.into_iter();
    candidates(current, names.map(|entry| (entry.name, None)))
}

/// The completer of a REF argument.
pub(crate) fn refs() -> ArgValueCompleter {
    ArgValueCompleter::new(complete_ref)
}

/// The completer of a SESSION argument.
pub(crate) fn sessions() -> ArgValueCompleter {
    ArgValueCompleter::new(complete_session)
}

/// The completer of `--harness`.
pub(crate) fn harnesses() -> ArgValueCompleter {
    ArgValueCompleter::new(complete_harness)
}

/// The completer of `pandra schema NAME`.
pub(crate) fn schemas() -> ArgValueCompleter {
    ArgValueCompleter::new(complete_schema)
}

/// The directories the process's environment names, or `None` when it names none.
fn dirs() -> Option<Dirs> {
    Dirs::from_env(&EnvVars::from_vars(env::vars_os())).ok()
}

/// The values that start with `current` and are one inert word, with their help when it is one
/// too, as [`is_inert`] says. A word that is not UTF-8 matches nothing.
fn candidates(
    current: &OsStr,
    values: impl Iterator<Item = (String, Option<String>)>,
) -> Vec<CompletionCandidate> {
    let Some(word) = current.to_str() else {
        return Vec::new();
    };
    values
        .filter(|(value, _)| value.starts_with(word) && is_inert(value))
        .map(|(value, help)| {
            let help = help.filter(|help| is_inert(help)).map(StyledStr::from);
            CompletionCandidate::new(value).help(help)
        })
        .collect()
}

/// Whether `text` is one word that no shell splits, expands, or evaluates: letters, digits, and
/// the punctuation that paths and references use.
fn is_inert(text: &str) -> bool {
    // A leading `~` or `~/` expands to the home directory the path was completed from.
    let text = match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest,
        _ => text,
    };
    text.chars().all(|c| {
        c.is_alphanumeric()
            || matches!(c, '-' | '_' | '.' | '/' | ':' | '@' | '+' | '=' | ',' | '%')
    })
}
