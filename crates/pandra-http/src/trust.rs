//! The certificates Pandra trusts, chosen from the environment snapshot as OpenSSL and Go choose
//! them.
//!
//! `SSL_CERT_FILE` replaces the system certificate file and `SSL_CERT_DIR` the system certificate
//! directories, each on its own; an empty value counts as unset. The bundled Mozilla roots are
//! used only when neither variable is set and the system has no store at all, so they never
//! change what a machine with a store trusts. A store that exists but cannot be read, or holds a
//! malformed certificate, is an error rather than skipped.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::Arc;

use pandra_fs::EnvVars;
use rustls::RootCertStore;
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject as _;

use crate::HttpError;

/// The certificates to trust, with the platform's system locations.
///
/// `None` on macOS when neither `SSL_CERT_FILE` nor `SSL_CERT_DIR` is set: the platform verifier
/// decides there, and no list of certificates stands for it.
///
/// # Errors
///
/// [`HttpError::TrustStore`] when a certificate file or directory in use cannot be read, a file
/// holds no certificate or a malformed one, or no certificate is found at all.
pub fn trusted_certs(env: &EnvVars) -> Result<Option<Vec<CertificateDer<'static>>>, HttpError> {
    #[cfg(target_os = "macos")]
    {
        if var(env, "SSL_CERT_FILE").is_none() && var(env, "SSL_CERT_DIR").is_none() {
            return Ok(None);
        }
        trusted_certs_in(env, &[], &[]).map(Some)
    }
    #[cfg(not(target_os = "macos"))]
    system_certs(env).map(Some)
}

/// The certificates a run's certificate bundle starts with: [`trusted_certs`] for `env`, or on
/// macOS when neither `SSL_CERT_FILE` nor `SSL_CERT_DIR` is set, the keychain's trusted roots,
/// which is what the platform verifier decides from there.
///
/// # Errors
///
/// As [`trusted_certs`].
pub fn bundle_roots(env: &EnvVars) -> Result<Vec<CertificateDer<'static>>, HttpError> {
    match trusted_certs(env)? {
        Some(certs) => Ok(certs),
        #[cfg(target_os = "macos")]
        None => Ok(keychain_roots()),
        #[cfg(not(target_os = "macos"))]
        None => unreachable!("trusted_certs returns a list outside macOS"),
    }
}

/// The certificates the keychain's trust settings mark as roots, as rustls-native-certs reads
/// them, without its reading of the process environment.
#[cfg(target_os = "macos")]
fn keychain_roots() -> Vec<CertificateDer<'static>> {
    use std::collections::BTreeMap;

    use security_framework::trust_settings::{Domain, TrustSettings, TrustSettingsForCertificate};

    let mut seen: BTreeMap<Vec<u8>, TrustSettingsForCertificate> = BTreeMap::new();
    for domain in [Domain::User, Domain::Admin, Domain::System] {
        // A domain without settings reports an error; the other domains still count.
        let Ok(certs) = TrustSettings::new(domain).iter() else {
            continue;
        };
        let certs: Vec<_> = certs.collect();
        for (cert, trust) in certs.iter().zip(tls_trust(domain, &certs)) {
            let Some(trust) = trust else { continue };
            // User settings win over admin settings, which win over system ones.
            seen.entry(cert.to_der()).or_insert(trust);
        }
    }
    seen.into_iter()
        .filter(|(_, trust)| {
            matches!(
                trust,
                TrustSettingsForCertificate::TrustRoot | TrustSettingsForCertificate::TrustAsRoot
            )
        })
        .map(|(der, _)| CertificateDer::from(der))
        .collect()
}

/// Each certificate's TLS trust setting in `domain`, in the order of `certs`, `None` where it
/// cannot be read.
///
/// Each lookup builds a fresh copy of the domain's trust settings, so the System domain's hundred
/// and more lookups are split over at most [`LOOKUP_THREADS`] threads. The User and Admin domains
/// hold a few certificates and are looked up on the calling thread, as is a part whose thread the
/// system cannot start.
#[cfg(target_os = "macos")]
fn tls_trust(
    domain: security_framework::trust_settings::Domain,
    certs: &[security_framework::certificate::SecCertificate],
) -> Vec<Option<security_framework::trust_settings::TrustSettingsForCertificate>> {
    use std::thread;

    use security_framework::trust_settings::{Domain, TrustSettings, TrustSettingsForCertificate};

    let settings = TrustSettings::new(domain);
    let lookup = |cert| match settings.tls_trust_settings_for_certificate(cert) {
        // No explicit setting means "trust as a root", per Apple's documentation.
        Ok(trust) => Some(trust.unwrap_or(TrustSettingsForCertificate::TrustRoot)),
        Err(_) => None,
    };
    if domain != Domain::System {
        return certs.iter().map(lookup).collect();
    }
    let chunk = certs.len().div_ceil(LOOKUP_THREADS).max(1);
    thread::scope(|scope| {
        let parts: Vec<_> = certs
            .chunks(chunk)
            .map(|part| {
                let thread = thread::Builder::new()
                    .spawn_scoped(scope, move || part.iter().map(lookup).collect::<Vec<_>>());
                (part, thread)
            })
            .collect();
        parts
            .into_iter()
            .flat_map(|(part, thread)| match thread {
                Ok(thread) => thread
                    .join()
                    .expect("a trust settings lookup does not panic"),
                Err(_) => part.iter().map(lookup).collect(),
            })
            .collect()
    })
}

/// The most threads the System domain's trust settings lookups use: 8 gave nearly all of the gain
/// of 16 when measured.
#[cfg(target_os = "macos")]
const LOOKUP_THREADS: usize = 8;

/// The certificates to trust outside macOS, where there is no platform verifier.
#[cfg(not(target_os = "macos"))]
fn system_certs(env: &EnvVars) -> Result<Vec<CertificateDer<'static>>, HttpError> {
    /// The system certificate files, of which the first that exists is used, as Go reads them.
    const SYSTEM_FILES: [&str; 6] = [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/ca-bundle.pem",
        "/etc/pki/tls/cacert.pem",
        "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
        "/etc/ssl/cert.pem",
    ];

    /// The system certificate directories, each used when it exists.
    const SYSTEM_DIRS: [&str; 2] = ["/etc/ssl/certs", "/etc/pki/tls/certs"];

    trusted_certs_in(
        env,
        &SYSTEM_FILES.map(Path::new),
        &SYSTEM_DIRS.map(Path::new),
    )
}

/// The certificates to trust, with the system locations as arguments.
///
/// The file's certificates come first, then each directory's in file name order; a certificate
/// seen before is not repeated.
pub(crate) fn trusted_certs_in(
    env: &EnvVars,
    system_files: &[&Path],
    system_dirs: &[&Path],
) -> Result<Vec<CertificateDer<'static>>, HttpError> {
    let file_var = var(env, "SSL_CERT_FILE");
    let dir_var = var(env, "SSL_CERT_DIR");
    let mut certs = Certs::default();
    match &file_var {
        Some(file) => certs.read_file(Path::new(file))?,
        None => {
            for file in system_files {
                if exists(file)? {
                    certs.read_file(file)?;
                    break;
                }
            }
        }
    }
    match &dir_var {
        Some(dirs) => {
            for dir in std::env::split_paths(dirs).filter(|dir| !dir.as_os_str().is_empty()) {
                certs.read_dir(&dir)?;
            }
        }
        None => {
            for dir in system_dirs {
                if exists(dir)? {
                    certs.read_dir(dir)?;
                }
            }
        }
    }
    if !certs.list.is_empty() {
        return Ok(certs.list);
    }
    // A file in use holds a certificate by now, so only the directories can have left none.
    match dir_var {
        Some(dirs) => Err(trust_error(Path::new(dirs), "it holds no certificate")),
        None => Ok(webpki_root_certs::TLS_SERVER_ROOT_CERTS.to_vec()),
    }
}

/// The TLS configuration every request uses: the certificates of [`trusted_certs`], or the
/// platform verifier on macOS when they are `None`.
pub(crate) fn client_config(env: &EnvVars) -> Result<rustls::ClientConfig, HttpError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions");
    #[cfg(target_os = "macos")]
    let Some(certs) = trusted_certs(env)? else {
        let verifier = rustls_platform_verifier::Verifier::new(provider).map_err(|error| {
            trust_error(Path::new(""), &format!("the platform verifier: {error}"))
        })?;
        return Ok(builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth());
    };
    #[cfg(not(target_os = "macos"))]
    let certs = system_certs(env)?;
    let mut roots = RootCertStore::empty();
    for cert in certs {
        roots
            .add(cert)
            .expect("every certificate was checked when it was read");
    }
    Ok(builder.with_root_certificates(roots).with_no_client_auth())
}

/// The certificates read so far, each once, and the files they were read from.
#[derive(Default)]
struct Certs {
    list: Vec<CertificateDer<'static>>,
    /// The certificates of `list`, to find one seen before without comparing it with each.
    seen: HashSet<CertificateDer<'static>>,
    /// The files read, by device and inode: a directory names most of its files twice, by name
    /// and by hash link, and Debian's holds the system file too.
    files: HashSet<(u64, u64)>,
}

impl Certs {
    /// Reads a certificate file, which must hold at least one certificate.
    fn read_file(&mut self, path: &Path) -> Result<(), HttpError> {
        if self.read_pem(path)? == 0 {
            return Err(trust_error(path, "it holds no certificate"));
        }
        Ok(())
    }

    /// Reads every file of a directory in file name order, following links and skipping files
    /// with no certificate and links that lead nowhere.
    fn read_dir(&mut self, dir: &Path) -> Result<(), HttpError> {
        let entries = fs::read_dir(dir).map_err(|error| trust_error(dir, &error.to_string()))?;
        let mut paths = entries
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| trust_error(dir, &error.to_string()))?;
        paths.sort();
        for path in paths {
            // A file read before, under another name, holds nothing new.
            let unread = fs::metadata(&path).is_ok_and(|metadata| {
                metadata.is_file() && !self.files.contains(&(metadata.dev(), metadata.ino()))
            });
            if unread {
                self.read_pem(&path)?;
            }
        }
        Ok(())
    }

    /// Reads the certificates of a PEM file, checking each, and returns how many it holds.
    fn read_pem(&mut self, path: &Path) -> Result<usize, HttpError> {
        let failed = |error: io::Error| trust_error(path, &error.to_string());
        let mut file = File::open(path).map_err(failed)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(failed)?;
        let metadata = file.metadata().map_err(failed)?;
        self.files.insert((metadata.dev(), metadata.ino()));
        let mut count = 0;
        for cert in CertificateDer::pem_slice_iter(&bytes) {
            let cert = cert.map_err(|error| trust_error(path, &error.to_string()))?;
            count += 1;
            // A certificate seen before was checked then.
            if self.seen.contains(&cert) {
                continue;
            }
            RootCertStore::empty()
                .add(cert.clone())
                .map_err(|error| trust_error(path, &error.to_string()))?;
            self.seen.insert(cert.clone());
            self.list.push(cert);
        }
        Ok(count)
    }
}

/// Whether a system location exists; one that cannot be checked is an error, so a store behind
/// an unreadable directory is never taken for no store.
fn exists(path: &Path) -> Result<bool, HttpError> {
    path.try_exists()
        .map_err(|error| trust_error(path, &error.to_string()))
}

/// A variable's value, `None` when it is unset or empty.
fn var<'a>(env: &'a EnvVars, name: &str) -> Option<&'a OsStr> {
    env.get(name).filter(|value| !value.is_empty())
}

fn trust_error(path: &Path, reason: &str) -> HttpError {
    HttpError::TrustStore {
        path: path.to_owned(),
        reason: reason.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    use pandra_test_support::{TEST_CA_PEM, TEST_SERVER_CERT_PEM, TempDir};

    use super::*;

    fn der(pem: &[u8]) -> CertificateDer<'static> {
        CertificateDer::from_pem_slice(pem).expect("a test certificate")
    }

    fn env(vars: &[(&str, &Path)]) -> EnvVars {
        EnvVars::from_vars(
            vars.iter()
                .map(|(name, value)| (OsString::from(name), value.as_os_str().to_owned())),
        )
    }

    /// The files and directories the rows refer to.
    struct Fixture {
        temp: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = TempDir::new();
            let root = temp.path();
            fs::write(root.join("ca.pem"), TEST_CA_PEM).expect("write");
            fs::write(root.join("server.pem"), TEST_SERVER_CERT_PEM).expect("write");
            fs::write(root.join("garbage.pem"), b"not a certificate\n").expect("write");
            fs::write(root.join("empty.pem"), b"").expect("write");
            // A PEM block labelled as a certificate whose DER is not one.
            fs::write(
                root.join("bad-der.pem"),
                b"-----BEGIN CERTIFICATE-----\nAAECAw==\n-----END CERTIFICATE-----\n",
            )
            .expect("write");
            for (dir, files) in [
                ("dir-ca", &["ca.pem"][..]),
                ("dir-server", &["server.pem"]),
                ("dir-empty", &[]),
            ] {
                fs::create_dir(root.join(dir)).expect("mkdir");
                for file in files {
                    fs::copy(root.join(file), root.join(dir).join(file)).expect("copy");
                }
            }
            fs::create_dir(root.join("dir-readme")).expect("mkdir");
            fs::write(root.join("dir-readme/README"), b"certificates live here\n").expect("write");
            fs::create_dir(root.join("dir-link")).expect("mkdir");
            symlink(root.join("server.pem"), root.join("dir-link/s.0")).expect("link");
            fs::create_dir(root.join("dir-dup")).expect("mkdir");
            fs::copy(root.join("ca.pem"), root.join("dir-dup/a.pem")).expect("copy");
            symlink(root.join("dir-dup/a.pem"), root.join("dir-dup/b.0")).expect("link");
            fs::copy(root.join("ca.pem"), root.join("dir-dup/c.pem")).expect("copy");
            // As Debian's: the system file, and each certificate by name and by hash link.
            fs::create_dir(root.join("dir-system")).expect("mkdir");
            fs::copy(root.join("ca.pem"), root.join("dir-system/bundle.crt")).expect("copy");
            fs::copy(root.join("server.pem"), root.join("dir-system/server.pem")).expect("copy");
            symlink("bundle.crt", root.join("dir-system/0a.0")).expect("link");
            symlink("server.pem", root.join("dir-system/1b.0")).expect("link");
            Self { temp }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.temp.path().join(name)
        }
    }

    /// A row: its name, the system files and directories, the snapshot, and the certificates.
    type Row = (
        &'static str,
        Vec<PathBuf>,
        Vec<PathBuf>,
        EnvVars,
        Vec<CertificateDer<'static>>,
    );

    #[test]
    #[expect(clippy::too_many_lines, reason = "one table of rows, each needed")]
    fn trusted_certs_follow_c7_2() {
        let fx = Fixture::new();
        let (ca, server) = (der(TEST_CA_PEM), der(TEST_SERVER_CERT_PEM));
        let bundled = webpki_root_certs::TLS_SERVER_ROOT_CERTS.to_vec();
        let p = |name: &str| fx.path(name);
        let dir_list = std::env::join_paths([p("dir-ca"), p("dir-readme")]).expect("join");
        let rows: Vec<Row> = vec![
            (
                "the system file",
                vec![p("ca.pem")],
                vec![],
                env(&[]),
                vec![ca.clone()],
            ),
            (
                "SSL_CERT_FILE replaces the system file",
                vec![p("ca.pem")],
                vec![],
                env(&[("SSL_CERT_FILE", &p("server.pem"))]),
                vec![server.clone()],
            ),
            (
                "the first system file that exists, then the directories",
                vec![p("missing.pem"), p("ca.pem")],
                vec![p("dir-server")],
                env(&[]),
                vec![ca.clone(), server.clone()],
            ),
            (
                "SSL_CERT_FILE keeps the system directories",
                vec![p("ca.pem")],
                vec![p("dir-ca")],
                env(&[("SSL_CERT_FILE", &p("server.pem"))]),
                vec![server.clone(), ca.clone()],
            ),
            (
                "SSL_CERT_DIR replaces the system directories and keeps the file",
                vec![p("server.pem")],
                vec![p("dir-server")],
                env(&[("SSL_CERT_DIR", Path::new(&dir_list))]),
                vec![server.clone(), ca.clone()],
            ),
            ("no store at all", vec![], vec![], env(&[]), bundled.clone()),
            (
                "a variable without a store adds no bundled roots",
                vec![],
                vec![],
                env(&[("SSL_CERT_FILE", &p("ca.pem"))]),
                vec![ca.clone()],
            ),
            (
                "an empty SSL_CERT_FILE counts as unset",
                vec![p("ca.pem")],
                vec![],
                env(&[("SSL_CERT_FILE", Path::new(""))]),
                vec![ca.clone()],
            ),
            (
                "an empty system directory is no store",
                vec![],
                vec![p("dir-empty")],
                env(&[]),
                bundled,
            ),
            (
                "an empty directory beside a file",
                vec![p("ca.pem")],
                vec![p("dir-empty")],
                env(&[]),
                vec![ca.clone()],
            ),
            (
                "links in a directory are followed",
                vec![],
                vec![p("dir-link")],
                env(&[]),
                vec![server.clone()],
            ),
            (
                "duplicates are kept once",
                vec![p("ca.pem")],
                vec![p("dir-dup")],
                env(&[]),
                vec![ca.clone()],
            ),
            (
                "a directory holding the system file and links",
                vec![p("dir-system/bundle.crt")],
                vec![p("dir-system")],
                env(&[]),
                vec![ca.clone(), server.clone()],
            ),
        ];
        for (name, files, dirs, env, expected) in rows {
            let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
            let dirs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
            let certs = trusted_certs_in(&env, &files, &dirs)
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(certs, expected, "{name}");
        }

        let errors = [
            (
                "garbage in SSL_CERT_FILE",
                vec![],
                env(&[("SSL_CERT_FILE", &p("garbage.pem"))]),
                p("garbage.pem"),
            ),
            (
                "an empty system file",
                vec![p("empty.pem")],
                env(&[]),
                p("empty.pem"),
            ),
            (
                "an empty SSL_CERT_DIR",
                vec![],
                env(&[("SSL_CERT_DIR", &p("dir-empty"))]),
                p("dir-empty"),
            ),
            (
                "a missing SSL_CERT_DIR",
                vec![],
                env(&[("SSL_CERT_DIR", &p("missing"))]),
                p("missing"),
            ),
            (
                "a malformed certificate",
                vec![p("bad-der.pem")],
                env(&[]),
                p("bad-der.pem"),
            ),
        ];
        for (name, files, env, expected) in errors {
            let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
            match trusted_certs_in(&env, &files, &[]) {
                Err(HttpError::TrustStore { path, .. }) => assert_eq!(path, expected, "{name}"),
                other => panic!("{name}: {other:?}"),
            }
        }

        #[cfg(target_os = "macos")]
        assert_eq!(trusted_certs(&env(&[])).expect("no variables"), None);
    }
}
