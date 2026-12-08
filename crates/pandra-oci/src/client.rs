//! The registry client: manifests and blobs read as exact, bounded, verified bytes, and the
//! credential check `auth login` makes.

use pandra_fs::CancelToken;
use pandra_http::{HttpClient, Method, Redirects, Response};
use pandra_package::{
    Descriptor, Digest, MANIFEST_MEDIA_TYPE, MAX_OCI_MANIFEST_BYTES, OciManifest, parse_manifest,
};
use url::Url;

use crate::auth::{
    Actions, AuthState, Login, RequestParts, Scope, lossy_prefix, send_authorized, too_large,
};
use crate::{Credential, CredentialChain, CredentialSource, OciClientError, RegistryHost, Scheme};

/// The most of an error answer kept for a message.
pub const MAX_ERROR_BODY: u64 = 4 * 1024;

/// What `Accept` asks a registry for when reading a package's manifest.
pub(crate) const MANIFEST_ACCEPT: &str =
    "application/vnd.oci.image.manifest.v1+json, application/vnd.oci.image.index.v1+json";

/// A registry and how it is reached.
#[derive(Debug, Clone)]
pub struct Registry {
    host: RegistryHost,
    scheme: Scheme,
}

impl Registry {
    /// Plain HTTP for a loopback registry, HTTPS for every other one, chosen from the host alone.
    pub(crate) fn new(host: RegistryHost) -> Registry {
        let scheme = if host.is_loopback() {
            Scheme::Http
        } else {
            Scheme::Https
        };
        Registry { host, scheme }
    }

    /// The registry's host.
    pub fn host(&self) -> &RegistryHost {
        &self.host
    }

    /// How it is reached.
    pub fn scheme(&self) -> Scheme {
        self.scheme
    }

    pub(crate) fn api_base(&self) -> String {
        self.host.api_base(self.scheme)
    }

    /// The API URL of `path`, which starts with `/v2/`.
    pub(crate) fn url(&self, path: &str) -> Url {
        Url::parse(&format!("{}{path}", self.api_base())).expect("an API path joins to a URL")
    }
}

/// One operation's view of one registry: its login and tokens. It is used by one caller at a
/// time, so it is borrowed mutably and holds no lock.
#[derive(Debug)]
pub struct Session {
    pub(crate) registry: Registry,
    pub(crate) auth: AuthState,
}

impl Session {
    /// A session for `host`; nothing is sent until the first request.
    pub fn new(host: RegistryHost) -> Session {
        Session {
            registry: Registry::new(host),
            auth: AuthState::new(Login::Unresolved),
        }
    }

    /// The registry.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }
}

/// Pandra's registry client: every request goes through `http`, with credentials from `chain`.
#[derive(Debug, Clone, Copy)]
pub struct OciClient<'a> {
    /// The HTTP client, with the operation's network policy.
    pub http: &'a HttpClient,
    /// Where credentials come from.
    pub chain: CredentialChain<'a>,
    /// Cancels requests and helpers.
    pub cancel: &'a CancelToken,
}

/// What a `HEAD` of a manifest says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestHead {
    /// The `Docker-Content-Digest` the registry announced, when it sent a valid one.
    pub digest: Option<Digest>,
}

/// A manifest as the registry served it.
#[derive(Debug)]
pub struct FetchedManifest {
    /// The bytes, never re-serialized.
    pub bytes: Vec<u8>,
    /// The SHA-256 of the bytes, the package's digest.
    pub digest: Digest,
    /// The parsed manifest.
    pub manifest: OciManifest,
}

impl OciClient<'_> {
    /// Asks for the digest `reference`, a tag or digest, names now.
    ///
    /// # Errors
    ///
    /// [`OciClientError`] for a status other than 200, naming the login used, and for failures
    /// below HTTP.
    pub async fn head_manifest(
        &self,
        session: &mut Session,
        repository: &str,
        reference: &str,
    ) -> Result<ManifestHead, OciClientError> {
        let url = session
            .registry
            .url(&format!("/v2/{repository}/manifests/{reference}"));
        let response = self
            .read(
                session,
                repository,
                url,
                Method::Head,
                MAX_ERROR_BODY,
                Redirects::None,
                MANIFEST_ACCEPT,
            )
            .await?;
        if response.status != 200 {
            return Err(status_error(&response, session.auth.source()));
        }
        Ok(ManifestHead {
            digest: response
                .header("docker-content-digest")
                .and_then(|value| value.parse().ok()),
        })
    }

    /// Reads the manifest `reference` names, at most [`MAX_OCI_MANIFEST_BYTES`]; a digest
    /// reference must match the bytes.
    ///
    /// # Errors
    ///
    /// [`OciClientError::TooLarge`], [`OciClientError::NotAnAgentPackage`] for an index or another
    /// media type, [`OciClientError::DigestMismatch`], [`OciClientError::Manifest`], and the status
    /// and transport errors of [`OciClient::head_manifest`].
    ///
    /// # Panics
    ///
    /// Never: the manifest bound fits `u64`.
    pub async fn get_manifest(
        &self,
        session: &mut Session,
        repository: &str,
        reference: &str,
    ) -> Result<FetchedManifest, OciClientError> {
        let max = u64::try_from(MAX_OCI_MANIFEST_BYTES).expect("the manifest limit fits u64");
        let url = session
            .registry
            .url(&format!("/v2/{repository}/manifests/{reference}"));
        let response = self
            .read(
                session,
                repository,
                url,
                Method::Get,
                max,
                Redirects::None,
                MANIFEST_ACCEPT,
            )
            .await
            .map_err(too_large("manifest", max))?;
        if response.status != 200 {
            return Err(status_error(&response, session.auth.source()));
        }
        let media_type = response
            .header("content-type")
            .map_or_default(|value| value.split(';').next().unwrap_or_default().trim());
        if media_type != MANIFEST_MEDIA_TYPE {
            return Err(OciClientError::NotAnAgentPackage {
                media_type: media_type.to_owned(),
            });
        }
        let bytes = response.body;
        let digest = Digest::sha256(&bytes);
        if let Ok(expected) = reference.parse::<Digest>()
            && expected != digest
        {
            return Err(OciClientError::DigestMismatch {
                expected,
                actual: digest,
            });
        }
        let manifest = parse_manifest(&bytes).map_err(OciClientError::Manifest)?;
        Ok(FetchedManifest {
            bytes,
            digest,
            manifest,
        })
    }

    /// Reads the blob `descriptor` names, refused before any request when its size is over
    /// `max`, and checked against the descriptor's size and digest.
    ///
    /// # Errors
    ///
    /// [`OciClientError::TooLarge`], [`OciClientError::SizeMismatch`],
    /// [`OciClientError::DigestMismatch`], and the status and transport errors of
    /// [`OciClient::head_manifest`].
    ///
    /// # Panics
    ///
    /// Never: a body's length fits `u64`.
    pub async fn get_blob(
        &self,
        session: &mut Session,
        repository: &str,
        descriptor: &Descriptor,
        max: u64,
    ) -> Result<Vec<u8>, OciClientError> {
        if descriptor.size > max {
            return Err(OciClientError::TooLarge {
                what: "blob",
                size: descriptor.size,
                max,
            });
        }
        let url = session
            .registry
            .url(&format!("/v2/{repository}/blobs/{}", descriptor.digest));
        let response = self
            .read(
                session,
                repository,
                url,
                Method::Get,
                descriptor.size,
                Redirects::Follow,
                MANIFEST_ACCEPT,
            )
            .await
            .map_err(too_large("blob", descriptor.size))?;
        if response.status != 200 {
            return Err(status_error(&response, session.auth.source()));
        }
        let body = response.body;
        if u64::try_from(body.len()).expect("a body length fits u64") != descriptor.size {
            return Err(OciClientError::SizeMismatch { what: "blob" });
        }
        let actual = Digest::sha256(&body);
        if actual != descriptor.digest {
            return Err(OciClientError::DigestMismatch {
                expected: descriptor.digest,
                actual,
            });
        }
        Ok(body)
    }

    /// Checks `credential` with the registry: `GET /v2/`, answering its challenge with this
    /// credential only. A registry that answers without a challenge receives no credential, and
    /// the check passes.
    ///
    /// # Errors
    ///
    /// [`OciClientError::Unauthorized`] or [`OciClientError::Denied`] naming the credential's
    /// source, other status errors, and failures below HTTP.
    pub async fn check_credential(
        &self,
        host: &RegistryHost,
        credential: Credential,
    ) -> Result<(), OciClientError> {
        let mut session = Session {
            registry: Registry::new(host.clone()),
            auth: AuthState::new(Login::Found(credential)),
        };
        let credential_source = session.auth.source();
        let request = RequestParts::get(session.registry.url("/v2/"));
        let response = send_authorized(self, &mut session, None, request).await?;
        match response.status {
            200 => Ok(()),
            _ => Err(status_error(&response, credential_source)),
        }
    }

    /// Whether the repository has the blob `digest`.
    async fn blob_exists(
        &self,
        session: &mut Session,
        repository: &str,
        digest: &Digest,
    ) -> Result<bool, OciClientError> {
        let url = session
            .registry
            .url(&format!("/v2/{repository}/blobs/{digest}"));
        let request = RequestParts {
            method: Method::Head,
            // Registries on cloud storage redirect blob HEADs as they do GETs.
            redirects: Redirects::Follow,
            ..RequestParts::get(url)
        };
        let response =
            send_authorized(self, session, Some(push_scope(repository)), request).await?;
        match response.status {
            200 => Ok(true),
            404 => Ok(false),
            _ => Err(status_error(&response, session.auth.source())),
        }
    }

    /// Uploads `bytes` as the blob `digest` unless the repository has it: one `POST`, then one
    /// monolithic `PUT` to the location the registry gives, with the token only when that location
    /// is on the registry's own origin.
    ///
    /// # Errors
    ///
    /// [`OciClientError::Rejected`] for a 4xx the upload gets, with the registry's message, and
    /// the status and transport errors of [`OciClient::head_manifest`].
    pub async fn upload_blob(
        &self,
        session: &mut Session,
        repository: &str,
        digest: &Digest,
        bytes: &[u8],
    ) -> Result<(), OciClientError> {
        if self.blob_exists(session, repository, digest).await? {
            return Ok(());
        }
        let start = session
            .registry
            .url(&format!("/v2/{repository}/blobs/uploads/"));
        let request = RequestParts {
            method: Method::Post,
            headers: &[("Content-Length", "0")],
            ..RequestParts::get(start.clone())
        };
        let response =
            send_authorized(self, session, Some(push_scope(repository)), request).await?;
        if response.status != 202 {
            return Err(status_error(&response, session.auth.source()));
        }
        let mut location = response
            .header("location")
            .and_then(|location| start.join(location).ok())
            .ok_or_else(|| OciClientError::Rejected {
                status: 202,
                message: "upload without a location".to_owned(),
            })?;
        // An HTTPS registry cannot send the bytes to plain HTTP, such as a loopback service.
        if location.scheme() != "https" && session.registry.scheme == Scheme::Https {
            return Err(OciClientError::Rejected {
                status: 202,
                message: "upload location is not https".to_owned(),
            });
        }
        location
            .query_pairs_mut()
            .append_pair("digest", &digest.to_string());
        // `send_authorized` sends no credential to a location on another origin.
        let request = RequestParts {
            method: Method::Put,
            headers: &[("Content-Type", "application/octet-stream")],
            body: Some(bytes),
            ..RequestParts::get(location)
        };
        let response =
            send_authorized(self, session, Some(push_scope(repository)), request).await?;
        match response.status {
            201 | 204 => Ok(()),
            _ => Err(write_error(&response, session.auth.source())),
        }
    }

    /// Puts `bytes` as the manifest `tag`, exactly as given; a registry that announces another
    /// digest re-serialized it, which is refused.
    ///
    /// # Errors
    ///
    /// [`OciClientError::DigestMismatch`], [`OciClientError::Rejected`] for a 4xx with the
    /// registry's message, and the status and transport errors of [`OciClient::head_manifest`].
    pub async fn put_manifest(
        &self,
        session: &mut Session,
        repository: &str,
        tag: &str,
        bytes: &[u8],
    ) -> Result<Digest, OciClientError> {
        let url = session
            .registry
            .url(&format!("/v2/{repository}/manifests/{tag}"));
        let request = RequestParts {
            method: Method::Put,
            headers: &[("Content-Type", MANIFEST_MEDIA_TYPE)],
            body: Some(bytes),
            ..RequestParts::get(url)
        };
        let response =
            send_authorized(self, session, Some(push_scope(repository)), request).await?;
        if !matches!(response.status, 200..=202) {
            return Err(write_error(&response, session.auth.source()));
        }
        let digest = Digest::sha256(bytes);
        if let Some(actual) = response
            .header("docker-content-digest")
            .and_then(|value| value.parse::<Digest>().ok())
            && actual != digest
        {
            return Err(OciClientError::DigestMismatch {
                expected: digest,
                actual,
            });
        }
        Ok(digest)
    }

    /// A pull request to `url` with `accept` as its `Accept` header.
    #[expect(
        clippy::too_many_arguments,
        reason = "one request's parts, each a different choice of its callers"
    )]
    pub(crate) async fn read(
        &self,
        session: &mut Session,
        repository: &str,
        url: Url,
        method: Method,
        max_body: u64,
        redirects: Redirects,
        accept: &str,
    ) -> Result<Response, OciClientError> {
        let request = RequestParts {
            method,
            headers: &[("Accept", accept)],
            max_body,
            redirects,
            ..RequestParts::get(url)
        };
        send_authorized(self, session, Some(pull_scope(repository)), request).await
    }
}

/// The scope of a read of `repository`.
pub(crate) fn pull_scope(repository: &str) -> Scope {
    Scope {
        repository: repository.to_owned(),
        actions: Actions::Pull,
    }
}

/// The scope of a write to `repository`.
fn push_scope(repository: &str) -> Scope {
    Scope {
        repository: repository.to_owned(),
        actions: Actions::PullPush,
    }
}

/// The error for a write's status: a 4xx keeps the registry's message.
fn write_error(response: &Response, credential_source: CredentialSource) -> OciClientError {
    match response.status {
        status @ 400..=499 => OciClientError::Rejected {
            status,
            message: lossy_prefix(&response.body),
        },
        _ => status_error(response, credential_source),
    }
}

/// The error for a status that is not the one asked for.
pub(crate) fn status_error(
    response: &Response,
    credential_source: CredentialSource,
) -> OciClientError {
    match response.status {
        401 => OciClientError::Unauthorized { credential_source },
        403 => OciClientError::Denied { credential_source },
        404 => OciClientError::NotFound { credential_source },
        status @ (429 | 500..=599) => OciClientError::Unreachable {
            reason: format!("HTTP {status}"),
        },
        status => OciClientError::Rejected {
            status,
            message: lossy_prefix(&response.body),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use pandra_fs::{Dirs, EnvVars, NetworkMode};
    use pandra_http::{NetPolicy, RetryPolicy, TimeoutPolicy};
    use pandra_test_support::{FakeOciRegistry, HttpResponse, PlainServer, TempDir, TlsServer};

    use super::*;

    // Every loopback registry is plain HTTP, so only a session built here can stand for an
    // HTTPS registry, served on loopback for the test.
    #[tokio::test]
    async fn https_registries_cannot_send_uploads_to_plain_http() {
        let local = PlainServer::start(|_| HttpResponse::new(201));
        let registry = FakeOciRegistry::new();
        registry.set_override(
            "/blobs/uploads/",
            HttpResponse::new(202).header("Location", &local.url("/upload/1")),
        );
        let server = TlsServer::start(registry.handler());
        let temp = TempDir::new();
        let ca = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../pandra-test-support/data/tls/ca.pem");
        let env = EnvVars::from_vars([
            (OsString::from("HOME"), temp.path().as_os_str().to_owned()),
            (OsString::from("SSL_CERT_FILE"), ca.into_os_string()),
        ]);
        let dirs = Dirs::from_env(&env).expect("dirs");
        let policy = NetPolicy::from_env(&env, NetworkMode::Online).expect("a policy");
        let http = HttpClient::new(&policy, TimeoutPolicy::default(), RetryPolicy::default())
            .expect("a client");
        let cancel = CancelToken::new();
        let client = OciClient {
            http: &http,
            chain: CredentialChain {
                env: &env,
                dirs: &dirs,
                cancel: &cancel,
            },
            cancel: &cancel,
        };
        let host = server.url("").trim_start_matches("https://").to_owned();
        let mut session = Session {
            registry: Registry {
                host: RegistryHost::parse(&host).expect("a host"),
                scheme: Scheme::Https,
            },
            auth: AuthState::new(Login::Anonymous),
        };
        let bytes = b"package bytes";
        let result = client
            .upload_blob(&mut session, "acme/x", &Digest::sha256(bytes), bytes)
            .await;
        match result {
            Err(OciClientError::Rejected { status, message }) => {
                assert_eq!(
                    (status, message.as_str()),
                    (202, "upload location is not https")
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(
            local.requests().is_empty(),
            "nothing reached the loopback service"
        );
    }
}
