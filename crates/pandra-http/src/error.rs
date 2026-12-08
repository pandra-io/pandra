//! Errors of Pandra's network requests.

use std::path::PathBuf;

use pandra_fs::FsError;
use thiserror::Error;

/// Why a network request, or the policy it needs, failed.
///
/// Messages never contain a URL, a path, or text a server sent: those are carried in fields, and
/// the layer that shows the error escapes them.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum HttpError {
    /// Network access is off, and `what` needs it.
    #[error("network access is off")]
    Offline {
        /// What needed the network, such as the URL.
        what: String,
    },
    /// A certificate store cannot be used.
    #[error("the trusted certificates cannot be loaded")]
    TrustStore {
        /// The file or directory at fault.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
    /// A proxy variable holds a value that is not a supported proxy URL.
    #[error("a proxy variable is not a valid proxy URL")]
    Proxy {
        /// The variable's name, such as `HTTPS_PROXY`.
        variable: String,
    },
    /// The server answered with a status that is not success, after any retries.
    #[error("the server answered with HTTP status {status}")]
    Status {
        /// The HTTP status code.
        status: u16,
    },
    /// The body is larger than the request allows.
    #[error("the download is larger than {limit} bytes")]
    TooLarge {
        /// The most the request allowed, in bytes.
        limit: u64,
    },
    /// The body's digest is not the one the request expected.
    #[error("the download's digest does not match the expected one")]
    DigestMismatch {
        /// The expected digest, lowercase hex.
        expected: String,
        /// The same kind of digest of what arrived, lowercase hex.
        actual: String,
    },
    /// The server redirected more than ten times.
    #[error("the server redirected too many times")]
    TooManyRedirects,
    /// The server redirected to a URL that is not HTTPS.
    #[error("the server redirected to a URL that is not HTTPS")]
    InsecureRedirect,
    /// The URL is not HTTPS.
    #[error("only HTTPS URLs can be downloaded")]
    InsecureUrl,
    /// The connection or the transfer stalled past its timeout.
    #[error("the transfer timed out")]
    Timeout,
    /// The operation was cancelled.
    #[error("the transfer was cancelled")]
    Cancelled,
    /// The request failed below HTTP: the connection, TLS, or the protocol.
    #[error("the request failed")]
    Transport {
        /// What failed, without the URL.
        reason: String,
    },
    /// The `.netrc` file exists but cannot be read.
    #[error("the .netrc file cannot be read")]
    Netrc {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        reason: String,
    },
    /// The download cache cannot be read or written.
    #[error("the download cache cannot be used")]
    Cache(#[source] FsError),
    /// The file a download is written to cannot be created, written, or synced.
    #[error("the download cannot be written to its file")]
    Io(#[source] std::io::Error),
}
