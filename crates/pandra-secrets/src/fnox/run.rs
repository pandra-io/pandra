//! One isolated fnox invocation: its own call directory under `<data>/tmp/` holding a
//! configuration of one provider and one secret and an empty `FNOX_CONFIG_DIR`, an allowlisted
//! environment, no input, and a bounded time. The directory is removed when the child has exited.

use std::ffi::OsString;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pandra_fs::{CancelToken, EnvVars, random_bytes, to_hex, write_atomic};

use crate::error::{SecretError, Unreadable};
use crate::fnox::pin::{FNOX_VERSION, MIN_FNOX_VERSION, parse_version};
use crate::fnox::{FnoxStore, fnox_tool_name, report_message};
use crate::host::child_env;
use crate::process::{ChildFailure, ChildSpec, Finished, run_child};
use crate::source::{StoreKind, StoreState};

/// The variable that keeps `bw` from asking anything.
const BW_NOINTERACTION: &str = "BW_NOINTERACTION";
/// The configuration file in a call directory. Neither it nor the directory is named after the
/// tool, because fnox repeats the path in its errors, which the user reads.
pub(crate) const FNOX_CONFIG_FILE: &str = "store.toml";
/// The empty directory `FNOX_CONFIG_DIR` names, so fnox reads no user configuration.
pub(crate) const FNOX_CONFIG_DIR: &str = "config";
/// The one secret of each configuration.
pub(crate) const FNOX_SECRET_KEY: &str = "PANDRA_VALUE";

/// The error for a store whose tool cannot be used, with the reason shown to the user.
pub(crate) fn unavailable(store: FnoxStore, reason: String) -> SecretError {
    SecretError::StoreUnavailable {
        kind: store.kind(),
        state: StoreState::Unavailable { reason },
    }
}

/// Runs the fnox binary.
#[derive(Debug)]
pub(crate) struct FnoxRunner {
    /// The binary: the pinned download, or `[fnox] path`.
    pub(crate) program: PathBuf,
    /// `<data>/tmp/`, where call directories are made.
    pub(crate) tmp_dir: PathBuf,
    /// How long one invocation may take.
    pub(crate) timeout: Duration,
}

/// One invocation.
#[derive(Debug)]
pub(crate) struct FnoxCall<'a> {
    /// The store, for the environment allowlist and errors.
    pub(crate) kind: FnoxStore,
    /// The source's reference, for errors.
    pub(crate) reference: &'a str,
    /// The contents of the configuration file.
    pub(crate) config: &'a str,
}

impl FnoxRunner {
    /// One invocation in its own `<data>/tmp/call-<16 hex>/` directory, removed when the
    /// child has exited, so parallel invocations never share a configuration file.
    pub(crate) async fn run(
        &self,
        call: FnoxCall<'_>,
        env: &EnvVars,
        cancel: &CancelToken,
    ) -> Result<Finished, SecretError> {
        let tool = fnox_tool_name(call.kind);
        let call_dir = CallDir::create(&self.tmp_dir, call.config).map_err(|error| {
            unavailable(call.kind, format!("{tool} could not be prepared: {error}"))
        })?;
        let mut child_vars = child_env(env, call.kind.kind());
        if call.kind == FnoxStore::Bitwarden {
            // With a session that no longer works, `bw` would ask for the master password on the
            // closed standard input and print an empty value; this makes it say the vault is
            // locked instead.
            child_vars.retain(|(name, _)| name != BW_NOINTERACTION);
            child_vars.push((BW_NOINTERACTION.into(), "true".into()));
        }
        child_vars.push((
            "FNOX_CONFIG_DIR".into(),
            call_dir.path.join(FNOX_CONFIG_DIR).into_os_string(),
        ));
        let args: Vec<OsString> = vec![
            "-c".into(),
            call_dir.path.join(FNOX_CONFIG_FILE).into_os_string(),
            "--non-interactive".into(),
            "--no-daemon".into(),
            "get".into(),
            FNOX_SECRET_KEY.into(),
        ];
        let spec = ChildSpec {
            program: &self.program,
            args: &args,
            env: child_vars,
            cwd: Some(&call_dir.path),
            stdin: None,
            timeout: self.timeout,
        };
        let unreadable = |problem| SecretError::Unreadable {
            kind: call.kind.kind(),
            reference: call.reference.to_owned(),
            problem,
        };
        // `call_dir` is dropped when this returns, on every path.
        match run_child(spec, cancel).await {
            Ok(finished) => Ok(finished),
            Err(ChildFailure::Spawn(error)) => Err(unavailable(
                call.kind,
                format!("{tool} could not start: {error}"),
            )),
            Err(ChildFailure::Io(error)) => Err(unreadable(Unreadable::Io(error))),
            Err(ChildFailure::Timeout { limit, stderr_tail }) => {
                Err(unreadable(Unreadable::Timeout {
                    limit,
                    stderr: report_message(&String::from_utf8_lossy(&stderr_tail)),
                }))
            }
            Err(ChildFailure::Cancelled) => Err(SecretError::Cancelled),
        }
    }

    /// For `[fnox] path`: `fnox --version` must be at least [`MIN_FNOX_VERSION`]. The one
    /// message that names fnox, since only a user who set that path knows the word.
    pub(crate) async fn check_version(
        &self,
        kind: FnoxStore,
        env: &EnvVars,
        cancel: &CancelToken,
    ) -> Result<(), SecretError> {
        let args = [OsString::from("--version")];
        let spec = ChildSpec {
            program: &self.program,
            args: &args,
            env: child_env(env, StoreKind::Keychain),
            cwd: None,
            stdin: None,
            timeout: self.timeout,
        };
        let finished = match run_child(spec, cancel).await {
            Ok(finished) => finished,
            Err(ChildFailure::Cancelled) => return Err(SecretError::Cancelled),
            Err(ChildFailure::Spawn(error) | ChildFailure::Io(error)) => {
                return Err(unavailable(
                    kind,
                    format!(
                        "the fnox binary at {} could not start ([fnox] path): {error}",
                        self.program.display()
                    ),
                ));
            }
            Err(ChildFailure::Timeout { limit, .. }) => {
                return Err(unavailable(
                    kind,
                    format!(
                        "the fnox binary at {} did not answer --version in {} seconds ([fnox] path)",
                        self.program.display(),
                        limit.as_secs_f64()
                    ),
                ));
            }
        };
        let found = parse_version(&finished.stdout).filter(|_| finished.status == Some(0));
        if found.is_some_and(|version| version >= MIN_FNOX_VERSION) {
            return Ok(());
        }
        let found = found.map_or_else(
            || "unknown".to_owned(),
            |(major, minor, patch)| format!("{major}.{minor}.{patch}"),
        );
        Err(unavailable(
            kind,
            format!(
                "the fnox binary at {} is version {found}, older than {FNOX_VERSION}, the minimum ([fnox] path)",
                self.program.display()
            ),
        ))
    }
}

/// The directory of one invocation; `Drop` removes it, so a timed-out or cancelled call cleans up
/// too.
#[derive(Debug)]
struct CallDir {
    /// `<data>/tmp/call-<16 hex>/`.
    path: PathBuf,
}

impl CallDir {
    /// Creates the directory (0700) with its empty `config/` (0700) and the configuration file (0600).
    fn create(tmp_dir: &Path, config: &str) -> io::Result<CallDir> {
        pandra_fs::create_private_dirs(tmp_dir)?;
        let name = format!(
            "call-{}",
            to_hex(&random_bytes::<8>().map_err(io::Error::other)?)
        );
        let path = tmp_dir.join(name);
        // Not recursive: a name that exists already is an error, never a directory to share.
        DirBuilder::new().mode(0o700).create(&path)?;
        let call_dir = CallDir { path };
        DirBuilder::new()
            .mode(0o700)
            .create(call_dir.path.join(FNOX_CONFIG_DIR))?;
        write_atomic(
            &call_dir.path.join(FNOX_CONFIG_FILE),
            config.as_bytes(),
            0o600,
        )
        .map_err(io::Error::other)?;
        Ok(call_dir)
    }
}

impl Drop for CallDir {
    fn drop(&mut self) {
        // Nothing secret is in it; a directory that cannot be removed is only left behind.
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use pandra_test_support::{FakeTool, TempDir, ToolAnswer, ToolScenario};

    use super::*;

    const CONFIG: &str = "[providers.store]\ntype = \"1password\"\n";

    fn runner(program: PathBuf, dir: &TempDir) -> FnoxRunner {
        FnoxRunner {
            program,
            tmp_dir: dir.path().join("data/tmp"),
            timeout: Duration::from_secs(30),
        }
    }

    fn get_call() -> FnoxCall<'static> {
        FnoxCall {
            kind: FnoxStore::OnePassword,
            reference: "op://Private/GitHub/token",
            config: CONFIG,
        }
    }

    fn call_dir_of(config_path: &str, tmp_dir: &Path) -> PathBuf {
        let call_dir = Path::new(config_path).parent().unwrap().to_path_buf();
        assert_eq!(call_dir.parent(), Some(tmp_dir));
        let name = call_dir.file_name().unwrap().to_str().unwrap();
        let hex = name.strip_prefix("call-").unwrap();
        assert!(
            hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
            "{name}"
        );
        call_dir
    }

    #[tokio::test]
    async fn bw_never_asks_for_the_master_password() {
        let dir = TempDir::new();
        let tool = FakeTool::install(
            dir.path(),
            "fnox",
            &ToolScenario::new([ToolAnswer::ok(&["get", "PANDRA_VALUE"], "v\n")]),
        );
        let fnox = runner(tool.path.clone(), &dir);
        let env = EnvVars::from_vars([
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("BW_SESSION".into(), "s".into()),
            ("BW_NOINTERACTION".into(), "false".into()),
        ]);
        let cancel = CancelToken::new();
        for kind in [FnoxStore::Bitwarden, FnoxStore::OnePassword] {
            fnox.run(FnoxCall { kind, ..get_call() }, &env, &cancel)
                .await
                .unwrap();
        }
        let calls = tool.calls();
        // With a session that no longer works, `bw` would ask for the master password on a
        // closed standard input and print an empty value.
        assert_eq!(
            calls[0].env.get("BW_NOINTERACTION").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            calls[0]
                .env
                .keys()
                .filter(|name| *name == "BW_NOINTERACTION")
                .count(),
            1
        );
        assert_eq!(calls[1].env.get("BW_NOINTERACTION"), None);
    }

    #[tokio::test]
    async fn run_isolates_fnox() {
        let dir = TempDir::new();
        let tool = FakeTool::install(
            dir.path(),
            "fnox",
            &ToolScenario::new([ToolAnswer::ok(&["get", "PANDRA_VALUE"], "v\n")]),
        );
        let fnox = runner(tool.path.clone(), &dir);
        let env = EnvVars::from_vars([
            ("HOME".into(), "/home/u".into()),
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("FNOX_PROFILE".into(), "x".into()),
            ("FNOX_CONFIG_DIR".into(), "/elsewhere".into()),
            ("OP_ACCOUNT".into(), "a".into()),
            ("PANDRA_SECRET_Z".into(), "z".into()),
        ]);
        let cancel = CancelToken::new();
        let output = fnox.run(get_call(), &env, &cancel).await.unwrap();
        assert_eq!(output.status, Some(0));
        assert_eq!(output.stdout, b"v\n");

        let calls = tool.calls();
        let call = &calls[0];
        let config_path = &call.argv[2];
        let call_dir = call_dir_of(config_path, &fnox.tmp_dir);
        assert_eq!(
            call.argv,
            [
                tool.path.display().to_string().as_str(),
                "-c",
                call_dir.join("store.toml").to_str().unwrap(),
                "--non-interactive",
                "--no-daemon",
                "get",
                "PANDRA_VALUE",
            ]
        );
        assert_eq!(call.config.as_deref(), Some(CONFIG));
        let config_dir = call_dir.join("config").display().to_string();
        assert_eq!(
            call.env
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect::<Vec<_>>(),
            [
                ("FNOX_CONFIG_DIR", config_dir.as_str()),
                ("HOME", "/home/u"),
                ("OP_ACCOUNT", "a"),
                ("PATH", "/usr/bin:/bin"),
            ]
        );
        assert_eq!(call.cwd, call_dir);
        assert!(!call_dir.exists(), "the call directory was left behind");
        assert_eq!(
            fs::metadata(&fnox.tmp_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );

        fnox.run(get_call(), &env, &cancel).await.unwrap();
        let second = &tool.calls()[1].argv[2];
        assert_ne!(second, config_path, "two calls shared a call directory");
        assert!(!Path::new(second).parent().unwrap().exists());
    }

    #[tokio::test]
    async fn call_directories_are_private() {
        let dir = TempDir::new();
        // The modes are read while the call runs, by a script standing in for fnox, since the
        // directory is gone once the call returns.
        let script = dir.path().join("fnox");
        fs::write(
            &script,
            "#!/bin/sh\nls -ld . config store.toml | cut -c1-10 > \"$0.mode\"\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let fnox = runner(script.clone(), &dir);
        let env = EnvVars::from_vars([("PATH".into(), "/usr/bin:/bin".into())]);
        fnox.run(get_call(), &env, &CancelToken::new())
            .await
            .unwrap();
        let modes = fs::read_to_string(dir.path().join("fnox.mode")).unwrap();
        assert_eq!(modes, "drwx------\ndrwx------\n-rw-------\n");
    }

    #[tokio::test]
    async fn a_failed_spawn_names_the_store_not_the_tool() {
        let dir = TempDir::new();
        let fnox = runner(dir.path().join("absent"), &dir);
        let Err(error) = fnox
            .run(get_call(), &EnvVars::from_vars([]), &CancelToken::new())
            .await
        else {
            panic!("a missing program started");
        };
        assert!(
            matches!(
                &error,
                SecretError::StoreUnavailable { kind: StoreKind::OnePassword, state: StoreState::Unavailable { reason } }
                    if !reason.contains("fnox")
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn check_version_enforces_the_floor() {
        let dir = TempDir::new();
        let tool = FakeTool::install(
            dir.path(),
            "fnox",
            &ToolScenario::new([ToolAnswer::ok(&["--version"], "fnox 1.47.0\n")]),
        );
        let fnox = runner(tool.path.clone(), &dir);
        let env = EnvVars::from_vars([("PATH".into(), "/usr/bin:/bin".into())]);
        let cancel = CancelToken::new();
        let error = fnox
            .check_version(FnoxStore::Bitwarden, &env, &cancel)
            .await
            .unwrap_err();
        assert!(
            matches!(
                &error,
                SecretError::StoreUnavailable { kind: StoreKind::Bitwarden, state: StoreState::Unavailable { reason } }
                    if reason.contains("1.47.0") && reason.contains("1.48.0")
            ),
            "{error:?}"
        );
        tool.set_scenario(&ToolScenario::new([ToolAnswer::ok(
            &["--version"],
            "fnox 1.48.0\n",
        )]));
        fnox.check_version(FnoxStore::Bitwarden, &env, &cancel)
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "runs the pinned fnox binary with its plain provider; needs the download"]
    async fn real_fnox_prints_value_and_newline() {
        use pandra_fs::{Dirs, NetworkMode};

        use crate::fnox::install::FnoxInstall;

        let dir = TempDir::new();
        let mut vars: Vec<(OsString, OsString)> = std::env::vars_os()
            .filter(|(name, _)| {
                name.to_str().is_some_and(|name| {
                    name.contains("PROXY") || name.contains("proxy") || name.starts_with("SSL_CERT")
                })
            })
            .collect();
        vars.push(("HOME".into(), dir.path().as_os_str().to_owned()));
        vars.push(("PATH".into(), "/usr/bin:/bin".into()));
        let env = EnvVars::from_vars(vars);
        let dirs = Dirs::from_env(&env).unwrap();
        let cancel = CancelToken::new();
        let program = FnoxInstall {
            dirs: &dirs,
            env: &env,
            network: NetworkMode::Online,
            cancel: &cancel,
        }
        .ensure(FnoxStore::OnePassword)
        .await
        .unwrap();
        let fnox = FnoxRunner {
            program,
            tmp_dir: dirs.data_dir().join("tmp"),
            timeout: Duration::from_secs(30),
        };
        let config = "[providers.store]\ntype = \"plain\"\n\n[secrets]\nPANDRA_VALUE = { provider = \"store\", value = \"bee\" }\n";
        let output = fnox
            .run(
                FnoxCall {
                    config,
                    ..get_call()
                },
                &env,
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(output.status, Some(0), "{}", output.stderr_text());
        assert_eq!(output.stdout, b"bee\n");
    }
}
