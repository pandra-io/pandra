//! The first words of the remediation steps that run a `pandra` command reading the
//! configuration: `--config-file` is repeated when the failed command's file came from it, or,
//! for a step the user runs in another shell, from `PANDRA_CONFIG_FILE`, so the step reads or
//! edits the same file.

use pandra_config::ConfigOrigin;
use pandra_fs::NetworkMode;
use pandra_harness::managed::{BuildStep, StepCommand};
use pandra_protocol::CommandLine;

use crate::{Context, Remediation};

/// `pandra config ARGS`, with `--config-file` when this command's file came from it, so that a
/// command shown to the user changes the same file.
pub(crate) fn config_command<S: Into<String>>(
    cx: &Context,
    args: impl IntoIterator<Item = S>,
) -> CommandLine {
    pandra_command(
        cx,
        std::iter::once("config".to_owned()).chain(args.into_iter().map(Into::into)),
    )
}

/// `pandra ARGS`, with `--config-file` when the command line chose the file, as [`config_command`]
/// builds a `config` step, for another command that reads or edits the configuration, such as
/// `pandra harness use`, so the step edits the file the failed command used.
pub(crate) fn pandra_command<S: Into<String>>(
    cx: &Context,
    args: impl IntoIterator<Item = S>,
) -> CommandLine {
    command_on_file(cx, args, |origin| origin == ConfigOrigin::Flag)
}

/// [`config_command`] for a `config` command that only reads the configuration, and so also runs
/// with `--no-config`: the step repeats `--no-config` when this command read none, so it reads
/// what the failed command read.
pub(crate) fn config_read_command<S: Into<String>>(
    cx: &Context,
    args: impl IntoIterator<Item = S>,
) -> CommandLine {
    if cx.config_path().is_none() {
        let words = ["pandra", "--no-config", "config"].map(str::to_owned);
        return CommandLine::new(words.into_iter().chain(args.into_iter().map(Into::into)));
    }
    config_command(cx, args)
}

/// [`pandra_command`] for a step that runs `pandra add` in place of the failed command: it also
/// repeats `--no-config` and `--offline` when the failed command ran with them, so the step reads
/// the same configuration and fetches nothing the failed command would not.
pub(crate) fn add_command<S: Into<String>>(
    cx: &Context,
    args: impl IntoIterator<Item = S>,
) -> CommandLine {
    let mut words = pandra_words(cx);
    if cx.no_config_flag() {
        words.push("--no-config".to_owned());
    }
    words.extend(args.into_iter().map(Into::into));
    if cx.network() == NetworkMode::Offline {
        words.push("--offline".to_owned());
    }
    CommandLine::new(words)
}

/// The remediation of a step a harness's adapter gives, which the user runs: a command that runs
/// `pandra` is built with [`pandra_command`], so it uses the file the failed command used.
pub(crate) fn adapter_step(cx: &Context, step: &BuildStep) -> Remediation {
    let command = match step.command {
        StepCommand::Pandra(args) => pandra_command(cx, args.iter().copied()),
        StepCommand::Program(words) => CommandLine::new(words.iter().copied()),
    };
    Remediation {
        command,
        needs_user: true,
        description: step.description.to_owned(),
    }
}

/// [`config_command`] for a command the user runs in a shell of their own, such as one outside the
/// agent that ran a nested Pandra: `--config-file` also names a file `PANDRA_CONFIG_FILE` chose,
/// which that shell may not set.
pub(crate) fn config_command_elsewhere<S: Into<String>>(
    cx: &Context,
    args: impl IntoIterator<Item = S>,
) -> CommandLine {
    command_on_file(
        cx,
        std::iter::once("config".to_owned()).chain(args.into_iter().map(Into::into)),
        |origin| origin != ConfigOrigin::Default,
    )
}

/// The arguments of `flag` with `value` in a step: `FLAG VALUE`, or `FLAG=VALUE` for a value that
/// starts with `-`, which the command line would read as an option of its own.
pub(crate) fn option_args(flag: &str, value: &str) -> Vec<String> {
    if value.starts_with('-') {
        vec![format!("{flag}={value}")]
    } else {
        vec![flag.to_owned(), value.to_owned()]
    }
}

/// [`pandra_command`] for a command the user runs in a shell of their own, as
/// [`config_command_elsewhere`] is to [`config_command`]: it also names a file the environment
/// chose, and `--no-config` when this command read none, which that shell may not choose.
pub(crate) fn pandra_command_elsewhere<S: Into<String>>(
    cx: &Context,
    args: impl IntoIterator<Item = S>,
) -> CommandLine {
    if cx.config_path().is_none() {
        let words = ["pandra".to_owned(), "--no-config".to_owned()];
        return CommandLine::new(words.into_iter().chain(args.into_iter().map(Into::into)));
    }
    command_on_file(cx, args, |origin| origin != ConfigOrigin::Default)
}

/// The first words of a step that runs a command reading the configuration: `pandra`, and
/// `--config-file FILE` when the command line chose the file. Code that builds a step without a
/// [`Context`] gets these words from its caller.
#[must_use]
pub fn pandra_words(cx: &Context) -> Vec<String> {
    words_on_file(cx, |origin| origin == ConfigOrigin::Flag)
}

/// `pandra`, and `--config-file FILE` when the file's origin passes `named`.
fn words_on_file(cx: &Context, named: impl Fn(ConfigOrigin) -> bool) -> Vec<String> {
    let mut words = vec!["pandra".to_owned()];
    if let Some(path) = cx.config_path().filter(|path| named(path.origin())) {
        words.push("--config-file".to_owned());
        words.push(path.path().display().to_string());
    }
    words
}

/// `pandra ARGS`, with `--config-file` when the file's origin passes `named`.
fn command_on_file<S: Into<String>>(
    cx: &Context,
    args: impl IntoIterator<Item = S>,
    named: impl Fn(ConfigOrigin) -> bool,
) -> CommandLine {
    let mut words = words_on_file(cx, named);
    words.extend(args.into_iter().map(Into::into));
    CommandLine::new(words)
}
