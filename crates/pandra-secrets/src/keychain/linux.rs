//! The Linux keychain over the D-Bus Secret Service: items with the attributes `service`
//! and `account`, as `secret-tool store service S account A` writes them, in the default
//! collection, on the session bus the snapshot names. A locked item or collection is reported,
//! never unlocked, so nothing prompts.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use pandra_fs::{CancelToken, EnvVars};
use secret_service::{EncryptionType, Error, SecretService};

use crate::error::{SecretError, StripNewline, Unreadable, check_value};
use crate::keychain::check_names;
use crate::source::{StoreKind, StoreState, WriteMode};
use crate::value::SecretValue;

/// The session bus of the snapshot: `DBUS_SESSION_BUS_ADDRESS`, else the conventional socket in
/// `XDG_RUNTIME_DIR`, else none.
pub(crate) fn bus_address(env: &EnvVars) -> Option<String> {
    if let Some(address) = env.get_str("DBUS_SESSION_BUS_ADDRESS") {
        return Some(address.to_owned());
    }
    env.get_str("XDG_RUNTIME_DIR")
        .map(|dir| format!("unix:path={dir}/bus"))
}

/// What a search by attributes found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Lookup {
    /// An unlocked item.
    Found,
    /// Only locked items.
    Locked,
    /// Nothing.
    Missing,
}

/// An unlocked item wins; only locked ones is `Locked`; none is `Missing`.
pub(crate) fn classify_search(unlocked: usize, locked: usize) -> Lookup {
    if unlocked > 0 {
        Lookup::Found
    } else if locked > 0 {
        Lookup::Locked
    } else {
        Lookup::Missing
    }
}

/// How errors name the Secret Service.
const PROGRAM_NAME: &str = "secret-service";

/// How every reason starts that means this session has no keychain at all, so the user reads
/// that first and what to do about it (another source) at the end.
const NO_KEYCHAIN: &str = "there is no keychain here";

/// What a reason that there is no keychain ends with.
const ANOTHER_SOURCE: &str = "register the secret with another source, such as --file or --command";

/// The reason there is no keychain: `why`, then the way out.
fn no_keychain(why: &str) -> SecretError {
    unavailable(format!("{NO_KEYCHAIN}: {why}; {ANOTHER_SOURCE}"))
}

/// Whether `error` says that nothing on the bus provides the Secret Service: no `GNOME Keyring`,
/// `KWallet`, or other provider is installed or running.
fn is_service_missing(error: &Error) -> bool {
    const MISSING: [&str; 2] = [
        "org.freedesktop.DBus.Error.ServiceUnknown",
        "org.freedesktop.DBus.Error.NameHasNoOwner",
    ];
    match error {
        Error::Zbus(zbus::Error::MethodError(name, _, _)) => MISSING.contains(&name.as_str()),
        Error::ZbusFdo(
            zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NameHasNoOwner(_),
        ) => true,
        _ => false,
    }
}

/// Nothing on the session bus provides the Secret Service.
fn service_missing() -> SecretError {
    no_keychain(
        "nothing on the session bus provides the Secret Service, such as GNOME Keyring or KWallet",
    )
}

/// Maps a Secret Service error for the item at `reference` to the store's states: anything about
/// the bus or the provider is `Unavailable`, a prompt is `Locked`, and `Crypto` and
/// `Zvariant` are the Secret Service's failure.
pub(super) fn map_error(error: &Error, reference: &str) -> SecretError {
    if is_service_missing(error) {
        return service_missing();
    }
    match error {
        Error::Locked | Error::Prompt | Error::PromptDisconnected => locked(),
        Error::Unavailable | Error::Zbus(_) | Error::ZbusFdo(_) => unavailable(error.to_string()),
        Error::NoResult => SecretError::Missing {
            kind: StoreKind::Keychain,
            reference: reference.to_owned(),
        },
        // `Error` is non-exhaustive: a later variant is shown as the Secret Service's failure.
        _ => SecretError::Unreadable {
            kind: StoreKind::Keychain,
            reference: reference.to_owned(),
            problem: Unreadable::Tool {
                program: PROGRAM_NAME,
                stderr: error.to_string(),
            },
        },
    }
}

/// The Linux keychain over the Secret Service.
#[derive(Debug)]
pub(crate) struct SecretServiceKeychain {
    /// How long one whole read, write, or check may take.
    pub(crate) timeout: Duration,
}

impl SecretServiceKeychain {
    /// The Secret Service of this session.
    pub(crate) fn for_host(timeout: Duration) -> SecretServiceKeychain {
        SecretServiceKeychain { timeout }
    }

    /// Reads the secret of the unlocked item with `service` and `account`.
    pub(crate) async fn read(
        &self,
        service: &str,
        account: &str,
        env: &EnvVars,
        cancel: &CancelToken,
    ) -> Result<SecretValue, SecretError> {
        check_names(service, account)?;
        let reference = format!("{service}/{account}");
        self.bounded(cancel, async {
            let ss = connect(env).await?;
            let found = ss
                .search_items(attributes(service, account))
                .await
                .map_err(|e| map_error(&e, &reference))?;
            match classify_search(found.unlocked.len(), found.locked.len()) {
                Lookup::Found => {
                    let bytes = found.unlocked[0]
                        .get_secret()
                        .await
                        .map_err(|e| map_error(&e, &reference))?;
                    check_value(bytes, StripNewline::None).map_err(|problem| {
                        SecretError::Unreadable {
                            kind: StoreKind::Keychain,
                            reference: reference.clone(),
                            problem,
                        }
                    })
                }
                Lookup::Locked => Err(locked()),
                Lookup::Missing => Err(SecretError::Missing {
                    kind: StoreKind::Keychain,
                    reference: reference.clone(),
                }),
            }
        })
        .await
    }

    /// Whether an item with `service` and `account` exists, locked or not, found by the search a
    /// write runs, so that no value is read.
    pub(crate) async fn holds(
        &self,
        service: &str,
        account: &str,
        env: &EnvVars,
        cancel: &CancelToken,
    ) -> Result<bool, SecretError> {
        check_names(service, account)?;
        let reference = format!("{service}/{account}");
        self.bounded(cancel, async {
            let ss = connect(env).await?;
            let found = ss
                .search_items(attributes(service, account))
                .await
                .map_err(|e| map_error(&e, &reference))?;
            Ok(classify_search(found.unlocked.len(), found.locked.len()) != Lookup::Missing)
        })
        .await
    }

    /// Deletes every unlocked item with `service` and `account`: `true` when it deleted one,
    /// `false` when there was none. A locked item is never unlocked: it is the keychain's
    /// `Locked` state, also after the unlocked ones beside it are deleted.
    pub(crate) async fn delete(
        &self,
        service: &str,
        account: &str,
        env: &EnvVars,
        cancel: &CancelToken,
    ) -> Result<bool, SecretError> {
        check_names(service, account)?;
        let reference = format!("{service}/{account}");
        self.bounded(cancel, async {
            let ss = connect(env).await?;
            let found = ss
                .search_items(attributes(service, account))
                .await
                .map_err(|e| map_error(&e, &reference))?;
            for item in &found.unlocked {
                item.delete().await.map_err(|e| map_error(&e, &reference))?;
            }
            if !found.locked.is_empty() {
                return Err(locked());
            }
            Ok(!found.unlocked.is_empty())
        })
        .await
    }

    /// Writes `value` to the item with `service` and `account` in the default collection;
    /// `Create` fails on an existing item, `Replace` replaces it.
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
        let reference = format!("{service}/{account}");
        self.bounded(cancel, async {
            let ss = connect(env).await?;
            let found = ss
                .search_items(attributes(service, account))
                .await
                .map_err(|e| map_error(&e, &reference))?;
            match (
                classify_search(found.unlocked.len(), found.locked.len()),
                mode,
            ) {
                (Lookup::Found | Lookup::Locked, WriteMode::Create) => {
                    return Err(SecretError::Exists {
                        kind: StoreKind::Keychain,
                        reference: reference.clone(),
                    });
                }
                (Lookup::Locked, WriteMode::Replace) => return Err(locked()),
                (Lookup::Found, WriteMode::Replace) | (Lookup::Missing, _) => {}
            }
            let collection = unlocked_default(&ss, &reference).await?;
            collection
                .create_item(
                    &reference,
                    attributes(service, account),
                    value.expose().as_bytes(),
                    mode == WriteMode::Replace,
                    "text/plain",
                )
                .await
                .map_err(|e| map_error(&e, &reference))?;
            Ok(())
        })
        .await
    }

    /// Whether a value could be written now: a default collection that is not locked. Run before
    /// a value is asked for, so nobody types a secret that cannot be stored.
    pub(crate) async fn check_writable(
        &self,
        env: &EnvVars,
        cancel: &CancelToken,
    ) -> Result<(), SecretError> {
        self.bounded(cancel, async {
            let ss = connect(env).await?;
            unlocked_default(&ss, "").await.map(drop)
        })
        .await
    }

    /// Whether the Secret Service answers on the snapshot's session bus within the timeout.
    pub(crate) async fn is_available(&self, env: &EnvVars) -> bool {
        tokio::time::timeout(self.timeout, connect(env))
            .await
            .is_ok_and(|connected| connected.is_ok())
    }

    /// Runs `work` within the timeout, stopping it on cancellation.
    async fn bounded<T>(
        &self,
        cancel: &CancelToken,
        work: impl Future<Output = Result<T, SecretError>>,
    ) -> Result<T, SecretError> {
        tokio::select! {
            result = tokio::time::timeout(self.timeout, work) => result.unwrap_or_else(|_| {
                Err(unavailable(format!(
                    "the Secret Service did not answer in {} seconds",
                    self.timeout.as_secs_f64()
                )))
            }),
            () = cancel.cancelled() => Err(SecretError::Cancelled),
        }
    }
}

/// The default collection, where new items go, when it exists and is not locked.
async fn unlocked_default<'s>(
    ss: &'s SecretService<'_>,
    reference: &str,
) -> Result<secret_service::Collection<'s>, SecretError> {
    let collection = ss.get_default_collection().await.map_err(|e| match e {
        Error::NoResult => unavailable(
            "the keychain has no default collection to store the value in; create one with its own app, such as Seahorse for GNOME Keyring".to_owned(),
        ),
        other => map_error(&other, reference),
    })?;
    if collection
        .is_locked()
        .await
        .map_err(|e| map_error(&e, reference))?
    {
        return Err(locked());
    }
    Ok(collection)
}

fn attributes<'a>(service: &'a str, account: &'a str) -> HashMap<&'a str, &'a str> {
    HashMap::from([("service", service), ("account", account)])
}

fn unavailable(reason: String) -> SecretError {
    SecretError::StoreUnavailable {
        kind: StoreKind::Keychain,
        state: StoreState::Unavailable { reason },
    }
}

fn locked() -> SecretError {
    SecretError::StoreUnavailable {
        kind: StoreKind::Keychain,
        state: StoreState::Locked,
    }
}

/// Connects to the Secret Service on the snapshot's session bus. `SecretService::connect` and
/// `zbus::Connection::session` would read the process environment instead.
async fn connect(env: &EnvVars) -> Result<SecretService<'static>, SecretError> {
    let Some(address) = bus_address(env) else {
        return Err(no_keychain(
            "there is no session bus (DBUS_SESSION_BUS_ADDRESS is not set)",
        ));
    };
    let unreachable = |error: &dyn std::fmt::Display| {
        no_keychain(&format!(
            "the session bus at {address} cannot be reached ({error})"
        ))
    };
    let conn = zbus::connection::Builder::address(address.as_str())
        .map_err(|e| unreachable(&e))?
        .build()
        .await
        .map_err(|e| unreachable(&e))?;
    // Any failure to open a session is about the store, not an item.
    SecretService::connect_with_existing(EncryptionType::Dh, conn)
        .await
        .map_err(|e| {
            if is_service_missing(&e) {
                service_missing()
            } else {
                unavailable(e.to_string())
            }
        })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    fn env(vars: &[(&str, &str)]) -> EnvVars {
        EnvVars::from_vars(
            vars.iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value))),
        )
    }

    #[test]
    fn bus_address_rows() {
        let both = env(&[
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
            ("XDG_RUNTIME_DIR", "/run/user/2000"),
        ]);
        assert_eq!(
            bus_address(&both).as_deref(),
            Some("unix:path=/run/user/1000/bus")
        );
        let runtime = env(&[("XDG_RUNTIME_DIR", "/run/user/1000")]);
        assert_eq!(
            bus_address(&runtime).as_deref(),
            Some("unix:path=/run/user/1000/bus")
        );
        assert_eq!(bus_address(&env(&[])), None);
    }

    #[test]
    fn classify_search_rows() {
        for (unlocked, locked, expected) in [
            (1, 0, Lookup::Found),
            (0, 2, Lookup::Locked),
            (1, 1, Lookup::Found),
            (0, 0, Lookup::Missing),
        ] {
            assert_eq!(
                classify_search(unlocked, locked),
                expected,
                "({unlocked}, {locked})"
            );
        }
    }

    #[tokio::test]
    async fn without_a_bus_there_is_no_keychain() {
        let Err(error) = connect(&env(&[])).await else {
            panic!("connected without a bus");
        };
        assert!(
            matches!(&error, SecretError::StoreUnavailable { state: StoreState::Unavailable { reason }, .. }
                if reason.starts_with(NO_KEYCHAIN) && reason.contains("DBUS_SESSION_BUS_ADDRESS")),
            "{error:?}"
        );
        let Err(error) = connect(&env(&[(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/bus",
        )]))
        .await
        else {
            panic!("connected to a bus that is not there");
        };
        assert!(
            matches!(&error, SecretError::StoreUnavailable { state: StoreState::Unavailable { reason }, .. }
                if reason.starts_with(NO_KEYCHAIN) && reason.contains("/nonexistent/bus")),
            "{error:?}"
        );
    }

    #[test]
    fn map_error_rows() {
        use secret_service::Error;

        type Check = fn(&SecretError) -> bool;
        use crate::error::{SecretError, Unreadable};
        use crate::source::{StoreKind, StoreState};

        let fdo = Error::ZbusFdo(zbus::fdo::Error::ServiceUnknown("no provider".into()));
        let rows: [(&str, Error, Check); 5] = [
            ("Locked", Error::Locked, |e| {
                matches!(
                    e,
                    SecretError::StoreUnavailable {
                        state: StoreState::Locked,
                        ..
                    }
                )
            }),
            (
                "ZbusFdo",
                fdo,
                |e| matches!(e, SecretError::StoreUnavailable { state: StoreState::Unavailable { reason }, .. } if reason.starts_with(NO_KEYCHAIN) && reason.contains("GNOME Keyring")),
            ),
            (
                "NoResult",
                Error::NoResult,
                |e| matches!(e, SecretError::Missing { kind: StoreKind::Keychain, reference } if reference == "s/a"),
            ),
            ("Prompt", Error::Prompt, |e| {
                matches!(
                    e,
                    SecretError::StoreUnavailable {
                        state: StoreState::Locked,
                        ..
                    }
                )
            }),
            (
                "Crypto",
                Error::Crypto("bad padding"),
                |e| matches!(e, SecretError::Unreadable { problem: Unreadable::Tool { program: "secret-service", stderr }, .. } if stderr.contains("bad padding")),
            ),
        ];
        for (name, error, check) in rows {
            let mapped = map_error(&error, "s/a");
            assert!(check(&mapped), "{name}: {mapped:?}");
        }
    }

    #[tokio::test]
    #[ignore = "needs a Secret Service on a Linux desktop"]
    async fn real_secret_service_round_trip() {
        use std::collections::HashMap;
        use std::time::Duration;

        use pandra_fs::CancelToken;

        use crate::error::SecretError;
        use crate::source::WriteMode;
        use crate::value::SecretValue;

        let snapshot = EnvVars::from_vars(std::env::vars_os());
        let kc = SecretServiceKeychain {
            timeout: Duration::from_secs(30),
        };
        let cancel = CancelToken::new();
        let (service, account) = ("pandra-test", "round-trip");
        let first = SecretValue::new("one".into());
        kc.write(
            service,
            account,
            &first,
            WriteMode::Create,
            &snapshot,
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(
            kc.read(service, account, &snapshot, &cancel)
                .await
                .unwrap()
                .expose(),
            "one"
        );
        let again = kc
            .write(
                service,
                account,
                &first,
                WriteMode::Create,
                &snapshot,
                &cancel,
            )
            .await
            .unwrap_err();
        assert!(matches!(again, SecretError::Exists { .. }), "{again:?}");
        let second = SecretValue::new("two".into());
        kc.write(
            service,
            account,
            &second,
            WriteMode::Replace,
            &snapshot,
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(
            kc.read(service, account, &snapshot, &cancel)
                .await
                .unwrap()
                .expose(),
            "two"
        );

        let ss = secret_service::SecretService::connect(secret_service::EncryptionType::Dh)
            .await
            .unwrap();
        let found = ss
            .search_items(HashMap::from([("service", service), ("account", account)]))
            .await
            .unwrap();
        for item in found.unlocked {
            item.delete().await.unwrap();
        }
        kc.check_writable(&snapshot, &cancel).await.unwrap();
        // Last, since unlocking again needs the desktop's prompt.
        ss.get_default_collection()
            .await
            .unwrap()
            .lock()
            .await
            .unwrap();
        let refused = kc.check_writable(&snapshot, &cancel).await.unwrap_err();
        assert!(
            matches!(
                refused,
                SecretError::StoreUnavailable {
                    state: crate::source::StoreState::Locked,
                    ..
                }
            ),
            "{refused:?}"
        );
    }
}
