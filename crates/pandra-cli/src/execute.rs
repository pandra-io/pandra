//! How a command runs its operation: build the context, run the operation in it, and show the
//! document or the error.

use std::env;
use std::io;
use std::process::ExitCode;

use pandra_fs::EnvVars;
use pandra_ops::{Context, OpError};

use crate::args::Cli;
use crate::context;
use crate::offline_arg;
use crate::progress::Outcome;
use crate::render::{self, Format, Style};

/// Builds the context, runs `operation` in it, and shows its document with `show` or its error.
pub(crate) fn execute<T>(
    cli: &Cli,
    operation: impl FnOnce(&Context) -> Result<T, OpError>,
    show: impl FnOnce(Style, &T) -> io::Result<()>,
) -> io::Result<ExitCode> {
    execute_with_partial(cli, operation, show, |_, _| Ok(()))
}

/// Like [`execute`], and a failure first shows what the operation did before it failed with
/// `partial`, so that the result stays on standard output ahead of the error.
pub(crate) fn execute_with_partial<T>(
    cli: &Cli,
    operation: impl FnOnce(&Context) -> Result<T, OpError>,
    show: impl FnOnce(Style, &T) -> io::Result<()>,
    partial: impl FnOnce(Style, &OpError) -> io::Result<()>,
) -> io::Result<ExitCode> {
    execute_ending(cli, Outcome::Done, operation, show, partial)
}

/// Like [`execute_with_partial`], with the progress line settled as `success` when the operation
/// succeeds.
pub(crate) fn execute_ending<T>(
    cli: &Cli,
    success: Outcome,
    operation: impl FnOnce(&Context) -> Result<T, OpError>,
    show: impl FnOnce(Style, &T) -> io::Result<()>,
    partial: impl FnOnce(Style, &OpError) -> io::Result<()>,
) -> io::Result<ExitCode> {
    execute_ending_exit(
        cli,
        success,
        operation,
        |style, document| show(style, document).map(|()| ExitCode::SUCCESS),
        partial,
    )
}

/// Like [`execute_with_partial`], with `show` returning the exit code of a document that tells how
/// something else ended.
pub(crate) fn execute_with_partial_exit<T>(
    cli: &Cli,
    operation: impl FnOnce(&Context) -> Result<T, OpError>,
    show: impl FnOnce(Style, &T) -> io::Result<ExitCode>,
    partial: impl FnOnce(Style, &OpError) -> io::Result<()>,
) -> io::Result<ExitCode> {
    execute_ending_exit(cli, Outcome::Done, operation, show, partial)
}

/// [`execute_ending`], with `show` returning the exit code.
fn execute_ending_exit<T>(
    cli: &Cli,
    success: Outcome,
    operation: impl FnOnce(&Context) -> Result<T, OpError>,
    show: impl FnOnce(Style, &T) -> io::Result<ExitCode>,
    partial: impl FnOnce(Style, &OpError) -> io::Result<()>,
) -> io::Result<ExitCode> {
    let env_vars = EnvVars::from_vars(env::vars_os());
    let style = context::style(cli, &env_vars);
    match context::build(cli, env_vars).and_then(|command| command.run_ending(success, operation)) {
        Ok(document) => show(style, &document),
        Err(error) => {
            let error = offline_arg::offline_remedy(error);
            // With --json the error document carries the same data, so nothing is shown first.
            if style.format == Format::Text {
                partial(style, &error)?;
            }
            render::error(style, &error)
        }
    }
}
