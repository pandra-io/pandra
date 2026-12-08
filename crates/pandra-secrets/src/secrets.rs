//! `Secrets`: one place that resolves any source, checks whether the keychain can be reached, and
//! writes the keychain.

use std::path::PathBuf;
use std::time::Duration;

use pandra_fs::{CancelToken, Dirs, EnvVars, NetworkMode};

use crate::command::read_command;
use crate::error::SecretError;
use crate::fnox::FnoxStore;
use crate::fnox::install::FnoxInstall;
use crate::fnox::run::FnoxRunner;
use crate::fnox::stores::{check_prerequisites, read_fnox_store};
use crate::host::{read_env, read_file};
use crate::keychain::macos::SecurityKeychain;
use crate::keychain::{KEYCHAIN_SERVICE, Keychain};
use crate::source::{StoreKind, StoreState, ValueSource, WriteMode};
use crate::value::SecretValue;

/// How long any store's child may run; no test waits for it.
pub(crate) const TOOL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `has_keychain` waits for the Secret Service's connection.
pub(crate) const KEYCHAIN_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// What [`Secrets`] needs from the invocation's context.
#[derive(Debug)]
pub struct SecretsParts {
    /// The context's environment snapshot.
    pub env: EnvVars,
    /// Pandra's directories: the pinned tool and its call directories live under the data
    /// directory.
    pub dirs: Dirs,
    /// Whether the pinned tool may be downloaded; the TLS policy is built only for that download.
    pub network: NetworkMode,
    /// `[fnox] path`; `None` uses the pinned download.
    pub fnox_path: Option<PathBuf>,
    /// The configuration file's directory, where `command` sources run.
    pub command_dir: PathBuf,
    /// Stops every read and write.
    pub cancel: CancelToken,
    /// Which keychain reads, writes, and checks reach.
    pub keychain: KeychainAccess,
}

/// The tool that reads 1Password, Bitwarden, and AWS Secrets Manager, ready for a later read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FnoxTool {
    /// `[fnox] path`, whose version was checked.
    Configured(PathBuf),
    /// The pinned binary, which was on disk already.
    Present(PathBuf),
    /// The pinned binary, downloaded and verified now.
    Downloaded(PathBuf),
}

/// Makes the tool that reads stores of `kind` ready without reading anything, as the first read
/// would: `[fnox] path` after its version check, else the pinned binary, downloaded and verified
/// against its built-in digest when it is missing. `None` when Pandra reads `kind` without the
/// tool.
///
/// # Errors
///
/// [`SecretError::Offline`] when the binary is missing and network access is off, and
/// [`SecretError::StoreUnavailable`] when it cannot be downloaded or `[fnox] path` is not usable.
pub async fn ensure_fnox(
    parts: &SecretsParts,
    kind: StoreKind,
) -> Result<Option<FnoxTool>, SecretError> {
    let Some(store) = FnoxStore::of(kind) else {
        return Ok(None);
    };
    fnox_tool(parts, store).await.map(Some)
}

/// The tool for `store`, as [`ensure_fnox`] and a read's runner make it ready.
async fn fnox_tool(parts: &SecretsParts, store: FnoxStore) -> Result<FnoxTool, SecretError> {
    if let Some(path) = &parts.fnox_path {
        fnox_runner(parts, path.clone())
            .check_version(store, &parts.env, &parts.cancel)
            .await?;
        return Ok(FnoxTool::Configured(path.clone()));
    }
    let install = FnoxInstall {
        dirs: &parts.dirs,
        env: &parts.env,
        network: parts.network,
        cancel: &parts.cancel,
    };
    let present = install.binary().is_file();
    let path = install.ensure(store).await?;
    Ok(if present {
        FnoxTool::Present(path)
    } else {
        FnoxTool::Downloaded(path)
    })
}

/// The runner of `program`, with the data directory's `tmp` for its files.
fn fnox_runner(parts: &SecretsParts, program: PathBuf) -> FnoxRunner {
    FnoxRunner {
        program,
        tmp_dir: parts.dirs.data_dir().join("tmp"),
        timeout: TOOL_TIMEOUT,
    }
}

impl FnoxTool {
    fn into_path(self) -> PathBuf {
        match self {
            FnoxTool::Configured(path) | FnoxTool::Present(path) | FnoxTool::Downloaded(path) => {
                path
            }
        }
    }
}

/// Which keychain [`Secrets`] reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeychainAccess {
    /// This machine's: `security` on macOS, the Secret Service on Linux.
    Host,
    /// A program that answers as macOS's `security` does, on every platform: a fake in tests.
    Program(PathBuf),
    /// None: the keychain is unavailable, as on a Linux machine without a Secret Service. Tests
    /// use it so that they never reach the keychain of the machine running them.
    Unavailable,
}

/// The keychain one call goes to.
enum Backend {
    #[cfg(target_os = "linux")]
    Host(Keychain),
    Program(SecurityKeychain),
}

/// The error of every keychain call when [`KeychainAccess::Unavailable`] is chosen.
fn unavailable() -> SecretError {
    SecretError::StoreUnavailable {
        kind: StoreKind::Keychain,
        state: StoreState::Unavailable {
            reason: "no keychain is available".to_owned(),
        },
    }
}

/// Resolves secret values from their sources and writes the keychain. Holds no value.
#[derive(Debug)]
pub struct Secrets {
    parts: SecretsParts,
    /// The fnox runner, made on the first read of a fnox store.
    runner: tokio::sync::OnceCell<FnoxRunner>,
    /// Keychain reads take turns, as fnox reads them, because parallel keychain access opens
    /// overlapping dialogs.
    keychain_turn: tokio::sync::Mutex<()>,
}

impl Secrets {
    /// Holds the parts; nothing is read, run, or downloaded until a source is resolved.
    pub fn new(parts: SecretsParts) -> Secrets {
        Secrets {
            parts,
            runner: tokio::sync::OnceCell::new(),
            keychain_turn: tokio::sync::Mutex::new(()),
        }
    }

    /// Resolves one source's value.
    ///
    /// # Errors
    ///
    /// The [`SecretError`] the source's store gives: missing, unreadable, the store unavailable,
    /// an invalid reference, offline when the pinned tool must be downloaded, or cancelled.
    pub async fn resolve(&self, source: &ValueSource) -> Result<SecretValue, SecretError> {
        let SecretsParts {
            env,
            command_dir,
            cancel,
            ..
        } = &self.parts;
        match source {
            ValueSource::Env { var } => read_env(env, var),
            // The user's own file, read whole on the runtime's thread: a FIFO at that path waits
            // for its writer, as reading it with any other tool would.
            ValueSource::File { path } => read_file(path),
            ValueSource::Command { command } => {
                read_command(command, env, command_dir, TOOL_TIMEOUT, cancel).await
            }
            ValueSource::Keychain { service, account } => {
                let _turn = self.keychain_turn.lock().await;
                match self.backend(TOOL_TIMEOUT).ok_or_else(unavailable)? {
                    #[cfg(target_os = "linux")]
                    Backend::Host(keychain) => keychain.read(service, account, env, cancel).await,
                    Backend::Program(keychain) => {
                        keychain.read(service, account, env, cancel).await
                    }
                }
            }
            ValueSource::OnePassword { .. } => self.read_fnox(FnoxStore::OnePassword, source).await,
            ValueSource::Bitwarden { .. } => self.read_fnox(FnoxStore::Bitwarden, source).await,
            ValueSource::AwsSecretsManager { .. } => self.read_fnox(FnoxStore::Aws, source).await,
        }
    }

    /// Resolves every source concurrently, returning the results in the order of `sources`; one
    /// failure does not stop the others.
    pub async fn resolve_all(
        &self,
        sources: &[&ValueSource],
    ) -> Vec<Result<SecretValue, SecretError>> {
        futures_util::future::join_all(sources.iter().map(|source| self.resolve(source))).await
    }

    /// Whether this machine's keychain can be reached, never prompting: on macOS whether
    /// `security` exists, on Linux whether the Secret Service answers within a few seconds.
    pub async fn has_keychain(&self) -> bool {
        let env = &self.parts.env;
        match self.backend(KEYCHAIN_CHECK_TIMEOUT) {
            #[cfg(target_os = "linux")]
            Some(Backend::Host(keychain)) => keychain.is_available(env).await,
            Some(Backend::Program(keychain)) => keychain.is_available(env).await,
            None => false,
        }
    }

    /// Writes `value` to the keychain item of `service` and `account`.
    ///
    /// # Errors
    ///
    /// [`SecretError::Exists`] when `mode` is `Create` and the item exists, an invalid reference
    /// for names with control characters, the keychain unavailable or locked, or a failure of
    /// the keychain's tool.
    pub async fn write_keychain(
        &self,
        service: &str,
        account: &str,
        value: &SecretValue,
        mode: WriteMode,
    ) -> Result<(), SecretError> {
        let SecretsParts { env, cancel, .. } = &self.parts;
        match self.backend(TOOL_TIMEOUT).ok_or_else(unavailable)? {
            #[cfg(target_os = "linux")]
            Backend::Host(keychain) => {
                keychain
                    .write(service, account, value, mode, env, cancel)
                    .await
            }
            Backend::Program(keychain) => {
                keychain
                    .write(service, account, value, mode, env, cancel)
                    .await
            }
        }
    }

    /// Deletes the keychain item of `service` and `account`: `true` when it was deleted, `false`
    /// when the keychain held none. Only an item under [`KEYCHAIN_SERVICE`] is deleted, whatever
    /// the caller read, so that no file makes Pandra delete another program's item.
    ///
    /// # Errors
    ///
    /// An invalid reference for another service or for names with control characters, the
    /// keychain unavailable or locked, or a failure of the keychain's tool.
    pub async fn delete_keychain(&self, service: &str, account: &str) -> Result<bool, SecretError> {
        if service != KEYCHAIN_SERVICE {
            return Err(SecretError::InvalidReference {
                kind: StoreKind::Keychain,
                reference: format!("{service}/{account}"),
                reason: "Pandra deletes only its own keychain items, under service \"pandra\"",
            });
        }
        let SecretsParts { env, cancel, .. } = &self.parts;
        match self.backend(TOOL_TIMEOUT).ok_or_else(unavailable)? {
            #[cfg(target_os = "linux")]
            Backend::Host(keychain) => keychain.delete(service, account, env, cancel).await,
            Backend::Program(keychain) => keychain.delete(service, account, env, cancel).await,
        }
    }

    /// Whether the keychain holds an item of `service` and `account`, found without reading its
    /// value, so that a held item in a locked collection, or whose value Pandra could not read,
    /// counts as held.
    ///
    /// # Errors
    ///
    /// An invalid reference for names with control characters, the keychain unavailable, or a
    /// failure of the keychain's tool.
    pub async fn keychain_holds(&self, service: &str, account: &str) -> Result<bool, SecretError> {
        let SecretsParts { env, cancel, .. } = &self.parts;
        match self.backend(TOOL_TIMEOUT).ok_or_else(unavailable)? {
            #[cfg(target_os = "linux")]
            Backend::Host(keychain) => keychain.holds(service, account, env, cancel).await,
            Backend::Program(keychain) => keychain.holds(service, account, env, cancel).await,
        }
    }

    /// Whether the keychain could take a value now, checked before one is asked for: on Linux, a
    /// default collection that is not locked.
    ///
    /// # Errors
    ///
    /// The keychain's state when it could not, and the error of a missing keychain.
    pub async fn check_keychain_writable(&self) -> Result<(), SecretError> {
        let SecretsParts { env, cancel, .. } = &self.parts;
        match self.backend(TOOL_TIMEOUT).ok_or_else(unavailable)? {
            #[cfg(target_os = "linux")]
            Backend::Host(keychain) => keychain.check_writable(env, cancel).await,
            Backend::Program(keychain) => keychain.check_writable(env, cancel).await,
        }
    }

    /// The keychain of [`SecretsParts::keychain`] with `timeout` per call; `None` when none is
    /// available.
    fn backend(&self, timeout: Duration) -> Option<Backend> {
        match &self.parts.keychain {
            #[cfg(target_os = "linux")]
            KeychainAccess::Host => Some(Backend::Host(Keychain::for_host(timeout))),
            #[cfg(target_os = "macos")]
            KeychainAccess::Host => Some(Backend::Program(Keychain::for_host(timeout))),
            KeychainAccess::Program(program) => Some(Backend::Program(SecurityKeychain {
                program: program.clone(),
                timeout,
            })),
            KeychainAccess::Unavailable => None,
        }
    }

    async fn read_fnox(
        &self,
        store: FnoxStore,
        source: &ValueSource,
    ) -> Result<SecretValue, SecretError> {
        // Refuse before acting: the tool is downloaded only for a read that can go ahead.
        check_prerequisites(store, source, &self.parts.env)?;
        let runner = self.runner(store).await?;
        read_fnox_store(runner, store, source, &self.parts.env, &self.parts.cancel).await
    }

    /// The fnox runner, made once: `[fnox] path` after its version check, or the pinned download.
    /// A failure is not kept, so a later read tries again.
    async fn runner(&self, store: FnoxStore) -> Result<&FnoxRunner, SecretError> {
        let parts = &self.parts;
        self.runner
            .get_or_try_init(|| async {
                let program = fnox_tool(parts, store).await?.into_path();
                Ok(fnox_runner(parts, program))
            })
            .await
    }
}
