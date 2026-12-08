//! The run's certificate authority and the leaves it issues for substitution origins.
//!
//! The CA and every leaf are ECDSA P-256 with rcgen's default validity, so the proxy reads no
//! clock; the CA's private key never leaves memory.

use std::fmt;
use std::sync::Arc;

use pandra_fs::{random_bytes, to_hex};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::ProxyError;

/// A certificate authority made for one run.
pub(crate) struct RunCa {
    issuer: Issuer<'static, KeyPair>,
    /// The CA's certificate, for the bundle the harness trusts.
    pub(crate) der: CertificateDer<'static>,
}

impl fmt::Debug for RunCa {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunCa").finish_non_exhaustive()
    }
}

fn cert_error(error: impl fmt::Display) -> ProxyError {
    ProxyError::Certificate {
        reason: error.to_string(),
    }
}

impl RunCa {
    /// A new authority that may sign leaves only.
    pub(crate) fn generate() -> Result<RunCa, ProxyError> {
        let suffix = to_hex(&random_bytes::<4>().map_err(ProxyError::Random)?);
        let mut params = CertificateParams::new(Vec::<String>::new()).map_err(cert_error)?;
        params
            .distinguished_name
            .push(DnType::CommonName, format!("Pandra run CA {suffix}"));
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        // Validity stays rcgen's default (1975 to 4096): the proxy reads no clock, and the CA
        // lives for one run.
        let key = KeyPair::generate().map_err(cert_error)?;
        let cert = params.self_signed(&key).map_err(cert_error)?;
        let der = cert.der().clone();
        Ok(RunCa {
            issuer: Issuer::new(params, key),
            der,
        })
    }

    fn leaf(&self, host: &str) -> Result<(CertificateDer<'static>, KeyPair), ProxyError> {
        // rcgen turns an IP address text into an IP SAN and anything else into a DNS SAN.
        let mut params = CertificateParams::new(vec![host.to_owned()]).map_err(cert_error)?;
        params.distinguished_name.push(DnType::CommonName, host);
        params.is_ca = IsCa::NoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        // Python 3.13 and later reject a leaf without it.
        params.use_authority_key_identifier_extension = true;
        let key = KeyPair::generate().map_err(cert_error)?;
        let cert = params.signed_by(&key, &self.issuer).map_err(cert_error)?;
        Ok((cert.der().clone(), key))
    }

    /// The TLS server configuration presenting a new leaf for `host`; leaves are not cached.
    pub(crate) fn server_config(
        &self,
        host: &str,
    ) -> Result<Arc<rustls::ServerConfig>, ProxyError> {
        let (leaf, key) = self.leaf(host)?;
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        // The provider is named: Pandra installs no process-wide default.
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(cert_error)?
        .with_no_client_auth()
        // The leaf, then the run CA.
        .with_single_cert(vec![leaf, self.der.clone()], key)
        .map_err(cert_error)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }
}

#[cfg(test)]
mod tests {
    use rustls::RootCertStore;
    use rustls::pki_types::ServerName;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    /// A handshake of a client trusting only `ca` against `server_config(host)`, then one byte
    /// each way.
    async fn handshake(ca: &RunCa, host: &str, name: ServerName<'static>) {
        let mut roots = RootCertStore::empty();
        roots.add(ca.der.clone()).expect("the run CA");
        let client = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        let acceptor = tokio_rustls::TlsAcceptor::from(ca.server_config(host).expect("config"));
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move {
            let mut tls = acceptor.accept(server_io).await.expect("server handshake");
            let mut byte = [0; 1];
            tls.read_exact(&mut byte).await.expect("read");
            tls.write_all(&byte).await.expect("write");
            tls.flush().await.expect("flush");
        });
        let mut tls = connector
            .connect(name, client_io)
            .await
            .unwrap_or_else(|error| panic!("{host}: {error}"));
        tls.write_all(b"x").await.expect("write");
        let mut byte = [0; 1];
        tls.read_exact(&mut byte).await.expect("read");
        assert_eq!(&byte, b"x", "{host}");
        server.await.expect("server task");
    }

    #[tokio::test]
    async fn leaf_chains_to_the_run_ca_with_an_aki() {
        let ca = RunCa::generate().expect("CA");
        let (leaf, _) = ca.leaf("mcp.example").expect("leaf");
        // The OID 2.5.29.35, authorityKeyIdentifier.
        let aki = [0x06, 0x03, 0x55, 0x1d, 0x23];
        assert!(
            leaf.windows(aki.len()).any(|window| window == aki),
            "the leaf has no Authority Key Identifier"
        );
        handshake(
            &ca,
            "mcp.example",
            ServerName::try_from("mcp.example").expect("name"),
        )
        .await;
        handshake(
            &ca,
            "127.0.0.1",
            ServerName::IpAddress(std::net::IpAddr::from([127, 0, 0, 1]).into()),
        )
        .await;
    }
}
