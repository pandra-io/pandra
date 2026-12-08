//! `pandra session logs` and `pandra logs`: the arguments, the request they make, and how the log
//! is shown, line by line as the operation reads it.

use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::io::{self, ErrorKind as IoErrorKind};
use std::ops::{ControlFlow, RangeInclusive};
use std::process::ExitCode;
use std::str::FromStr;

use clap::builder::TypedValueParser;
use clap::error::ErrorKind;
use clap::{Arg, Args, Command};
use pandra_fs::EnvVars;
use pandra_ops::session::{LogSelection, LogsRequest, Since, log_text, session_logs};
use pandra_package::Untrusted;
use pandra_protocol::{LogEvent, SCHEMA_VERSION, json_line};
use tokio::runtime::Runtime;

use crate::args::Cli;
use crate::completion;
use crate::context;
use crate::output;
use crate::render::{self, Format, Style};
use crate::signals::SignalMode;

/// The arguments of `pandra session logs` and `pandra logs`.
#[derive(Debug, Args)]
pub(crate) struct LogsArgs {
    /// A session ID, a name, or a unique ID prefix.
    #[arg(value_name = "SESSION", add = completion::sessions())]
    session: String,
    /// Show only the entries numbered N, or N to M, in full; can be given several times.
    #[arg(
        long,
        value_name = "N[..M]",
        value_parser = Inert(item_range),
        conflicts_with_all = ["failed", "full", "tail", "since", "follow"],
    )]
    item: Vec<RangeInclusive<u64>>,
    /// Show only the failed tool calls, in full.
    #[arg(long, conflicts_with = "full")]
    failed: bool,
    /// Show every entry in full.
    #[arg(long)]
    full: bool,
    /// Show only the last N entries.
    #[arg(long, value_name = "N", value_parser = Inert(usize::from_str))]
    tail: Option<usize>,
    /// Show only the entries recorded at or after TIME: an RFC 3339 time, or a duration before
    /// now, such as 10m or 2h.
    #[arg(long, value_name = "TIME", value_parser = Inert(Since::from_str))]
    since: Option<Since>,
    /// Go on showing the entries of the running run until it ends.
    #[arg(short = 'f', long)]
    follow: bool,
}

impl LogsArgs {
    /// Whether the log goes on with the running run, `--follow`.
    pub(crate) fn follows(&self) -> bool {
        self.follow
    }

    /// The request these arguments make.
    fn request(&self) -> LogsRequest {
        let selection = if !self.item.is_empty() {
            LogSelection::Items(self.item.clone())
        } else if self.failed {
            LogSelection::Failed
        } else if self.full {
            LogSelection::Full
        } else {
            LogSelection::Default
        };
        LogsRequest {
            session: self.session.clone(),
            selection,
            tail: self.tail,
            since: self.since,
            follow: self.follow,
        }
    }
}

/// A value parser that reads a value with its function and, when the function fails, names the
/// value escaped, as every message names text it did not write: clap's own parsers repeat the
/// value as it is, so a control character in it would reach the terminal.
#[derive(Clone)]
pub(crate) struct Inert<F>(pub(crate) F);

impl<F, T, E> TypedValueParser for Inert<F>
where
    F: Fn(&str) -> Result<T, E> + Clone + Send + Sync + 'static,
    T: Clone + Send + Sync + 'static,
    E: fmt::Display,
{
    type Value = T;

    fn parse_ref(&self, cmd: &Command, arg: Option<&Arg>, value: &OsStr) -> Result<T, clap::Error> {
        let text = value.to_string_lossy();
        (self.0)(&text).map_err(|error| {
            let arg = arg.map_or_else(String::new, |arg| format!(" for '{arg}'"));
            cmd.clone().error(
                ErrorKind::ValueValidation,
                format!("invalid value '{}'{arg}: {error}", Untrusted(&*text)),
            )
        })
    }
}

/// `N` or `N..M`, with `1 <= N <= M`, as `--item` takes it.
fn item_range(text: &str) -> Result<RangeInclusive<u64>, &'static str> {
    const EXPECTED: &str = "expected an entry number, such as 3, or a range, such as 3..5";
    let number = |text: &str| {
        text.parse::<u64>()
            .ok()
            .filter(|number| *number >= 1)
            .ok_or(EXPECTED)
    };
    let (start, end) = text.split_once("..").unwrap_or((text, text));
    let (start, end) = (number(start)?, number(end)?);
    if start > end {
        return Err("a range ends at or after its start, such as 3..5");
    }
    Ok(start..=end)
}

/// Shows the log of the session `args` name, as `pandra session logs` and `pandra logs` do.
///
/// # Errors
///
/// When the log or the error cannot be written, other than to a closed standard output.
pub(crate) fn logs(
    cli: &Cli,
    runtime: &Runtime,
    args: &LogsArgs,
    signals: &SignalMode,
) -> io::Result<ExitCode> {
    let env_vars = EnvVars::from_vars(env::vars_os());
    let style = context::style(cli, &env_vars);
    let command = match context::build(cli, env_vars) {
        Ok(command) => command,
        Err(error) => return render::error(style, &error),
    };
    let mut sink = Sink {
        style,
        failure: None,
    };
    let version = LogEvent::Version {
        schema_version: SCHEMA_VERSION.to_owned(),
    };
    if style.format == Format::Json && sink.show(&version).is_break() {
        return sink.failure.map_or(Ok(ExitCode::SUCCESS), Err);
    }
    let request = args.request();
    let result = command.run(|cx| {
        let cx = &crate::signals::with_signals(cx.clone(), signals);
        runtime.block_on(session_logs(cx, &request, &mut |event| sink.show(&event)))
    });
    if let Some(failure) = sink.failure {
        return Err(failure);
    }
    // A signal ended a followed log: nothing more is printed.
    if let Some(exit) = crate::signals::stopped() {
        return Ok(exit);
    }
    match result {
        Ok(()) => Ok(ExitCode::SUCCESS),
        // After the version line, the error is the stream's last line.
        Err(error) if style.format == Format::Json => {
            let line = LogEvent::Error(error.to_error_object());
            output::stdout_text(&json_line(&line))?;
            Ok(ExitCode::from(error.exit_code()))
        }
        Err(error) => render::error(style, &error),
    }
}

/// Where the log's lines go: with `--json` each event on standard output; otherwise the runs and
/// the entries on standard output and the warnings on standard error.
struct Sink {
    style: Style,
    /// The error that stopped the output, other than a closed standard output.
    failure: Option<io::Error>,
}

impl Sink {
    /// Writes `event`, and stops the log when it cannot be written.
    fn show(&mut self, event: &LogEvent) -> ControlFlow<()> {
        let written = match (self.style.format, event) {
            (Format::Json, _) => output::stdout_stream(&json_line(event)),
            (Format::Text, LogEvent::Warning(issue)) => {
                output::stderr_text(&render::warning(issue, self.style.stderr))
            }
            (Format::Text, _) => output::stdout_stream(&log_text(event)),
        };
        match written {
            Ok(()) => ControlFlow::Continue(()),
            // The reader is gone, as with `head`: the command ends quietly.
            Err(error) if error.kind() == IoErrorKind::BrokenPipe => ControlFlow::Break(()),
            Err(error) => {
                self.failure = Some(error);
                ControlFlow::Break(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use crate::args::{Cli, Command};

    #[test]
    fn item_takes_a_number_or_a_range_from_1() {
        let items = |text: &str| {
            Cli::try_parse_from(["pandra", "logs", "s", "--item", text]).map(|cli| {
                match cli.command {
                    Some(Command::Logs(args)) => args.item[0].clone(),
                    other => panic!("not logs: {other:?}"),
                }
            })
        };
        assert_eq!(items("3").ok(), Some(3..=3));
        assert_eq!(items("3..5").ok(), Some(3..=5));
        assert_eq!(items("5..5").ok(), Some(5..=5));
        // The end-to-end tests own 0 and a range that ends before it starts.
        for text in ["0..2", "x", "3..", "..3", ""] {
            assert!(items(text).is_err(), "{text}");
        }
    }
}
