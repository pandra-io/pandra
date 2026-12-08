//! The network parts of one operation: the HTTPS client, the Git fetcher, and the downloads made
//! so far.
//!
//! Nothing here is built before it is used, so an operation whose sources are all in the source
//! store needs neither a valid trust store nor `git`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use pandra_fs::{NetworkMode, to_hex};
use pandra_git::{Fetcher, FetcherParts};
use pandra_http::{
    ArtifactDigest, DownloadCache, DownloadRequest, HttpClient, HttpError, MAX_DOWNLOAD_BYTES,
    NetPolicy, Netrc, RetryPolicy, TimeoutPolicy,
};
use pandra_oci::OciClient;
use pandra_package::{Digest, Escaped, Limits, Materialized, Untrusted};
use pandra_protocol::{ErrorCode, Event};
use pandra_state::{ContentKind, SourceStore};

use crate::auth::credential_chain;
use crate::context::Context;
use crate::error::OpError;

/// The directory below the cache directory that holds the Git repositories.
pub(crate) const GIT_CACHE_DIR: &str = "git";

/// The directory below the data directory that holds the locks.
pub(crate) const LOCKS_DIR: &str = "locks";

/// A download's bytes with their SHA-256.
type Fetched = (Arc<[u8]>, [u8; 32]);

/// The network parts of one operation, built on first use.
#[derive(Debug)]
pub(crate) struct Net<'cx> {
    cx: &'cx Context,
    http: OnceLock<HttpClient>,
    netrc: OnceLock<Option<Netrc>>,
    downloads: DownloadCache,
    git_cache: PathBuf,
    lock_dir: PathBuf,
    /// Each download of this operation by URL, with the SHA-256 of its bytes.
    fetched: Mutex<HashMap<String, Fetched>>,
}

impl<'cx> Net<'cx> {
    /// The network parts of the operation `cx`; nothing is read or built yet.
    pub(crate) fn new(cx: &'cx Context) -> Self {
        Self {
            cx,
            http: OnceLock::new(),
            netrc: OnceLock::new(),
            downloads: DownloadCache::new(cx.dirs()),
            git_cache: cx.dirs().cache_dir().join(GIT_CACHE_DIR),
            lock_dir: cx.dirs().data_dir().join(LOCKS_DIR),
            fetched: Mutex::new(HashMap::new()),
        }
    }

    /// The HTTPS client, built on first use from the operation's environment: its trust store,
    /// proxies, and network mode.
    ///
    /// # Errors
    ///
    /// `trust_store_invalid` or `proxy_invalid` when the environment names a store or proxy that
    /// cannot be used.
    ///
    /// # Panics
    ///
    /// Never: the client is set before it is read.
    pub(crate) fn http(&self) -> Result<&HttpClient, OpError> {
        if let Some(client) = self.http.get() {
            return Ok(client);
        }
        let policy = NetPolicy::from_env(self.cx.env_vars(), self.cx.network())?;
        let client = HttpClient::new(&policy, TimeoutPolicy::default(), RetryPolicy::default())?;
        // `OnceLock::get_or_try_init` is not stable; a client built by a racing caller is dropped.
        let _ = self.http.set(client);
        Ok(self.http.get().expect("the client was just set"))
    }

    /// The registry client over [`Net::http`], with the credential chain of the operation.
    ///
    /// # Errors
    ///
    /// The errors of [`Net::http`].
    pub(crate) fn registry(&self) -> Result<OciClient<'_>, OpError> {
        Ok(OciClient {
            http: self.http()?,
            chain: credential_chain(self.cx),
            cancel: self.cx.cancel(),
        })
    }

    /// A Git fetcher over the operation's environment, caches, network mode, and cancellation;
    /// it runs nothing until it is used.
    pub(crate) fn fetcher(&self) -> Fetcher<'_> {
        Fetcher::new(FetcherParts {
            env: self.cx.env_vars(),
            cache_dir: &self.git_cache,
            lock_dir: &self.lock_dir,
            network: self.cx.network(),
            cancel: self.cx.cancel(),
        })
    }

    /// Downloads `url` once per operation: a second call returns the same bytes, after checking
    /// `expected_sha256` against their hash. With `expected_sha256`, the download cache is read
    /// first and filled after a download. Each transfer reports its progress.
    ///
    /// # Errors
    ///
    /// `digest_mismatch` when the bytes do not have `expected_sha256`; the errors of
    /// [`Net::http`] and of the download, named by `url`.
    pub(crate) async fn download(
        &self,
        url: &str,
        expected_sha256: Option<[u8; 32]>,
    ) -> Result<Arc<[u8]>, OpError> {
        let known = self
            .fetched
            .lock()
            .expect("the download memory is never poisoned")
            .get(url)
            .cloned();
        if let Some((bytes, sha256)) = known {
            check_sha256(url, expected_sha256, &sha256)?;
            return Ok(bytes);
        }
        // With a declared SHA-256 the raw bytes are also kept in the source store, in the data
        // directory, because a build reads an archive member through them: the member's digest
        // alone cannot show that it came from the declared download, and `--offline` needs only
        // the data directory.
        let sources = SourceStore::open(self.cx.dirs());
        let raw = Limits {
            max_entries: 1,
            max_bytes: MAX_DOWNLOAD_BYTES,
        };
        let (bytes, sha256) = if let Some(sha256) = expected_sha256 {
            let digest = Digest::from_bytes(sha256);
            if let Some(Materialized::File(bytes)) =
                sources.get(&digest, ContentKind::File, &raw)?
            {
                (bytes, sha256)
            } else {
                let cached = self
                    .downloads
                    .get(&sha256, MAX_DOWNLOAD_BYTES)
                    .map_err(|error| naming_source(error.into(), url))?;
                let bytes = if let Some(bytes) = cached {
                    bytes
                } else {
                    let (bytes, _) = self.fetch(url, expected_sha256).await?;
                    self.downloads
                        .put(&bytes)
                        .map_err(|error| naming_source(error.into(), url))?;
                    bytes
                };
                let file = Materialized::File(bytes);
                sources.put(&file)?;
                let Materialized::File(bytes) = file else {
                    unreachable!("a file was just made")
                };
                (bytes, sha256)
            }
        } else {
            self.fetch(url, expected_sha256).await?
        };
        let bytes: Arc<[u8]> = bytes.into();
        self.fetched
            .lock()
            .expect("the download memory is never poisoned")
            .insert(url.to_owned(), (Arc::clone(&bytes), sha256));
        Ok(bytes)
    }

    /// Downloads `url` over the network, reporting the bytes as they arrive.
    async fn fetch(
        &self,
        url: &str,
        expected_sha256: Option<[u8; 32]>,
    ) -> Result<(Vec<u8>, [u8; 32]), OpError> {
        // Offline, the request fails as offline before the trust store, proxies, or `.netrc`
        // are read.
        if self.cx.network() == NetworkMode::Offline {
            let offline = HttpError::Offline {
                what: url.to_owned(),
            };
            return Err(naming_source(offline.into(), url));
        }
        let http = self.http()?;
        if self.netrc.get().is_none() {
            let loaded = Netrc::load(self.cx.env_vars())?;
            let _ = self.netrc.set(loaded);
        }
        let netrc = self.netrc.get().and_then(Option::as_ref);
        let request = DownloadRequest {
            url,
            max_bytes: MAX_DOWNLOAD_BYTES,
            expected: expected_sha256.map(ArtifactDigest::Sha256),
            netrc,
        };
        let cx = self.cx;
        let download = http
            .download_with_progress(&request, cx.cancel(), &mut |received, total| {
                cx.emit(Event::Transfer { received, total });
            })
            .await
            .map_err(|error| naming_source(error.into(), url))?;
        Ok((download.bytes, download.sha256))
    }
}

/// Fails with `digest_mismatch` when `expected` is given and differs from `actual`.
fn check_sha256(url: &str, expected: Option<[u8; 32]>, actual: &[u8; 32]) -> Result<(), OpError> {
    match expected {
        Some(expected) if expected != *actual => Err(OpError::new(
            ErrorCode::DigestMismatch,
            format!(
                "{} has SHA-256 {}, not the declared {}",
                Untrusted(url),
                to_hex(actual),
                to_hex(&expected)
            ),
        )),
        _ => Ok(()),
    }
}

/// `error` with the source as written named in its message: what failed to be fetched, or for
/// `offline_unavailable`, that offline mode forbids fetching it.
pub(crate) fn naming_source(error: OpError, source: &str) -> OpError {
    let message = if error.code() == ErrorCode::OfflineUnavailable {
        // The source as written, also where a Git fetch named only its repository.
        format!("{}{OFFLINE_SUFFIX}", Untrusted(source))
    } else if let Some(rest) = error.message().strip_prefix(FETCH_PREFIX) {
        // A fetch that named the repository or the download it reached names the source in its
        // place, path included; a URL holds no space, so the first `: ` ends it.
        let Some((_, reason)) = rest.split_once(": ") else {
            return error;
        };
        format!("{FETCH_PREFIX}{}: {reason}", Untrusted(source))
    } else {
        format!("{FETCH_PREFIX}{}: {}", Untrusted(source), error.message())
    };
    error.with_message(message)
}

/// How a failure to fetch a source starts.
pub(crate) const FETCH_PREFIX: &str = "cannot fetch ";

/// How a fetch that offline mode refused ends.
const OFFLINE_SUFFIX: &str = " needs fetching, and --offline forbids it";

impl From<HttpError> for OpError {
    fn from(error: HttpError) -> Self {
        let code = match &error {
            HttpError::Offline { .. } => ErrorCode::OfflineUnavailable,
            HttpError::TrustStore { .. } => ErrorCode::TrustStoreInvalid,
            HttpError::Proxy { .. } => ErrorCode::ProxyInvalid,
            HttpError::TooLarge { .. } => ErrorCode::SourceTooLarge,
            HttpError::DigestMismatch { .. } => ErrorCode::DigestMismatch,
            HttpError::Cancelled => ErrorCode::Interrupted,
            HttpError::Cache(_) | HttpError::Netrc { .. } | HttpError::Io(_) => ErrorCode::IoError,
            // `HttpError` may grow; a new failure of a request is a failure to reach the source.
            _ => ErrorCode::SourceUnreachable,
        };
        let message = match &error {
            HttpError::Transport { reason } => format!("{error}: {}", Untrusted(reason)),
            HttpError::TrustStore { path, reason } | HttpError::Netrc { path, reason } => {
                format!("{error}: {}: {reason}", Escaped(path.display()))
            }
            HttpError::Proxy { variable } => format!("{error}: {variable}"),
            HttpError::Cache(source) => format!("{error}: {source}"),
            _ => error.to_string(),
        };
        let op = Self::new(code, message);
        match error {
            HttpError::Status { status } => {
                op.with_details(serde_json::json!({ "status": status }))
            }
            _ => op,
        }
    }
}

#[cfg(test)]
mod tests {
    use pandra_package::Digest;
    use pandra_test_support::{HttpResponse, TempDir, TlsServer};
    use std::ffi::OsString;

    use super::*;
    use crate::testing::ContextBuilder;

    fn context(home: &TempDir, env: &[(&str, OsString)]) -> Context {
        ContextBuilder::new(home.path())
            .vars(env.iter().map(|(name, value)| (*name, value.clone())))
            .var("HOME", home.path())
            .build()
            .expect("a context")
    }

    #[test]
    fn net_parts_are_built_only_when_used() {
        let home = TempDir::new();
        let cx = context(
            &home,
            &[
                ("SSL_CERT_FILE", "/nonexistent/ca.pem".into()),
                ("PATH", "/nonexistent".into()),
            ],
        );

        let net = Net::new(&cx);
        let _fetcher = net.fetcher();

        assert_eq!(
            net.http().map(|_| ()).map_err(|error| error.code()),
            Err(ErrorCode::TrustStoreInvalid)
        );
    }

    #[tokio::test]
    async fn downloads_are_reused_within_an_operation() {
        let server = TlsServer::start(|_| HttpResponse::new(200).body("archive bytes"));
        let url = server.url("/a.tar.gz");
        let sha256 = *Digest::sha256(b"archive bytes").as_bytes();
        let home = TempDir::new();
        let cx = context(&home, &[("SSL_CERT_FILE", server.ca_file().into())]);

        let net = Net::new(&cx);
        let first = net.download(&url, None).await.expect("downloaded");
        let second = net.download(&url, None).await.expect("reused");
        let wrong = net.download(&url, Some([0; 32])).await;
        assert_eq!(&*first, b"archive bytes");
        assert_eq!(first, second);
        assert_eq!(
            wrong.map_err(|error| error.code()),
            Err(ErrorCode::DigestMismatch)
        );
        assert_eq!(server.requests().len(), 1);

        let pinned = Net::new(&cx);
        pinned
            .download(&url, Some(sha256))
            .await
            .expect("downloaded with its digest");
        let later = Net::new(&cx);
        let cached = later
            .download(&url, Some(sha256))
            .await
            .expect("from the cache");
        assert_eq!(&*cached, b"archive bytes");
        assert_eq!(server.requests().len(), 2, "the cache served the last one");
    }
}
