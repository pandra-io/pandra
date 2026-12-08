//! The binary inside a Pandra VM: process 1 (`pandra __guest init`), and the refusal of every
//! command but `skill` and `version`, since a run in a VM starts no other agent.

use std::env;
use std::ffi::OsString;
use std::io;
use std::process::ExitCode;

use pandra_fs::EnvVars;
use pandra_guest::boot::GUEST_VARIABLE;
use pandra_ops::OpError;
use pandra_protocol::ErrorCode;

use crate::args::{Cli, Command};
use crate::{context, output, render};

/// The exit code of a usage error.
const USAGE: u8 = 2;

/// What the refusal says, for an agent in the guest to pass on.
const REFUSAL: &str = "this command is not available in a microVM guest, because a run in a VM \
                       cannot start other agents; ask the user to run it on the host";

/// Runs `__guest init`, process 1 of a Pandra VM, on Linux; anything else after `__guest` is a
/// usage error.
pub(crate) fn guest_mode(raw: &[OsString]) -> ExitCode {
    #[cfg(target_os = "linux")]
    if raw.len() == 3 && raw[2] == "init" {
        pandra_guest::init::run();
    }
    #[cfg(not(target_os = "linux"))]
    let _ = raw;
    // The exit code is the report when standard error cannot be written.
    let _ = output::stderr_text("error: __guest is an internal mode of the Pandra VM guest\n");
    ExitCode::from(USAGE)
}

/// The refusal of `cli`'s command, rendered, when it runs in a guest (`PANDRA_GUEST=1`) and is not
/// one a guest runs: `skill`, `version`, the TUI hooks, and the answer tool.
pub(crate) fn refuse_in_guest(cli: &Cli) -> Option<io::Result<ExitCode>> {
    let env_vars = EnvVars::from_vars(env::vars_os());
    if env_vars
        .get(GUEST_VARIABLE)
        .is_none_or(|value| value != "1")
    {
        return None;
    }
    let allowed = cli.version
        || matches!(
            cli.command,
            Some(
                Command::Version
                    | Command::Skill(_)
                    | Command::TuiHook { .. }
                    | Command::AnswerTool { .. }
            )
        );
    if allowed {
        return None;
    }
    let error = OpError::new(ErrorCode::NotAvailableInVm, REFUSAL);
    Some(render::error(context::style(cli, &env_vars), &error))
}
