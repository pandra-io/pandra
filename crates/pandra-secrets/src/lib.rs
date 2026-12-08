//! Secret values and the sources they are read from: environment variables, files, commands, the
//! OS keychain, and the stores Pandra reaches through its pinned tool. A value lives only in a
//! [`SecretValue`], which never prints and is wiped when dropped.

mod command;
mod error;
mod fnox;
mod host;
mod keychain;
pub mod process;
mod secrets;
mod source;
mod value;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    error::{SecretError, Unreadable},
    fnox::pin::FNOX_VERSION,
    host::{override_var, secret_override, store_credential_vars},
    keychain::KEYCHAIN_SERVICE,
    secrets::{FnoxTool, KeychainAccess, Secrets, SecretsParts, ensure_fnox},
    source::{AwsSecret, StoreKind, StoreState, ValueSource, WriteMode},
    value::SecretValue,
};
