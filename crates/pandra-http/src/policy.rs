//! The network policy of one operation: whether the network may be used, whom to trust, and which
//! proxies to go through.

use std::sync::Arc;

use pandra_fs::{EnvVars, NetworkMode};

use crate::HttpError;
use crate::proxy::Proxies;
use crate::trust::client_config;

/// The variables [`NetPolicy::from_env`] reads: the proxies, the hosts that bypass them, and the
/// certificates to trust.
pub const NETWORK_ENV: &[&str] = &[
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// The network policy built from the environment snapshot; clones share the TLS configuration.
#[derive(Debug, Clone)]
pub struct NetPolicy {
    network: NetworkMode,
    tls: Arc<rustls::ClientConfig>,
    proxies: Proxies,
}

impl NetPolicy {
    /// Builds the TLS configuration and the proxies from `env`.
    ///
    /// # Errors
    ///
    /// [`HttpError::TrustStore`] when the certificates cannot be loaded, and [`HttpError::Proxy`]
    /// when a proxy variable is invalid.
    pub fn from_env(env: &EnvVars, network: NetworkMode) -> Result<Self, HttpError> {
        Ok(Self {
            network,
            tls: Arc::new(client_config(env)?),
            proxies: Proxies::from_env(env)?,
        })
    }

    /// Whether the network may be used.
    pub fn network(&self) -> NetworkMode {
        self.network
    }

    /// The TLS configuration every request uses.
    pub fn tls_config(&self) -> Arc<rustls::ClientConfig> {
        Arc::clone(&self.tls)
    }

    /// The proxies requests go through.
    pub fn proxies(&self) -> &Proxies {
        &self.proxies
    }

    /// Fails when the network is off.
    ///
    /// # Errors
    ///
    /// [`HttpError::Offline`] with `what` in offline mode.
    pub fn require_online(&self, what: &str) -> Result<(), HttpError> {
        match self.network {
            NetworkMode::Online => Ok(()),
            NetworkMode::Offline => Err(HttpError::Offline {
                what: what.to_owned(),
            }),
        }
    }
}
