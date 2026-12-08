//! Pandra's own network requests: one policy for trust, proxies, and offline mode, built from the
//! environment snapshot, never from the process environment; verified downloads with redirects,
//! retries, `.netrc` credentials, and size limits; and the cache of raw downloads.

mod cache;
mod client;
mod error;
mod netrc;
mod policy;
mod proxy;
mod trust;

/// The upstream proxy for one request: `uri()` has its scheme, host, and port without
/// credentials, and `basic_auth()` the `Proxy-Authorization` value its URL's user information
/// gives.
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use hyper_util::client::proxy::matcher::Intercept;
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    cache::DownloadCache,
    client::to_file::FileResponse,
    client::{
        ArtifactDigest, Download, DownloadRequest, DownloadedFile, HeaderSecret, HttpClient,
        MAX_DOWNLOAD_BYTES, Method, Redirects, Request, Response, RetryPolicy, TimeoutPolicy,
    },
    error::HttpError,
    netrc::Netrc,
    policy::{NETWORK_ENV, NetPolicy},
    proxy::Proxies,
    trust::{bundle_roots, trusted_certs},
};
