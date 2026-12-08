//! The `command` source: a shell command whose standard output is the value.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use pandra_fs::{CancelToken, EnvVars};

use crate::error::{SecretError, StripNewline, Unreadable, check_value};
use crate::process::{ChildFailure, ChildSpec, run_child};
use crate::source::StoreKind;
use crate::value::SecretValue;

/// The shell that runs a command.
pub(crate) const SHELL: &str = "/bin/sh";

/// Runs `command` with `/bin/sh -c` in `dir`, the configuration file's directory, with the whole
/// snapshot as its environment and no input, and takes its standard output minus one trailing
/// newline as the value.
pub(crate) async fn read_command(
    command: &str,
    env: &EnvVars,
    dir: &Path,
    timeout: Duration,
    cancel: &CancelToken,
) -> Result<SecretValue, SecretError> {
    let unreadable = |problem| SecretError::Unreadable {
        kind: StoreKind::Command,
        reference: command.to_owned(),
        problem,
    };
    let args = [OsString::from("-c"), OsString::from(command)];
    let spec = ChildSpec {
        program: Path::new(SHELL),
        args: &args,
        env: env.to_pairs(),
        cwd: Some(dir),
        stdin: None,
        timeout,
    };
    let finished = match run_child(spec, cancel).await {
        Ok(finished) => finished,
        Err(ChildFailure::Spawn(error) | ChildFailure::Io(error)) => {
            return Err(unreadable(Unreadable::Io(error)));
        }
        Err(ChildFailure::Timeout { limit, stderr_tail }) => {
            return Err(unreadable(Unreadable::Timeout {
                limit,
                stderr: String::from_utf8_lossy_owned(stderr_tail),
            }));
        }
        Err(ChildFailure::Cancelled) => return Err(SecretError::Cancelled),
    };
    let stderr = finished.stderr_text();
    if finished.status != Some(0) {
        return Err(unreadable(Unreadable::CommandFailed {
            exit: finished.status,
            stderr,
        }));
    }
    let value = check_value(finished.stdout, StripNewline::One).map_err(unreadable)?;
    if value.expose().is_empty() {
        return Err(unreadable(Unreadable::Empty { stderr }));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use pandra_test_support::TempDir;

    use super::*;

    fn env(vars: &[(&str, &str)]) -> EnvVars {
        EnvVars::from_vars(
            vars.iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value))),
        )
    }

    async fn read(command: &str, env: &EnvVars, dir: &Path) -> Result<SecretValue, SecretError> {
        read_command(
            command,
            env,
            dir,
            crate::secrets::TOOL_TIMEOUT,
            &CancelToken::new(),
        )
        .await
    }

    #[tokio::test]
    async fn runs_in_the_configuration_directory_with_the_snapshot() {
        let dir = TempDir::new();
        let snapshot = env(&[("HOME", "/home/u"), ("PANDRA_SECRET_T", "c")]);
        let canonical = dir.path().canonicalize().unwrap();
        assert_eq!(
            read("pwd", &snapshot, dir.path()).await.unwrap().expose(),
            canonical.to_str().unwrap()
        );
        assert_eq!(
            read("printf %s \"$PANDRA_SECRET_T\"", &snapshot, dir.path())
                .await
                .unwrap()
                .expose(),
            "c"
        );
    }

    #[tokio::test]
    async fn stdin_is_not_connected() {
        let dir = TempDir::new();
        let snapshot = env(&[("PATH", "/usr/bin:/bin")]);
        let value = read(
            "[ -t 0 ] && exit 8; [ -p /dev/stdin ] && exit 9; cat; echo done",
            &snapshot,
            dir.path(),
        )
        .await
        .unwrap();
        assert_eq!(value.expose(), "done");
    }

    #[tokio::test]
    async fn failures_are_unreadable_with_stderr() {
        let dir = TempDir::new();
        let snapshot = env(&[("PATH", "/usr/bin:/bin")]);
        let error = read("echo oops >&2; exit 3", &snapshot, dir.path())
            .await
            .unwrap_err();
        assert!(
            matches!(
                &error,
                SecretError::Unreadable {
                    kind: StoreKind::Command,
                    problem: Unreadable::CommandFailed { exit: Some(3), stderr },
                    ..
                } if stderr == "oops\n"
            ),
            "{error:?}"
        );
        let error = read("echo empty >&2; printf ''", &snapshot, dir.path())
            .await
            .unwrap_err();
        assert!(
            matches!(
                &error,
                SecretError::Unreadable { problem: Unreadable::Empty { stderr }, .. }
                    if stderr == "empty\n"
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn timeout_is_unreadable() {
        let dir = TempDir::new();
        let snapshot = env(&[("PATH", "/usr/bin:/bin")]);
        let limit = Duration::from_millis(200);
        let error = read_command(
            "echo waiting >&2; sleep 30; echo late",
            &snapshot,
            dir.path(),
            limit,
            &CancelToken::new(),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                &error,
                SecretError::Unreadable { problem: Unreadable::Timeout { limit: got, stderr }, .. }
                    if *got == limit && stderr == "waiting\n"
            ),
            "{error:?}"
        );
    }
}
