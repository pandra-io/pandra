//! An API key a harness keeps for itself in a file of the user's that a run's home does not reach,
//! such as Claude Code's Console key, and what decides whether a run uses it.

use std::collections::BTreeMap;
use std::fmt;

use pandra_fs::EnvVars;
use pandra_protocol::CredentialMethod;

use crate::HostFile;

/// An API key the harness keeps for itself, with the method it reaches the harness by.
///
/// Its `Debug` shows only the method's variable.
pub struct StoredKey {
    /// How the key reaches the harness: its variable, header, and origin.
    pub method: &'static CredentialMethod,
    /// The key.
    pub value: String,
}

impl fmt::Debug for StoredKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredKey")
            .field("variable", &self.method.variable)
            .finish_non_exhaustive()
    }
}

/// A file of [`Adapter::stored_key_files`](crate::Adapter::stored_key_files) as read; a missing
/// file, or one that is not a regular file, has no entry.
///
/// Its `Debug` shows the contents' length only, since a file can hold a key or a token.
#[derive(Clone, PartialEq, Eq)]
pub enum StoredFile {
    /// The whole file.
    Contents(Vec<u8>),
    /// The file is longer than its bound, so the adapter cannot read it as the harness does.
    PastBound,
}

impl fmt::Debug for StoredFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Contents(bytes) => write!(f, "Contents({} bytes)", bytes.len()),
            Self::PastBound => f.write_str("PastBound"),
        }
    }
}

/// What the adapter decides a stored key from.
#[derive(Debug, Clone, Copy)]
pub struct StoredKeyInput<'a> {
    /// The files of [`Adapter::stored_key_files`](crate::Adapter::stored_key_files), by their ID.
    pub files: &'a BTreeMap<&'static str, StoredFile>,
    /// The files as [`Adapter::stored_key_files`](crate::Adapter::stored_key_files) named them,
    /// which a message names by their paths.
    pub paths: &'a [HostFile],
    /// The run's environment variables: the user's, with the configuration's over them.
    pub env: &'a EnvVars,
}

/// What [`Adapter::stored_key`](crate::Adapter::stored_key) found.
#[derive(Debug)]
pub enum StoredKeyLookup {
    /// The key, which the run uses.
    Key(StoredKey),
    /// No key, or another login the harness uses first; nothing to say.
    None,
    /// A key the harness would use, or a file too long to check for one, that Pandra cannot hand
    /// to the run; the run goes on without it, with the `harness_login_unused` warning.
    Unusable(UnusableKey),
}

/// Why a stored key cannot be handed over, and which target would hold it instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusableKey {
    /// The warning's message, with each path escaped.
    pub message: String,
    /// What the target that holds the key needs besides the key.
    pub fix: UnusableKeyFix,
}

/// What a target that holds a stored key needs besides the key; the default is the key alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnusableKeyFix {
    /// The variable of a base URL the user's setup sets, which the target must set too, since a
    /// target's key goes only to the target's base URL.
    pub base_url: Option<&'static str>,
    /// Whether the harness's secret proxy must be off, so the key reaches the harness as its
    /// value.
    pub proxy_off: bool,
}
