//! The macOS keychain through the `security` program: reads take `find-generic-password
//! -w`'s standard output, and writes send one `add-generic-password` line on standard input to
//! `security -i`, so the value never appears in the arguments.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use pandra_fs::{CancelToken, EnvVars, to_hex};

use crate::error::{SecretError, StripNewline, Unreadable, check_value};
use crate::host::child_env;
use crate::keychain::check_names;
use crate::process::{ChildFailure, ChildSpec, Finished, run_child};
use crate::source::{StoreKind, StoreState, WriteMode};
use crate::value::SecretValue;

/// `security`'s exit code when the item is not in the keychain.
const EXIT_NOT_FOUND: i32 = 44;
/// `security`'s exit code when the item already exists.
const EXIT_EXISTS: i32 = 45;
/// The longest `security -i` command, newline included: `security` reads each command into a
/// 4096-byte buffer and runs the rest of a longer line as another command, so a longer value
/// would be stored cut. go-keyring refuses such a write the same way.
const MAX_COMMAND_BYTES: usize = 4095;
/// How `security` is named in errors.
const PROGRAM_NAME: &str = "security";

/// The macOS keychain through the `security` program.
#[derive(Debug)]
pub(crate) struct SecurityKeychain {
    /// `/usr/bin/security`, or the fake program that tests choose on any platform.
    pub(crate) program: PathBuf,
    /// How long one call may take.
    pub(crate) timeout: Duration,
}

impl SecurityKeychain {
    /// The keychain of this Mac, through `/usr/bin/security`.
    #[cfg_attr(
        not(target_os = "macos"),
        expect(dead_code, reason = "only macOS reads its keychain through security")
    )]
    pub(crate) fn for_host(timeout: Duration) -> SecurityKeychain {
        SecurityKeychain {
            program: PathBuf::from("/usr/bin/security"),
            timeout,
        }
    }

    /// Reads the generic password of `service` and `account`.
    pub(crate) async fn read(
        &self,
        service: &str,
        account: &str,
        env: &EnvVars,
        cancel: &CancelToken,
    ) -> Result<SecretValue, SecretError> {
        check_names(service, account)?;
        let args = ["find-generic-password", "-s", service, "-a", account, "-w"];
        let finished = self.run(&args, None, env, cancel, service, account).await?;
        match finished.status {
            // `security` ends the value with one newline.
            Some(0) => check_value(finished.stdout, StripNewline::One)
                .map_err(|problem| unreadable(service, account, problem)),
            Some(EXIT_NOT_FOUND) => Err(SecretError::Missing {
                kind: StoreKind::Keychain,
                reference: reference(service, account),
            }),
            // On a failure `security` prints an error line, never the value.
            _ => Err(tool_failure(service, account, &finished)),
        }
    }

    /// Whether the keychain holds a generic password of `service` and `account`, found without
    /// `-w`, so that no value is read and no access is asked for.
    pub(crate) async fn holds(
        &self,
        service: &str,
        account: &str,
        env: &EnvVars,
        cancel: &CancelToken,
    ) -> Result<bool, SecretError> {
        check_names(service, account)?;
        let args = ["find-generic-password", "-s", service, "-a", account];
        let finished = self.run(&args, None, env, cancel, service, account).await?;
        match finished.status {
            Some(0) => Ok(true),
            Some(EXIT_NOT_FOUND) => Ok(false),
            _ => Err(tool_failure(service, account, &finished)),
        }
    }

    /// Deletes the generic password of `service` and `account`: `true` when `security` deleted
    /// it, `false` when the keychain held none.
    pub(crate) async fn delete(
        &self,
        service: &str,
        account: &str,
        env: &EnvVars,
        cancel: &CancelToken,
    ) -> Result<bool, SecretError> {
        check_names(service, account)?;
        let args = ["delete-generic-password", "-s", service, "-a", account];
        let finished = self.run(&args, None, env, cancel, service, account).await?;
        match finished.status {
            Some(0) => Ok(true),
            Some(EXIT_NOT_FOUND) => Ok(false),
            _ => Err(tool_failure(service, account, &finished)),
        }
    }

    /// Whether a value could be written now. `security` finds out only when it writes, so this
    /// checks nothing; the write reports a locked keychain without prompting.
    #[expect(clippy::unused_self, reason = "the same call as the Linux keychain's")]
    pub(crate) fn check_writable(
        &self,
        _env: &EnvVars,
        _cancel: &CancelToken,
    ) -> impl Future<Output = Result<(), SecretError>> {
        std::future::ready(Ok(()))
    }

    /// Writes `value` as the generic password of `service` and `account`; `Replace` overwrites an
    /// existing item, `Create` fails on one.
    pub(crate) async fn write(
        &self,
        service: &str,
        account: &str,
        value: &SecretValue,
        mode: WriteMode,
        env: &EnvVars,
        cancel: &CancelToken,
    ) -> Result<(), SecretError> {
        check_names(service, account)?;
        let line = add_line(service, account, &to_hex(value.expose().as_bytes()), mode);
        if line.len() > MAX_COMMAND_BYTES {
            return Err(SecretError::InvalidReference {
                kind: StoreKind::Keychain,
                reference: reference(service, account),
                reason: "the value is too long for the keychain's security tool: about 2,000 bytes at most",
            });
        }
        let finished = self
            .run(
                &["-i"],
                Some(line.into_bytes()),
                env,
                cancel,
                service,
                account,
            )
            .await?;
        match finished.status {
            Some(0) => Ok(()),
            Some(EXIT_EXISTS) => Err(SecretError::Exists {
                kind: StoreKind::Keychain,
                reference: reference(service, account),
            }),
            _ => Err(tool_failure(service, account, &finished)),
        }
    }

    /// Whether the keychain can be used here: `program` exists and is a file; no process
    /// is run, because `security` can prompt.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "the same signature as the Secret Service's check, which waits for the bus"
    )]
    pub(crate) async fn is_available(&self, _env: &EnvVars) -> bool {
        self.program.is_file()
    }

    async fn run(
        &self,
        args: &[&str],
        stdin: Option<Vec<u8>>,
        env: &EnvVars,
        cancel: &CancelToken,
        service: &str,
        account: &str,
    ) -> Result<Finished, SecretError> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let spec = ChildSpec {
            program: &self.program,
            args: &args,
            env: child_env(env, StoreKind::Keychain),
            cwd: None,
            stdin,
            timeout: self.timeout,
        };
        run_child(spec, cancel)
            .await
            .map_err(|failure| match failure {
                ChildFailure::Spawn(error) => {
                    let reason = if error.kind() == io::ErrorKind::NotFound {
                        format!("{} is missing", self.program.display())
                    } else {
                        format!("{} could not start: {error}", self.program.display())
                    };
                    SecretError::StoreUnavailable {
                        kind: StoreKind::Keychain,
                        state: StoreState::Unavailable { reason },
                    }
                }
                ChildFailure::Io(error) => unreadable(service, account, Unreadable::Io(error)),
                ChildFailure::Timeout { limit, stderr_tail } => unreadable(
                    service,
                    account,
                    Unreadable::Timeout {
                        limit,
                        stderr: String::from_utf8_lossy_owned(stderr_tail),
                    },
                ),
                ChildFailure::Cancelled => SecretError::Cancelled,
            })
    }
}

/// `"` and `\` escaped, in double quotes: one argument of a `security -i` line.
pub(crate) fn quote(arg: &str) -> String {
    format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The `security -i` line that adds the item, `-U` replacing an existing one.
pub(crate) fn add_line(service: &str, account: &str, hex: &str, mode: WriteMode) -> String {
    let update = match mode {
        WriteMode::Replace => " -U",
        WriteMode::Create => "",
    };
    format!(
        "add-generic-password{update} -s {} -a {} -X {hex}\n",
        quote(service),
        quote(account)
    )
}

fn reference(service: &str, account: &str) -> String {
    format!("{service}/{account}")
}

fn unreadable(service: &str, account: &str, problem: Unreadable) -> SecretError {
    SecretError::Unreadable {
        kind: StoreKind::Keychain,
        reference: reference(service, account),
        problem,
    }
}

fn tool_failure(service: &str, account: &str, finished: &Finished) -> SecretError {
    unreadable(
        service,
        account,
        Unreadable::Tool {
            program: PROGRAM_NAME,
            stderr: finished.stderr_text(),
        },
    )
}

#[cfg(test)]
mod tests {
    use pandra_test_support::{FakeTool, TempDir, ToolAnswer, ToolScenario};

    use super::*;

    const NOT_FOUND: &str = "security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.\n";
    const EXISTS: &str = "security: SecKeychainItemCreateFromContent: The specified item already exists in the keychain.\n";
    const READ_ARGS: &[&str] = &["find-generic-password", "-s", "pandra", "-a", "tok"];

    fn env() -> EnvVars {
        EnvVars::from_vars([
            ("HOME".into(), "/home/u".into()),
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("OP_SESSION".into(), "o".into()),
            ("PANDRA_SECRET_X".into(), "x".into()),
        ])
    }

    fn keychain(tool: &FakeTool) -> SecurityKeychain {
        SecurityKeychain {
            program: tool.path.clone(),
            timeout: Duration::from_secs(30),
        }
    }

    #[tokio::test]
    async fn reads_through_security_w() {
        let dir = TempDir::new();
        let tool = FakeTool::install(
            dir.path(),
            "security",
            &ToolScenario::new([ToolAnswer::ok(READ_ARGS, "bee\n")]),
        );
        let kc = keychain(&tool);
        let cancel = CancelToken::new();
        let value = kc.read("pandra", "tok", &env(), &cancel).await.unwrap();
        assert_eq!(value.expose(), "bee");
        let call = &tool.calls()[0];
        let program = tool.path.display().to_string();
        assert_eq!(
            call.argv,
            [
                program.as_str(),
                "find-generic-password",
                "-s",
                "pandra",
                "-a",
                "tok",
                "-w"
            ]
        );
        assert_eq!(call.env.keys().collect::<Vec<_>>(), ["HOME", "PATH"]);

        tool.set_scenario(&ToolScenario::new([ToolAnswer::fail(
            READ_ARGS, NOT_FOUND, 44,
        )]));
        let error = kc.read("pandra", "tok", &env(), &cancel).await.unwrap_err();
        assert!(
            matches!(&error, SecretError::Missing { kind: StoreKind::Keychain, reference } if reference == "pandra/tok"),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn holds_asks_security_without_reading_the_value() {
        let dir = TempDir::new();
        let tool = FakeTool::install(
            dir.path(),
            "security",
            &ToolScenario::new([ToolAnswer::ok(READ_ARGS, "keychain: \"login\"\n")]),
        );
        let kc = keychain(&tool);
        let cancel = CancelToken::new();
        assert!(kc.holds("pandra", "tok", &env(), &cancel).await.unwrap());
        let program = tool.path.display().to_string();
        assert_eq!(
            tool.calls()[0].argv,
            [
                program.as_str(),
                "find-generic-password",
                "-s",
                "pandra",
                "-a",
                "tok"
            ]
        );

        tool.set_scenario(&ToolScenario::new([ToolAnswer::fail(
            READ_ARGS, NOT_FOUND, 44,
        )]));
        assert!(!kc.holds("pandra", "tok", &env(), &cancel).await.unwrap());

        tool.set_scenario(&ToolScenario::new([ToolAnswer::fail(
            READ_ARGS,
            "security: denied\n",
            51,
        )]));
        let error = kc
            .holds("pandra", "tok", &env(), &cancel)
            .await
            .unwrap_err();
        assert!(
            matches!(
                &error,
                SecretError::Unreadable {
                    problem: Unreadable::Tool { .. },
                    ..
                }
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn deletes_through_security_and_takes_44_as_absent() {
        const DELETE_ARGS: &[&str] = &["delete-generic-password", "-s", "pandra", "-a", "tok"];
        let dir = TempDir::new();
        let tool = FakeTool::install(
            dir.path(),
            "security",
            &ToolScenario::new([ToolAnswer::ok(DELETE_ARGS, "keychain: \"login\"\n")]),
        );
        let kc = keychain(&tool);
        let cancel = CancelToken::new();
        assert!(kc.delete("pandra", "tok", &env(), &cancel).await.unwrap());
        let program = tool.path.display().to_string();
        assert_eq!(
            tool.calls()[0].argv,
            [
                program.as_str(),
                "delete-generic-password",
                "-s",
                "pandra",
                "-a",
                "tok"
            ]
        );

        tool.set_scenario(&ToolScenario::new([ToolAnswer::fail(
            DELETE_ARGS,
            NOT_FOUND,
            44,
        )]));
        assert!(!kc.delete("pandra", "tok", &env(), &cancel).await.unwrap());

        tool.set_scenario(&ToolScenario::new([ToolAnswer::fail(
            DELETE_ARGS,
            "security: denied\n",
            51,
        )]));
        let error = kc
            .delete("pandra", "tok", &env(), &cancel)
            .await
            .unwrap_err();
        assert!(
            matches!(
                &error,
                SecretError::Unreadable {
                    problem: Unreadable::Tool { program: "security", stderr },
                    ..
                } if stderr == "security: denied\n"
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn writes_through_security_i_on_stdin() {
        let dir = TempDir::new();
        let tool = FakeTool::install(
            dir.path(),
            "security",
            &ToolScenario::new([ToolAnswer::ok(&["-i"], "")]),
        );
        let kc = keychain(&tool);
        let cancel = CancelToken::new();
        let value = SecretValue::new("bee".into());
        kc.write(
            "svc a",
            "q\"uo\\te",
            &value,
            WriteMode::Create,
            &env(),
            &cancel,
        )
        .await
        .unwrap();
        let call = &tool.calls()[0];
        assert_eq!(
            call.argv,
            [tool.path.display().to_string(), "-i".to_owned()]
        );
        assert_eq!(
            call.stdin,
            "add-generic-password -s \"svc a\" -a \"q\\\"uo\\\\te\" -X 626565\n"
        );

        tool.set_scenario(&ToolScenario::new([ToolAnswer::fail(&["-i"], EXISTS, 45)]));
        let error = kc
            .write("pandra", "tok", &value, WriteMode::Create, &env(), &cancel)
            .await
            .unwrap_err();
        assert!(
            matches!(&error, SecretError::Exists { kind: StoreKind::Keychain, reference } if reference == "pandra/tok"),
            "{error:?}"
        );

        tool.set_scenario(&ToolScenario::new([ToolAnswer::ok(&["-i"], "")]));
        kc.write("pandra", "tok", &value, WriteMode::Replace, &env(), &cancel)
            .await
            .unwrap();
        assert_eq!(
            tool.calls()[2].stdin,
            "add-generic-password -U -s \"pandra\" -a \"tok\" -X 626565\n"
        );
    }

    #[tokio::test]
    async fn a_command_longer_than_security_reads_is_refused() {
        let dir = TempDir::new();
        let tool = FakeTool::install(
            dir.path(),
            "security",
            &ToolScenario::new([ToolAnswer::ok(&["-i"], "")]),
        );
        let kc = keychain(&tool);
        let cancel = CancelToken::new();
        let value = SecretValue::new("v".repeat(2028));
        // With service "s" and account "a" the command is 4095 bytes, the most security reads.
        kc.write("s", "a", &value, WriteMode::Create, &env(), &cancel)
            .await
            .unwrap();
        assert_eq!(tool.calls()[0].stdin.len(), 4095);
        // One byte more in the account makes it 4096.
        let error = kc
            .write("s", "ab", &value, WriteMode::Create, &env(), &cancel)
            .await
            .unwrap_err();
        assert!(
            matches!(
                error,
                SecretError::InvalidReference {
                    kind: StoreKind::Keychain,
                    ..
                }
            ),
            "{error:?}"
        );
        assert_eq!(tool.calls().len(), 1, "security ran for the long command");
    }

    #[tokio::test]
    async fn names_with_control_characters_are_refused() {
        let dir = TempDir::new();
        let tool = FakeTool::install(
            dir.path(),
            "security",
            &ToolScenario::new([ToolAnswer::ok(&[], "")]),
        );
        let kc = keychain(&tool);
        let cancel = CancelToken::new();
        let value = SecretValue::new("bee".into());
        for (service, account) in [("a\nb", "tok"), ("pandra", "t\x7f")] {
            let error = kc
                .write(service, account, &value, WriteMode::Create, &env(), &cancel)
                .await
                .unwrap_err();
            assert!(
                matches!(
                    error,
                    SecretError::InvalidReference {
                        kind: StoreKind::Keychain,
                        ..
                    }
                ),
                "{service:?}/{account:?}: {error:?}"
            );
            let error = kc
                .read(service, account, &env(), &cancel)
                .await
                .unwrap_err();
            assert!(
                matches!(error, SecretError::InvalidReference { .. }),
                "{error:?}"
            );
        }
        assert!(tool.calls().is_empty(), "security was run");
    }

    #[tokio::test]
    async fn availability_and_failures() {
        let dir = TempDir::new();
        let tool = FakeTool::install(
            dir.path(),
            "security",
            &ToolScenario::new([ToolAnswer::fail(READ_ARGS, "security: boom\n", 1)]),
        );
        let kc = keychain(&tool);
        assert!(kc.is_available(&env()).await);
        assert!(tool.calls().is_empty(), "the check ran security");

        let absent = SecurityKeychain {
            program: dir.path().join("absent"),
            timeout: Duration::from_secs(30),
        };
        assert!(!absent.is_available(&env()).await);
        let cancel = CancelToken::new();
        let error = absent
            .read("pandra", "tok", &env(), &cancel)
            .await
            .unwrap_err();
        let expected = format!("{} is missing", dir.path().join("absent").display());
        assert!(
            matches!(
                &error,
                SecretError::StoreUnavailable { kind: StoreKind::Keychain, state: StoreState::Unavailable { reason } }
                    if *reason == expected
            ),
            "{error:?}"
        );

        let error = kc.read("pandra", "tok", &env(), &cancel).await.unwrap_err();
        assert!(
            matches!(
                &error,
                SecretError::Unreadable {
                    problem: Unreadable::Tool { program: "security", stderr },
                    ..
                } if stderr == "security: boom\n"
            ),
            "{error:?}"
        );
    }
}
