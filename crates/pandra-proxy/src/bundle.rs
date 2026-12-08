//! The certificate bundle the harness trusts: the roots Pandra trusts for the run's environment,
//! the CAs the user's certificate variables name, and the run CA, each once.

use std::collections::HashSet;
use std::path::Path;

use pandra_fs::EnvVars;
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject as _;

use crate::ProxyError;

/// The variables that name a certificate file; the harness gets each pointing at the bundle, and
/// a VM's guest at its own bundle.
pub const CA_VARIABLES: [&str; 10] = [
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "CODEX_CA_CERTIFICATE",
    "GIT_SSL_CAINFO",
    "CARGO_HTTP_CAINFO",
    "PIP_CERT",
    "BUNDLE_SSL_CA_CERT",
    "npm_config_cafile",
];

/// The bundle's file name in the run's private directory.
pub const BUNDLE_FILE: &str = "ca-bundle.pem";

/// The bundle text: `roots`, then the certificates of every [`CA_VARIABLES`] name but
/// `SSL_CERT_FILE` in `env`, then `run_ca`, each certificate once.
///
/// `SSL_CERT_FILE` and `SSL_CERT_DIR` are not read here: `roots` already follows them, and reading
/// them again would put the keychain and their certificates side by side on macOS, which Pandra's
/// own client never trusts together.
pub(crate) fn build_bundle(
    roots: &[CertificateDer<'static>],
    env: &EnvVars,
    run_ca: &CertificateDer<'static>,
) -> Result<Vec<u8>, ProxyError> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |der: &CertificateDer<'_>| {
        if seen.insert(der.to_vec()) {
            out.extend_from_slice(
                pem::encode(&pem::Pem::new("CERTIFICATE", der.to_vec())).as_bytes(),
            );
        }
    };
    for root in roots {
        push(root);
    }
    for variable in &CA_VARIABLES[1..] {
        let Some(path) = env.get(variable).filter(|value| !value.is_empty()) else {
            continue;
        };
        for cert in read_certs(variable, Path::new(path))? {
            push(&cert);
        }
    }
    push(run_ca);
    Ok(out)
}

/// The certificates of the PEM file a variable names; one without any is an error.
fn read_certs(variable: &str, path: &Path) -> Result<Vec<CertificateDer<'static>>, ProxyError> {
    let error = |reason: String| ProxyError::Bundle {
        variable: variable.to_owned(),
        path: path.to_owned(),
        reason,
    };
    let certs = CertificateDer::pem_file_iter(path)
        .map_err(|e| error(e.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| error(e.to_string()))?;
    if certs.is_empty() {
        return Err(error("no certificate in the file".to_owned()));
    }
    Ok(certs)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;

    use pandra_test_support::{TEST_CA_PEM, TempDir};

    use super::*;
    use crate::ca::RunCa;

    /// A self-signed certificate made for the test.
    fn made_cert(name: &str) -> CertificateDer<'static> {
        let key = rcgen::KeyPair::generate().expect("key");
        rcgen::CertificateParams::new(vec![name.to_owned()])
            .expect("params")
            .self_signed(&key)
            .expect("cert")
            .der()
            .clone()
    }

    fn pem_of(certs: &[&CertificateDer<'static>]) -> String {
        certs
            .iter()
            .map(|der| pem::encode(&pem::Pem::new("CERTIFICATE", der.to_vec())))
            .collect()
    }

    fn env(vars: &[(&str, &PathBuf)]) -> EnvVars {
        EnvVars::from_vars(
            vars.iter()
                .map(|(name, path)| (OsString::from(name), path.as_os_str().to_owned())),
        )
    }

    #[test]
    fn bundle_holds_roots_variables_and_run_ca_once() {
        let temp = TempDir::new();
        let root1 = CertificateDer::from_pem_slice(TEST_CA_PEM).expect("test CA");
        let root2 = made_cert("root2.example");
        let third = made_cert("third.example");
        let fourth = made_cert("fourth.example");
        let fifth = made_cert("fifth.example");
        let run_ca = RunCa::generate().expect("run CA").der;

        let shared = temp.path().join("shared.pem");
        fs::write(&shared, pem_of(&[&root1, &third])).expect("write");
        let cert_file = temp.path().join("file.pem");
        fs::write(&cert_file, pem_of(&[&fourth])).expect("write");
        let cert_dir = temp.path().join("dir");
        fs::create_dir(&cert_dir).expect("mkdir");
        fs::write(cert_dir.join("fifth.pem"), pem_of(&[&fifth])).expect("write");

        let vars = env(&[
            ("REQUESTS_CA_BUNDLE", &shared),
            ("NODE_EXTRA_CA_CERTS", &shared),
            ("SSL_CERT_FILE", &cert_file),
            ("SSL_CERT_DIR", &cert_dir),
        ]);
        let bundle = build_bundle(&[root1.clone(), root2.clone()], &vars, &run_ca).expect("bundle");
        let parsed = CertificateDer::pem_slice_iter(&bundle)
            .collect::<Result<Vec<_>, _>>()
            .expect("PEM");
        // SSL_CERT_FILE and SSL_CERT_DIR reach the bundle only through the roots.
        assert_eq!(parsed, vec![root1, root2, third, run_ca.clone()]);

        let missing = temp.path().join("missing.pem");
        match build_bundle(&[], &env(&[("REQUESTS_CA_BUNDLE", &missing)]), &run_ca) {
            Err(ProxyError::Bundle { variable, path, .. }) => {
                assert_eq!((variable.as_str(), path), ("REQUESTS_CA_BUNDLE", missing));
            }
            other => panic!("a missing file: {other:?}"),
        }
        let empty = temp.path().join("empty.pem");
        fs::write(&empty, b"no certificate here\n").expect("write");
        match build_bundle(&[], &env(&[("REQUESTS_CA_BUNDLE", &empty)]), &run_ca) {
            Err(ProxyError::Bundle {
                variable, reason, ..
            }) => {
                assert_eq!(
                    (variable.as_str(), reason.as_str()),
                    ("REQUESTS_CA_BUNDLE", "no certificate in the file")
                );
            }
            other => panic!("a file without certificates: {other:?}"),
        }
    }
}
