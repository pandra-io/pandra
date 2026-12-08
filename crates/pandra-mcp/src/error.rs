//! Errors of the MCP Registry client.

use pandra_http::HttpError;

/// Why a registry request failed.
///
/// Messages hold no text the registry chose; names and reasons are carried in fields, and the
/// layer that shows them escapes them.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    /// The registry answered 401 or 403.
    #[error("the registry needs authentication")]
    Authentication {
        /// The HTTP status.
        status: u16,
    },
    /// The registry could not be reached: transport, timeout, TLS, or proxy.
    #[error("the registry could not be reached")]
    Connection(#[source] HttpError),
    /// The registry has no such server or version (404, or a version whose status is `deleted`).
    #[error("the registry has no such entry")]
    NotFound {
        /// The server's name.
        name: String,
        /// The version asked for, when one was.
        version: Option<String>,
    },
    /// The registry answered with another status than 200, 401, 403, or 404.
    #[error("the registry answered with status {status}")]
    Status {
        /// The HTTP status.
        status: u16,
    },
    /// The answer does not read: JSON, shape, size, or another server's name or version.
    #[error("the registry's answer does not read")]
    Body {
        /// What is wrong with it.
        reason: String,
    },
    /// The server name cannot be one path segment of a request: empty, `.`, or `..`.
    #[error("the server name cannot be requested")]
    InvalidName {
        /// The name as given.
        name: String,
    },
    /// The version cannot be one path segment of a request.
    #[error("the version cannot be requested")]
    InvalidVersion {
        /// The version as given.
        version: String,
    },
    /// The registry URL is not one Pandra sends requests to.
    #[error("the registry URL is not usable")]
    InvalidBase {
        /// The URL as given.
        url: String,
        /// Why not.
        reason: &'static str,
    },
    /// Network access is off.
    #[error("offline")]
    Offline,
    /// The operation was cancelled.
    #[error("cancelled")]
    Cancelled,
}
