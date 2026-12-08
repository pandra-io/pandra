//! The newest versions of npm packages and `PyPI` projects, for `pandra add --mcp` without a
//! version.

mod npm;
mod pypi;

use pandra_fs::CancelToken;
use pandra_http::{HttpClient, HttpError, Request};
use serde_json::Value;

/// The public npm registry.
pub const NPM_REGISTRY: &str = "https://registry.npmjs.org";

/// The Python Package Index.
pub const PYPI_URL: &str = "https://pypi.org";

/// Why a version lookup failed.
///
/// Messages hold no text the registry chose; the layer that shows the fields escapes them.
#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    /// The registry could not be reached.
    #[error("the package registry could not be reached")]
    Connection(#[source] HttpError),
    /// The registry has no such package.
    #[error("the package does not exist")]
    NotFound {
        /// The package's name.
        name: String,
    },
    /// The name is one no package can have, so it is not looked up.
    #[error("not an npm package name")]
    InvalidName {
        /// The name.
        name: String,
    },
    /// The registry answered with another status than 200 or 404.
    #[error("the package registry answered with status {status}")]
    Status {
        /// The HTTP status.
        status: u16,
    },
    /// The answer does not read.
    #[error("the package registry's answer does not read")]
    Body {
        /// What is wrong with it.
        reason: String,
    },
    /// The latest version is not one Pandra can pin.
    #[error("no version can be pinned")]
    NoVersion {
        /// The package's name.
        name: String,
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

/// Version lookups in the npm registry and `PyPI`.
#[derive(Debug)]
pub struct PackageLookup<'a> {
    http: &'a HttpClient,
    cancel: &'a CancelToken,
    npm_base: &'a str,
    pypi_base: &'a str,
}

impl<'a> PackageLookup<'a> {
    /// Lookups through `http`; production passes [`NPM_REGISTRY`] and [`PYPI_URL`].
    pub fn new(
        http: &'a HttpClient,
        cancel: &'a CancelToken,
        npm_base: &'a str,
        pypi_base: &'a str,
    ) -> Self {
        Self {
            http,
            cancel,
            npm_base,
            pypi_base,
        }
    }

    /// A GET of a JSON document of at most `max` bytes; 404 is `NotFound`.
    async fn get(
        &self,
        url: &str,
        accept: &str,
        max: u64,
        name: &str,
    ) -> Result<Value, PackageError> {
        let request = Request {
            headers: &[("Accept", accept)],
            ..Request::get(url, max)
        };
        let response =
            self.http
                .send(&request, self.cancel)
                .await
                .map_err(|error| match error {
                    HttpError::Offline { .. } => PackageError::Offline,
                    HttpError::Cancelled => PackageError::Cancelled,
                    HttpError::TooLarge { limit } => PackageError::Body {
                        reason: format!("larger than {limit} bytes"),
                    },
                    other => PackageError::Connection(other),
                })?;
        match response.status {
            200 => serde_json::from_slice(&response.body).map_err(|error| PackageError::Body {
                reason: format!("not JSON: {error}"),
            }),
            404 => Err(PackageError::NotFound {
                name: name.to_owned(),
            }),
            status => Err(PackageError::Status { status }),
        }
    }
}
