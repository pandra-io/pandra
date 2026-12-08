//! The OS keychain: `security` on macOS, the Secret Service on Linux.

#[cfg(target_os = "linux")]
pub(crate) mod linux;
pub(crate) mod macos;

use crate::error::SecretError;
use crate::source::StoreKind;

/// The service of every keychain item Pandra stores, and the only one it reads, writes, or
/// deletes.
pub const KEYCHAIN_SERVICE: &str = "pandra";

/// Refuses a service or account with a control character (below 0x20, or 0x7f): `security -i`
/// reads one command per line, so a newline would start a second command.
pub(crate) fn check_names(service: &str, account: &str) -> Result<(), SecretError> {
    if format!("{service}{account}")
        .chars()
        .any(|c| c < ' ' || c == '\x7f')
    {
        return Err(SecretError::InvalidReference {
            kind: StoreKind::Keychain,
            reference: format!("{service}/{account}"),
            reason: "service and account cannot contain control characters",
        });
    }
    Ok(())
}

/// The host's keychain: `security` on macOS, the Secret Service on Linux.
#[cfg(target_os = "linux")]
pub(crate) use linux::SecretServiceKeychain as Keychain;
/// The host's keychain: `security` on macOS, the Secret Service on Linux.
#[cfg(target_os = "macos")]
pub(crate) use macos::SecurityKeychain as Keychain;
