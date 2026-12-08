//! The crate's integration tests, one module per area, built as one test binary.

use std::ffi::OsString;

mod real_fnox;
mod real_stores;
mod secrets;

/// The proxy and certificate variables of this process, which the download of fnox may need.
fn download_vars() -> Vec<(OsString, OsString)> {
    std::env::vars_os()
        .filter(|(name, _)| {
            name.to_str().is_some_and(|name| {
                name.contains("PROXY") || name.contains("proxy") || name.starts_with("SSL_CERT")
            })
        })
        .collect()
}
