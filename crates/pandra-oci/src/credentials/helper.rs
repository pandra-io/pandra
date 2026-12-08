//! Docker credential helpers: `docker-credential-<name> get`, with the server key on standard
//! input, run through the secret stores' bounded child runner.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use pandra_fs::{CancelToken, EnvVars, find_program};
use pandra_secrets::SecretValue;
use pandra_secrets::process::{ChildFailure, ChildSpec, Finished, run_child};
use serde::Deserialize;

use super::TOKEN_USER;
use crate::{Credential, CredentialError, CredentialKind, CredentialSource};

/// How long a helper may run before its process group is killed.
const HELPER_TIMEOUT: Duration = Duration::from_secs(30);

/// What a helper prints on standard output when it has no entry for the server.
const HELPER_NOT_FOUND: &str = "credentials not found in native keychain";

/// A helper's answer to `get`; other fields are ignored.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Answer {
    #[serde(default)]
    username: String,
    secret: String,
}

/// Runs `docker-credential-<name> get` with `server_key` on standard input and only the
/// snapshot's environment; `None` when the helper has no entry for the server. `origin` is
/// Docker's configuration file and the setting that names the helper, for a missing helper's
/// error.
///
/// # Errors
///
/// [`CredentialError::HelperMissing`] when the program is not on the snapshot's `PATH`,
/// [`CredentialError::HelperFailed`] when it fails or answers something else,
/// [`CredentialError::HelperTimeout`] after `HELPER_TIMEOUT`, and
/// [`CredentialError::Cancelled`].
pub async fn run_helper(
    name: &str,
    server_key: &str,
    origin: (&Path, &str),
    source: CredentialSource,
    env: &EnvVars,
    cancel: &CancelToken,
) -> Result<Option<Credential>, CredentialError> {
    let helper = format!("docker-credential-{name}");
    let Some(program) = find_program(&helper, env) else {
        return Err(CredentialError::HelperMissing {
            helper,
            file: origin.0.to_owned(),
            key: origin.1.to_owned(),
        });
    };
    let spec = ChildSpec {
        program: &program,
        args: &[OsString::from("get")],
        env: env.to_pairs(),
        cwd: None,
        stdin: Some(format!("{server_key}\n").into_bytes()),
        timeout: HELPER_TIMEOUT,
    };
    match run_child(spec, cancel).await {
        Ok(finished) => parse_helper_output(&helper, source, finished),
        Err(failure) => Err(map_child_failure(&helper, failure)),
    }
}

/// Reads a finished helper: exit 0 with the JSON answer, the not-found sentence on standard
/// output, or a failure.
pub(crate) fn parse_helper_output(
    helper: &str,
    source: CredentialSource,
    finished: Finished,
) -> Result<Option<Credential>, CredentialError> {
    let Finished {
        status,
        stdout,
        stderr,
    } = finished;
    if status == Some(0) {
        let answer: Answer =
            serde_json::from_slice(&stdout).map_err(|_| CredentialError::HelperFailed {
                helper: helper.to_owned(),
                status: Some(0),
                stderr_tail: "the helper's output is not the expected JSON".to_owned(),
            })?;
        let kind = if answer.username == TOKEN_USER {
            CredentialKind::IdentityToken
        } else {
            CredentialKind::Password
        };
        return Ok(Some(Credential {
            username: answer.username,
            secret: SecretValue::new(answer.secret),
            kind,
            source,
        }));
    }
    if String::from_utf8_lossy(&stdout).trim() == HELPER_NOT_FOUND {
        return Ok(None);
    }
    Err(CredentialError::HelperFailed {
        helper: helper.to_owned(),
        status,
        stderr_tail: String::from_utf8_lossy_owned(stderr),
    })
}

/// The runner's failures as helper errors.
pub(crate) fn map_child_failure(helper: &str, failure: ChildFailure) -> CredentialError {
    let failed = |stderr_tail: String| CredentialError::HelperFailed {
        helper: helper.to_owned(),
        status: None,
        stderr_tail,
    };
    match failure {
        ChildFailure::Spawn(error) => failed(format!("could not start: {error}")),
        ChildFailure::Timeout { .. } => CredentialError::HelperTimeout {
            helper: helper.to_owned(),
        },
        ChildFailure::Io(error) => failed(error.to_string()),
        ChildFailure::Cancelled => CredentialError::Cancelled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finished(status: Option<i32>, stdout: &[u8], stderr: &[u8]) -> Finished {
        Finished {
            status,
            stdout: stdout.to_vec(),
            stderr: stderr.to_vec(),
        }
    }

    /// The reading as text: `password me s`, `token <token> s`, `none`, or the failure.
    fn read(status: Option<i32>, stdout: &[u8], stderr: &[u8]) -> String {
        match parse_helper_output(
            "docker-credential-fake",
            CredentialSource::PandraFile,
            finished(status, stdout, stderr),
        ) {
            Ok(Some(credential)) => format!(
                "{:?} {} {}",
                credential.kind,
                credential.username,
                credential.secret.expose()
            ),
            Ok(None) => "none".to_owned(),
            Err(CredentialError::HelperFailed {
                status,
                stderr_tail,
                ..
            }) => format!("failed {status:?} {stderr_tail}"),
            Err(other) => format!("{other:?}"),
        }
    }

    /// A case's name, the exit status, standard output and error, and the expected reading.
    type Row = (
        &'static str,
        Option<i32>,
        &'static [u8],
        &'static [u8],
        &'static str,
    );

    #[test]
    fn helper_output_rows() {
        let json = br#"{"ServerURL":"https://index.docker.io/v1/","Username":"me","Secret":"s"}"#;
        let token = br#"{"ServerURL":"ghcr.io","Username":"<token>","Secret":"rt"}"#;
        let rows: [Row; 7] = [
            ("an answer", Some(0), json, b"", "Password me s"),
            (
                "an identity token",
                Some(0),
                token,
                b"",
                "IdentityToken <token> rt",
            ),
            (
                "not JSON",
                Some(0),
                b"nope",
                b"",
                "failed Some(0) the helper's output is not the expected JSON",
            ),
            (
                "no Secret",
                Some(0),
                br#"{"Username":"me"}"#,
                b"",
                "failed Some(0) the helper's output is not the expected JSON",
            ),
            (
                "the not-found sentence",
                Some(1),
                b"credentials not found in native keychain\n",
                b"",
                "none",
            ),
            (
                "another failure",
                Some(3),
                b"",
                b"boom\n",
                "failed Some(3) boom\n",
            ),
            ("a signal", None, b"", b"", "failed None "),
        ];
        for (name, status, stdout, stderr, expected) in rows {
            assert_eq!(read(status, stdout, stderr), expected, "{name}");
        }
    }

    #[test]
    fn child_failures_map_to_helper_errors() {
        let helper = "docker-credential-fake";
        let timeout = ChildFailure::Timeout {
            limit: HELPER_TIMEOUT,
            stderr_tail: b"slow".to_vec(),
        };
        assert!(matches!(
            map_child_failure(helper, timeout),
            CredentialError::HelperTimeout { helper } if helper == "docker-credential-fake"
        ));
        assert!(matches!(
            map_child_failure(helper, ChildFailure::Cancelled),
            CredentialError::Cancelled
        ));
        let spawn = ChildFailure::Spawn(std::io::Error::other("denied"));
        assert!(matches!(
            map_child_failure(helper, spawn),
            CredentialError::HelperFailed { status: None, stderr_tail, .. } if stderr_tail == "could not start: denied"
        ));
    }
}
