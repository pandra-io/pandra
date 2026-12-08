//! Why a secret could not be read, and the check every value read from a source passes.

use std::fmt;
use std::time::Duration;

use crate::source::{StoreKind, StoreState};
use crate::value::SecretValue;

/// Why a secret's value could not be resolved or written. No variant carries a value.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// The source has no value at the reference.
    #[error("no value at the reference")]
    Missing {
        /// The store.
        kind: StoreKind,
        /// The reference, as [`ValueSource::reference`](crate::ValueSource::reference) gives it.
        reference: String,
    },
    /// A value exists, or should, but cannot be used.
    #[error("the value could not be read")]
    Unreadable {
        /// The store.
        kind: StoreKind,
        /// The reference.
        reference: String,
        /// What went wrong.
        problem: Unreadable,
    },
    /// The store itself cannot be used.
    #[error("the store cannot be used")]
    StoreUnavailable {
        /// The store.
        kind: StoreKind,
        /// Why not.
        state: StoreState,
    },
    /// The reference does not name anything the store can hold.
    #[error("the reference is not valid for the store")]
    InvalidReference {
        /// The store.
        kind: StoreKind,
        /// The reference.
        reference: String,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// A write found a value already at the reference.
    #[error("a value already exists at the reference")]
    Exists {
        /// The store.
        kind: StoreKind,
        /// The reference.
        reference: String,
    },
    /// Reading the store needs a download, and the invocation is offline.
    #[error("offline")]
    Offline {
        /// The store.
        kind: StoreKind,
        /// What would have been downloaded.
        what: String,
    },
    /// The operation was cancelled.
    #[error("cancelled")]
    Cancelled,
}

impl SecretError {
    /// The store the error is about, or `None` for a cancellation.
    pub fn kind(&self) -> Option<StoreKind> {
        match self {
            Self::Missing { kind, .. }
            | Self::Unreadable { kind, .. }
            | Self::StoreUnavailable { kind, .. }
            | Self::InvalidReference { kind, .. }
            | Self::Exists { kind, .. }
            | Self::Offline { kind, .. } => Some(*kind),
            Self::Cancelled => None,
        }
    }
}

/// What made a value unreadable. Never holds the value.
#[derive(Debug)]
pub enum Unreadable {
    /// The value is not UTF-8.
    NotUtf8,
    /// The command printed nothing.
    Empty {
        /// The command's kept standard error.
        stderr: String,
    },
    /// Reading failed.
    Io(std::io::Error),
    /// The command exited with a failure.
    CommandFailed {
        /// The exit code, or `None` when a signal killed it.
        exit: Option<i32>,
        /// The last bytes of its standard error, which name the login command when the tool has
        /// one.
        stderr: String,
    },
    /// The command did not finish in time.
    Timeout {
        /// The time it had.
        limit: Duration,
        /// The last bytes of its standard error.
        stderr: String,
    },
    /// A store's program failed.
    Tool {
        /// The program as the user may see it.
        program: &'static str,
        /// What it reported.
        stderr: String,
    },
    /// Any other problem, as its message.
    Other(String),
}

/// The problem as it follows `secret "<name>" (<store> <ref>): `.
impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let stderr = match self {
            Self::NotUtf8 => return f.write_str("the value is not UTF-8"),
            Self::Io(error) => return write!(f, "{error}"),
            Self::Tool { program, stderr } => {
                return write!(f, "{program} failed: {}", stderr.trim());
            }
            Self::Other(text) => return f.write_str(text),
            Self::Empty { stderr } => {
                f.write_str("the command printed nothing")?;
                stderr
            }
            Self::CommandFailed { exit, stderr } => {
                match exit {
                    Some(code) => write!(f, "the command failed (exit {code})")?,
                    None => f.write_str("the command was killed by a signal")?,
                }
                stderr
            }
            Self::Timeout { limit, stderr } => {
                write!(f, "no answer in {} seconds", limit.as_secs_f64())?;
                stderr
            }
        };
        let stderr = stderr.trim();
        if stderr.is_empty() {
            Ok(())
        } else {
            write!(f, ": {stderr}")
        }
    }
}

/// Whether [`check_value`] removes a trailing newline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StripNewline {
    /// Remove one trailing `\n` or `\r\n`.
    One,
    /// Keep the bytes as they are.
    None,
}

/// Checks bytes read from a source: removes one trailing `\n` or `\r\n` when asked, then requires
/// UTF-8.
pub(crate) fn check_value(
    mut bytes: Vec<u8>,
    strip_newline: StripNewline,
) -> Result<SecretValue, Unreadable> {
    if strip_newline == StripNewline::One && bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    String::from_utf8(bytes)
        .map(SecretValue::new)
        .map_err(|_| Unreadable::NotUtf8)
}
