//! npm's and `PyPI`'s registries without the package a test asks for.

use std::ffi::OsString;
use std::fs;

use crate::temp_dir::TempDir;
use crate::tls::{ConnectProxy, HttpResponse, TlsServer, named_ca_pem};

/// `registry.npmjs.org` and `pypi.org` answering 404 to every request, behind a [`ConnectProxy`],
/// so a newest-version lookup through the proxy finds no package and no request leaves the
/// machine.
#[derive(Debug)]
pub struct MissingPackages {
    _registries: TlsServer,
    proxy: ConnectProxy,
    authority: TempDir,
}

impl MissingPackages {
    /// Starts the registries and the proxy.
    ///
    /// # Panics
    ///
    /// When a listener cannot be bound or the authority cannot be written.
    #[must_use]
    pub fn start() -> Self {
        let registries = TlsServer::start_named(&["registry.npmjs.org", "pypi.org"], |_| {
            HttpResponse::new(404)
        });
        let proxy = ConnectProxy::start(registries.port());
        let authority = TempDir::new();
        fs::write(authority.path().join("ca.pem"), named_ca_pem()).expect("write the authority");
        Self {
            _registries: registries,
            proxy,
            authority,
        }
    }

    /// `HTTPS_PROXY` and `SSL_CERT_FILE` for a process or a context that looks packages up.
    #[must_use]
    pub fn vars(&self) -> [(&'static str, OsString); 2] {
        [
            ("HTTPS_PROXY", self.proxy.url().into()),
            (
                "SSL_CERT_FILE",
                self.authority.path().join("ca.pem").into_os_string(),
            ),
        ]
    }

    /// The authority of each `CONNECT` so far, in order.
    #[must_use]
    pub fn tunnels(&self) -> Vec<String> {
        self.proxy.authorities()
    }
}
