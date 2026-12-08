//! A host login described for a guest: where its placeholder goes, where its token is read on the
//! host, and how those bytes are parsed. Pure data; `pandra-ops` does every read.

use std::collections::BTreeMap;
use std::fmt;
use std::time::SystemTime;

use pandra_fs::EnvVars;
use pandra_protocol::{CredentialMethod, HeaderForm, LocalEndpoint};

/// Where a guest login's token goes: a header, its form, and an origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialBinding {
    /// The header that carries the token.
    pub header: &'static str,
    /// How the header carries it.
    pub form: HeaderForm,
    /// The origin, as a URL.
    pub origin_url: String,
}

impl From<&CredentialMethod> for CredentialBinding {
    fn from(method: &CredentialMethod) -> Self {
        Self {
            header: method.header,
            form: method.form,
            origin_url: method.default_origin.to_owned(),
        }
    }
}

/// What an adapter decides a guest login from.
pub struct GuestLoginInput<'a> {
    /// The contents of the files [`Adapter::host_files`](crate::Adapter::host_files) lists, with
    /// those of [`Adapter::guest_login_files`](crate::Adapter::guest_login_files) added in place,
    /// by their ID; a file that does not exist is absent.
    pub host_files: &'a BTreeMap<&'static str, Vec<u8>>,
    /// The environment snapshot.
    pub env: &'a EnvVars,
    /// The run's model provider; `None` for the harness's own choice.
    pub provider: Option<&'a str>,
}

/// Shows the host files by their sizes only: they can hold credentials.
impl fmt::Debug for GuestLoginInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let host_files: BTreeMap<&str, usize> = self
            .host_files
            .iter()
            .map(|(id, contents)| (*id, contents.len()))
            .collect();
        f.debug_struct("GuestLoginInput")
            .field("host_files", &host_files)
            .field("env", self.env)
            .field("provider", &self.provider)
            .finish()
    }
}

/// A host login a guest uses through a placeholder: the token stays on the host, and the run's
/// proxy puts it in place of the placeholder on the bindings' origins.
#[derive(Debug, Clone)]
pub struct GuestLogin {
    /// Where the token goes: at least one binding, all with one placeholder, drawn for the first.
    pub bindings: Vec<CredentialBinding>,
    /// The guest's variables that hold the placeholder.
    pub variables: Vec<&'static str>,
    /// The text the placeholder starts with, for a harness that checks the token's shape; empty
    /// for none.
    pub prefix: &'static str,
    /// The files of the guest's harness home that hold the placeholder.
    pub home_files: Vec<GuestHomeFile>,
    /// The token endpoints the run's proxy answers itself, only where a home file holds a
    /// refresh field, since only then does the guest ask for a token.
    pub local_endpoints: Vec<LocalEndpoint>,
    /// Where the host's current token is read.
    pub token: TokenSource,
    /// Reads the token from the bytes [`token`](Self::token) gave.
    pub parse: fn(&[u8]) -> Result<HostToken, HostTokenError>,
}

/// A file of the guest's harness home that holds the placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestHomeFile {
    /// The `/`-separated path in the harness home.
    pub path: String,
    /// The file's permission bits.
    pub mode: u32,
    /// The contents, filled with [`fill_template`](pandra_protocol::fill_template).
    pub template: String,
}

/// Where the host's current token of a login is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenSource {
    /// The keychain item when the keychain has it, else the host file with the ID `file`.
    KeychainThenFile {
        /// The item's service.
        service: String,
        /// The item's account.
        account: String,
        /// The ID of the host file read when the keychain has no such item.
        file: &'static str,
    },
    /// The host file with this ID.
    HostFile(&'static str),
    /// The standard output of the harness's program on the host with these arguments.
    Command {
        /// The arguments.
        args: Vec<String>,
    },
}

/// The access token a parser read from the host's login, and when it expires, if the login says.
/// There is no place for a refresh token, and no `Clone`: the token moves into a secret value.
pub struct HostToken {
    access: String,
    /// When the token expires, when the login records it.
    pub expires: Option<SystemTime>,
}

impl HostToken {
    /// A token with its expiry.
    #[must_use]
    pub fn new(access: String, expires: Option<SystemTime>) -> HostToken {
        HostToken { access, expires }
    }

    /// The token's text, which only the caller that wraps it in a secret value takes.
    #[must_use]
    pub fn into_access(self) -> String {
        self.access
    }
}

/// Shows no byte of the token.
impl fmt::Debug for HostToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostToken")
            .field("access", &"<redacted>")
            .field("expires", &self.expires)
            .finish()
    }
}

/// Why a login's bytes give no token; a fixed reason, never a byte of the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{reason}")]
pub struct HostTokenError {
    /// What is wrong with the bytes.
    pub reason: &'static str,
}

/// A host login that cannot be used in a VM, because it cannot work with a placeholder or lies
/// outside the harness's login store; a fixed reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the login cannot be used in a VM: {reason}")]
pub struct GuestLoginUnsupported {
    /// Why.
    pub reason: &'static str,
}
