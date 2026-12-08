//! Why the proxy cannot be planned or started.

use std::path::PathBuf;

use pandra_fs::FsError;
use pandra_http::HttpError;

use crate::Origin;

/// A binding the plan refuses, or a proxy that cannot start. No variant holds a secret value.
#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    /// The URL is not an origin a binding can name.
    #[error("{url} is not a usable origin: {reason}")]
    InvalidOrigin {
        /// The URL as given.
        url: String,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// The header name is not an HTTP token.
    #[error("{header:?} is not a header name")]
    HeaderName {
        /// The name as given.
        header: String,
    },
    /// The value cannot be sent as a header value; the error never holds the value.
    #[error("the value for {header} on {origin} cannot be sent in a header")]
    HeaderValue {
        /// The origin the value is bound to.
        origin: Origin,
        /// The header, in lower case.
        header: String,
    },
    /// A placeholder this proxy or plan did not draw.
    #[error("the placeholder is not one of this proxy's")]
    UnknownPlaceholder,
    /// The operating system's random source failed.
    #[error("no random bytes")]
    Random(#[source] FsError),
    /// The run's certificate authority or a leaf could not be made.
    #[error("certificate generation failed: {reason}")]
    Certificate {
        /// What failed.
        reason: String,
    },
    /// A certificate variable names a file the bundle cannot use.
    #[error("{variable} names {}, which cannot be used: {reason}", path.display())]
    Bundle {
        /// The variable.
        variable: String,
        /// The file it names.
        path: PathBuf,
        /// What is wrong with the file.
        reason: String,
    },
    /// The loopback listener could not be opened.
    #[error("the proxy cannot listen")]
    Bind(#[source] std::io::Error),
    /// The certificates or proxies of the run's environment cannot be used.
    #[error("the upstream policy cannot be used")]
    Trust(#[source] HttpError),
    /// The client for upstream requests cannot be built.
    #[error("the upstream client cannot be built: {reason}")]
    Client {
        /// What failed.
        reason: String,
    },
}
