//! The steps that run a command online. When `PANDRA_OFFLINE` turned offline mode on, the steps an
//! error already has that download get the prefix that turns it off: every step of an incomplete
//! `sync`, and each `harness install` step of any error. An `offline_unavailable` error that does
//! not already offer it also gets a step that repeats the command line without each `--offline`
//! that is Pandra's option, keeping a harness argument after `--` and an option's value that reads
//! `--offline`, and writes each argument a shell would not read back as shown as `...`.

use std::ffi::{OsStr, OsString};
use std::str;

use clap::{Arg, Command, CommandFactory};
use pandra_ops::{OpError, Remediation};
use pandra_package::shell_command_escapes;
use pandra_protocol::{CommandLine, ErrorCode};

use crate::args::Cli;
use crate::context::{DOWNLOADS, ONLINE, offline_from_env};
use crate::detach;

/// The option that turns offline mode on.
const OFFLINE: &str = "--offline";

/// What the step writes in place of an argument it does not show, for the user to write again,
/// as a pinned run's step writes such a prompt.
const PLACEHOLDER: &str = "...";

/// `args`, a `pandra` command line after the program, as the step that runs it online repeats
/// them, and whether it wrote a placeholder the user must replace. It leaves out each `--offline`
/// that is Pandra's option: one before the first `--` that is not the value of the option before
/// it, which clap's definition of the command tells. An argument a shell would not read back as
/// shown, with a character a shown command escapes, such as a newline, or bytes that are not
/// UTF-8, is written as `...`, after its option's name when the option is written with its value
/// (`--prompt=...`, `-o...`), so the step stays the same command.
pub(crate) fn online_args(args: impl IntoIterator<Item = OsString>) -> (Vec<String>, bool) {
    let root = Cli::command();
    // The subcommands reached so far, outermost first.
    let mut levels = vec![&root];
    let mut kept = Vec::new();
    let mut placeholder = false;
    let mut args = args.into_iter().peekable();
    while let Some(arg) = args.next() {
        if arg == "--" {
            kept.push("--".to_owned());
            for arg in args.by_ref() {
                kept.push(shown(&arg, None, &mut placeholder));
            }
            break;
        }
        if arg == OFFLINE {
            continue;
        }
        let reading = read(&levels, arg.as_encoded_bytes());
        let value_next = match reading {
            Reading::ValueNext(option) => args.peek().is_some_and(|next| takes(option, next)),
            Reading::ValueAt(_) => false,
            Reading::Other => {
                let current = levels.last().copied();
                let subcommand = arg
                    .to_str()
                    .and_then(|name| current.and_then(|command| command.find_subcommand(name)));
                levels.extend(subcommand);
                false
            }
        };
        let value_at = match reading {
            Reading::ValueAt(at) => Some(at),
            Reading::ValueNext(_) | Reading::Other => None,
        };
        kept.push(shown(&arg, value_at, &mut placeholder));
        if value_next && let Some(value) = args.next() {
            kept.push(shown(&value, None, &mut placeholder));
        }
    }
    (kept, placeholder)
}

/// How an argument reads as an option.
#[derive(Clone, Copy)]
enum Reading<'c> {
    /// An option whose value is the next argument.
    ValueNext(&'c Arg),
    /// An option written with its value, which starts at this byte: `--name=VALUE`, or a short
    /// option that takes a value before the end of its cluster.
    ValueAt(usize),
    /// Anything else: a positional argument, or an option that takes no value.
    Other,
}

/// How `arg` reads, its options looked up from the innermost subcommand out to the top level,
/// where a global option is defined.
fn read<'c>(levels: &[&'c Command], arg: &[u8]) -> Reading<'c> {
    let find = |matches: &dyn Fn(&Arg) -> bool| {
        levels
            .iter()
            .rev()
            .find_map(|command| command.get_arguments().find(|option| matches(option)))
            .filter(|option| option.get_action().takes_values())
    };
    if let Some(long) = arg.strip_prefix(b"--") {
        if let Some(equals) = long.iter().position(|&byte| byte == b'=') {
            return Reading::ValueAt(2 + equals + 1);
        }
        let Ok(long) = str::from_utf8(long) else {
            return Reading::Other;
        };
        return find(&|option| option.get_long() == Some(long))
            .map_or(Reading::Other, Reading::ValueNext);
    }
    let Some(letters) = arg.strip_prefix(b"-") else {
        return Reading::Other;
    };
    // The first short option of a cluster that takes a value takes the rest of the cluster.
    for (at, &letter) in letters.iter().enumerate() {
        if !letter.is_ascii_alphanumeric() {
            return Reading::Other;
        }
        if let Some(option) = find(&|option| option.get_short() == Some(char::from(letter))) {
            return if at + 1 == letters.len() {
                Reading::ValueNext(option)
            } else {
                Reading::ValueAt(1 + at + 1)
            };
        }
    }
    Reading::Other
}

/// Whether clap takes `next` as the value of `option`: one that starts with `-` only when the
/// option allows it, as `--prompt` does.
fn takes(option: &Arg, next: &OsStr) -> bool {
    !option.is_require_equals_set()
        && (!next.as_encoded_bytes().starts_with(b"-") || option.is_allow_hyphen_values_set())
}

/// `arg` as the step shows it: as given, or, when a shell would not read it back, `...` in place
/// of its value, after the option's name when its value starts at `value_at`, and `placeholder`
/// set.
fn shown(arg: &OsStr, value_at: Option<usize>, placeholder: &mut bool) -> String {
    if let Some(text) = arg.to_str()
        && !text.chars().any(shell_command_escapes)
    {
        return text.to_owned();
    }
    *placeholder = true;
    let name = value_at
        .and_then(|at| str::from_utf8(&arg.as_encoded_bytes()[..at]).ok())
        .filter(|name| !name.chars().any(shell_command_escapes));
    format!("{}{PLACEHOLDER}", name.unwrap_or_default())
}

/// `error` with its steps that run a command online. When `PANDRA_OFFLINE` turned offline mode
/// on, every step of a `sync_incomplete` error and each `harness install` step of any error get
/// `env PANDRA_OFFLINE=0`. An `offline_unavailable` error also gets this command without the
/// `--offline` that is Pandra's option, with that prefix when the variable turned offline mode on,
/// unless one of its steps already is that command.
pub(crate) fn offline_remedy(error: OpError) -> OpError {
    let offline_from_env = offline_from_env();
    let online = |command: &CommandLine| {
        CommandLine::new(
            ONLINE
                .into_iter()
                .map(str::to_owned)
                .chain(command.args().iter().cloned()),
        )
    };
    // `sync` lists what it could not install, each step a command that needs the network.
    if error.code() == ErrorCode::SyncIncomplete && offline_from_env {
        return error.with_commands(online);
    }
    // A step that installs a harness or syncs downloads, which the variable would refuse again.
    let online_installs = |command: &CommandLine| {
        if pandra_args(command).is_some_and(|args| {
            DOWNLOADS
                .iter()
                .any(|download| args.iter().take(download.len()).eq(download.iter()))
        }) {
            online(command)
        } else {
            command.clone()
        }
    };
    let error = if offline_from_env {
        error.with_commands(online_installs)
    } else {
        error
    };
    if error.code() != ErrorCode::OfflineUnavailable {
        return error;
    }
    let mut args: Vec<String> = Vec::new();
    if offline_from_env {
        args.extend(ONLINE.map(str::to_owned));
    }
    args.push("pandra".to_owned());
    let (online, placeholder) = online_args(detach::command_args());
    args.extend(online);
    let command = CommandLine::new(args);
    // A step that already repeats the command online, as the one of a failed install does,
    // would only be said twice.
    if error.offers(&command) {
        return error;
    }
    let description = if placeholder {
        "run the command online, with each `...` written again as you gave it"
    } else {
        "run the command online"
    };
    error.with_remediation(Remediation {
        command,
        needs_user: placeholder,
        description: description.to_owned(),
    })
}

/// The arguments of the `pandra` command `command` after `pandra` and the `--config-file FILE` a
/// step names; `None` for another program.
fn pandra_args(command: &CommandLine) -> Option<&[String]> {
    match command.args() {
        [pandra, flag, _, rest @ ..] if pandra == "pandra" && flag == "--config-file" => Some(rest),
        [pandra, rest @ ..] if pandra == "pandra" => Some(rest),
        _ => None,
    }
}
