//! An in-process OCI registry: handlers for [`PlainServer`](crate::PlainServer) and
//! [`TlsServer`](crate::TlsServer) that serve manifests and blobs as exact bytes, take uploads,
//! answer authentication challenges, issue tokens at a realm, and redirect blobs to another
//! server, with switches for the hostile answers a client must refuse.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use pandra_package::{Digest, MANIFEST_MEDIA_TYPE, OciArtifact};
use serde_json::json;

use crate::fake_registry::decode;
use crate::{HttpRequest, HttpResponse};

/// The media type of an OCI image manifest.
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";

/// The media type of an OCI image configuration.
const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";

/// The media type of a gzipped layer.
const OCI_GZIP: &str = "application/vnd.oci.image.layer.v1.tar+gzip";

/// How the fake registry authenticates requests under `/v2/`.
#[derive(Debug, Clone, Default)]
pub enum RegistryAuth {
    /// Every request passes.
    #[default]
    Anonymous,
    /// Requests need `Authorization: Basic` with these credentials.
    Basic {
        /// The user name.
        username: String,
        /// The password.
        password: String,
    },
    /// Requests need a token from the realm, which issues one for these credentials.
    Bearer {
        /// The realm the challenge names, the URL of [`FakeOciRegistry::token_handler`]'s server.
        realm: String,
        /// The `service` the challenge names.
        service: String,
        /// The user name the realm accepts.
        username: String,
        /// The password the realm accepts.
        password: String,
        /// Whether the realm issues pull tokens without credentials.
        anonymous_pull: bool,
        /// The refresh token the realm accepts in a `POST`.
        identity_token: Option<String>,
    },
}

/// One token the realm issued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenRequest {
    /// The query of the token request, as sent.
    pub query: String,
    /// The user name of the Basic credentials it carried.
    pub basic_user: Option<String>,
    /// The form body of a `POST`, as sent.
    pub form: Option<String>,
}

#[derive(Debug, Default)]
struct State {
    auth: RegistryAuth,
    /// By repository and reference (a tag or `sha256:<hex>`): the media type and the bytes.
    manifests: HashMap<(String, String), (String, Vec<u8>)>,
    /// By repository and digest.
    blobs: HashMap<(String, String), Vec<u8>>,
    blob_redirect: Option<String>,
    overrides: Vec<(String, HttpResponse)>,
    /// The scopes each live token was issued for, and whether it was issued anonymously.
    tokens: HashMap<String, (Vec<String>, bool)>,
    issued: Vec<TokenRequest>,
    counter: u64,
}

/// The fake OCI registry; clones share its state.
#[derive(Debug, Clone, Default)]
pub struct FakeOciRegistry(Arc<Mutex<State>>);

impl FakeOciRegistry {
    /// An empty registry that lets everyone in.
    pub fn new() -> FakeOciRegistry {
        FakeOciRegistry::default()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The registry, for [`PlainServer::start`](crate::PlainServer::start).
    pub fn handler(&self) -> impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static {
        let registry = self.clone();
        move |request| registry.answer(request)
    }

    /// The token realm, for [`TlsServer::start`](crate::TlsServer::start).
    pub fn token_handler(&self) -> impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static {
        let registry = self.clone();
        move |request| registry.issue(request)
    }

    /// Serves `/blobs/<digest>` without authentication, as the target of
    /// [`set_blob_redirect`](Self::set_blob_redirect).
    pub fn blob_handler(&self) -> impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static {
        let registry = self.clone();
        move |request| {
            let state = registry.state();
            let digest = request.path.strip_prefix("/blobs/").unwrap_or_default();
            state
                .blobs
                .iter()
                .find(|((_, key), _)| key == digest)
                .map_or_else(
                    || HttpResponse::new(404),
                    |(_, bytes)| {
                        HttpResponse::new(200)
                            .header("Content-Type", "application/octet-stream")
                            .body(bytes.clone())
                    },
                )
        }
    }

    /// Stores the artifact's manifest bytes exactly, under its digest and `tag`, and its blobs.
    pub fn put_package(&self, repository: &str, tag: Option<&str>, artifact: &OciArtifact) {
        let mut state = self.state();
        let digest = artifact.digest().to_string();
        let manifest = (
            MANIFEST_MEDIA_TYPE.to_owned(),
            artifact.manifest_bytes().to_vec(),
        );
        if let Some(tag) = tag {
            state
                .manifests
                .insert((repository.to_owned(), tag.to_owned()), manifest.clone());
        }
        state
            .manifests
            .insert((repository.to_owned(), digest), manifest);
        for blob in [artifact.config(), artifact.layer()] {
            state.blobs.insert(
                (repository.to_owned(), Digest::sha256(blob).to_string()),
                blob.to_vec(),
            );
        }
    }

    /// Stores `bytes` exactly as a manifest of `media_type`, under `reference` (a tag or a
    /// digest) and under its own digest, which it returns.
    pub fn put_manifest(
        &self,
        repository: &str,
        reference: &str,
        media_type: &str,
        bytes: &[u8],
    ) -> Digest {
        let digest = Digest::sha256(bytes);
        let mut state = self.state();
        for key in [reference.to_owned(), digest.to_string()] {
            state.manifests.insert(
                (repository.to_owned(), key),
                (media_type.to_owned(), bytes.to_vec()),
            );
        }
        digest
    }

    /// Stores an arm64 Linux image of `layers` (uncompressed tars, each stored gzipped) in
    /// `repository` under `tag`, with `config` for its configuration's other fields, and returns
    /// its digest and its layers' digests.
    ///
    /// # Panics
    ///
    /// When `config` is not a JSON object.
    pub fn put_image(
        &self,
        repository: &str,
        tag: &str,
        layers: &[Vec<u8>],
        config: serde_json::Value,
    ) -> (Digest, Vec<Digest>) {
        let mut descriptors = Vec::new();
        let mut digests = Vec::new();
        let mut diff_ids = Vec::new();
        for layer in layers {
            let blob = crate::gzip(layer);
            let digest = self.put_blob(repository, &blob);
            descriptors.push(
                json!({"mediaType": OCI_GZIP, "digest": digest.to_string(), "size": blob.len()}),
            );
            digests.push(digest);
            diff_ids.push(Digest::sha256(layer).to_string());
        }
        let mut config = config;
        config["architecture"] = json!("arm64");
        config["os"] = json!("linux");
        config["rootfs"] = json!({"type": "layers", "diff_ids": diff_ids});
        let config = serde_json::to_vec(&config).expect("JSON");
        let config_digest = self.put_blob(repository, &config);
        let manifest = serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "mediaType": OCI_MANIFEST,
            "config": {"mediaType": OCI_CONFIG, "digest": config_digest.to_string(), "size": config.len()},
            "layers": descriptors,
        }))
        .expect("JSON");
        let digest = self.put_manifest(repository, tag, OCI_MANIFEST, &manifest);
        (digest, digests)
    }

    /// Stores `bytes` as a blob of `repository` and returns its digest.
    pub fn put_blob(&self, repository: &str, bytes: &[u8]) -> Digest {
        let digest = Digest::sha256(bytes);
        self.state()
            .blobs
            .insert((repository.to_owned(), digest.to_string()), bytes.to_vec());
        digest
    }

    /// The manifest stored under `reference`, a tag or `sha256:<hex>`.
    pub fn manifest(&self, repository: &str, reference: &str) -> Option<Vec<u8>> {
        self.state()
            .manifests
            .get(&(repository.to_owned(), reference.to_owned()))
            .map(|(_, bytes)| bytes.clone())
    }

    /// The blob stored under `digest`.
    pub fn blob(&self, repository: &str, digest: &Digest) -> Option<Vec<u8>> {
        self.state()
            .blobs
            .get(&(repository.to_owned(), digest.to_string()))
            .cloned()
    }

    /// Changes how requests are authenticated.
    pub fn set_auth(&self, auth: RegistryAuth) {
        self.state().auth = auth;
    }

    /// Makes blob `GET`s answer 307 to `<base_url>/blobs/<digest>`, or stops doing so.
    pub fn set_blob_redirect(&self, base_url: Option<String>) {
        self.state().blob_redirect = base_url;
    }

    /// Answers every request whose path, query included, ends with `path_suffix` with
    /// `response`, before authentication.
    pub fn set_override(&self, path_suffix: &str, response: HttpResponse) {
        self.state()
            .overrides
            .push((path_suffix.to_owned(), response));
    }

    /// Stops accepting every token issued so far, as a registry does once they expire.
    pub fn forget_tokens(&self) {
        self.state().tokens.clear();
    }

    /// Every token the realm issued, in order.
    pub fn tokens_issued(&self) -> Vec<TokenRequest> {
        self.state().issued.clone()
    }

    fn answer(&self, request: &HttpRequest) -> HttpResponse {
        let mut state = self.state();
        if let Some((_, response)) = state
            .overrides
            .iter()
            .rev()
            .find(|(suffix, _)| request.path.ends_with(suffix.as_str()))
        {
            return response.clone();
        }
        let (path, _) = request.path_and_query();
        let Some(rest) = path.strip_prefix("/v2/") else {
            return HttpResponse::new(404);
        };
        let route = Route::of(rest);
        let push = if matches!(request.method.as_str(), "GET" | "HEAD") {
            Access::Pull
        } else {
            Access::Push
        };
        if let Some(refused) = state.authenticate(request, route.repository(), push) {
            return refused;
        }
        let head = request.method == "HEAD";
        match (request.method.as_str(), route) {
            ("GET", Route::Root) => HttpResponse::new(200).body("{}"),
            ("GET" | "HEAD", Route::Manifest(name, reference)) => {
                state.serve_manifest(name, reference, &request.method)
            }
            ("GET" | "HEAD", Route::Blob(name, digest)) => {
                let Some(bytes) = state.blobs.get(&(name.to_owned(), digest.to_owned())) else {
                    return HttpResponse::new(404);
                };
                if !head && let Some(base) = &state.blob_redirect {
                    return HttpResponse::new(307)
                        .header("Location", &format!("{base}/blobs/{digest}"));
                }
                let response =
                    HttpResponse::new(200).header("Content-Type", "application/octet-stream");
                if head {
                    response
                } else {
                    response.body(bytes.clone())
                }
            }
            ("POST", Route::Uploads(name)) => {
                state.counter += 1;
                let id = format!("{:016x}", state.counter);
                HttpResponse::new(202)
                    .header("Location", &format!("/v2/{name}/blobs/uploads/{id}"))
                    .header("Docker-Upload-UUID", &id)
            }
            ("PUT", Route::Upload(name)) => {
                let digest = request.query_param("digest").map_or_default(decode);
                if Digest::sha256(&request.body).to_string() != digest {
                    return HttpResponse::json(
                        400,
                        &json!({"errors": [{"code": "DIGEST_INVALID"}]}),
                    );
                }
                state
                    .blobs
                    .insert((name.to_owned(), digest.clone()), request.body.clone());
                HttpResponse::new(201).header("Location", &format!("/v2/{name}/blobs/{digest}"))
            }
            ("PUT", Route::Manifest(name, tag)) => {
                let digest = Digest::sha256(&request.body).to_string();
                let media_type = request
                    .header("content-type")
                    .unwrap_or(MANIFEST_MEDIA_TYPE)
                    .to_owned();
                for reference in [tag.to_owned(), digest.clone()] {
                    state.manifests.insert(
                        (name.to_owned(), reference),
                        (media_type.clone(), request.body.clone()),
                    );
                }
                HttpResponse::new(201).header("Docker-Content-Digest", &digest)
            }
            _ => HttpResponse::new(404),
        }
    }

    fn issue(&self, request: &HttpRequest) -> HttpResponse {
        let mut state = self.state();
        let RegistryAuth::Bearer {
            username,
            password,
            anonymous_pull,
            identity_token,
            ..
        } = state.auth.clone()
        else {
            return HttpResponse::new(401);
        };
        let (_, query) = request.path_and_query();
        let query = query.to_owned();
        let form =
            (request.method == "POST").then(|| String::from_utf8_lossy(&request.body).into_owned());
        let fields = form.as_deref().unwrap_or(&query);
        let scopes: Vec<String> = fields
            .split('&')
            .filter_map(|pair| pair.strip_prefix("scope="))
            .flat_map(|scope| {
                decode(&scope.replace('+', " "))
                    .split(' ')
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect();
        let authorization = request.header("authorization");
        let (accepted, basic_user, anonymous) = match (request.method.as_str(), authorization) {
            ("GET", Some(value)) => (
                value == basic(&username, &password),
                Some(username.clone()),
                false,
            ),
            ("GET", None) => (anonymous_pull, None, true),
            ("POST", _) => {
                let refresh = fields
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("refresh_token="))
                    .map(decode);
                let grant = fields
                    .split('&')
                    .any(|pair| pair == "grant_type=refresh_token");
                (
                    grant && identity_token.is_some() && refresh == identity_token,
                    None,
                    false,
                )
            }
            _ => (false, None, false),
        };
        if !accepted {
            return HttpResponse::new(401);
        }
        state.counter += 1;
        let token = format!("{:016x}", state.counter.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        state.tokens.insert(token.clone(), (scopes, anonymous));
        state.issued.push(TokenRequest {
            query,
            basic_user,
            form,
        });
        // Written by hand: `HttpResponse::json` would sort the keys.
        HttpResponse::new(200)
            .header("Content-Type", "application/json")
            .body(format!(r#"{{"token":"{token}","expires_in":300}}"#))
    }
}

impl State {
    /// The manifest under `reference`, without its bytes for a `HEAD`.
    fn serve_manifest(&self, name: &str, reference: &str, method: &str) -> HttpResponse {
        match self.manifests.get(&(name.to_owned(), reference.to_owned())) {
            None => HttpResponse::json(404, &json!({"errors": [{"code": "MANIFEST_UNKNOWN"}]})),
            Some((media_type, bytes)) => {
                let response = HttpResponse::new(200)
                    .header("Content-Type", media_type)
                    .header("Docker-Content-Digest", &Digest::sha256(bytes).to_string());
                if method == "HEAD" {
                    response
                } else {
                    response.body(bytes.clone())
                }
            }
        }
    }

    /// The answer that refuses `request`, or `None` when it may go on.
    fn authenticate(
        &self,
        request: &HttpRequest,
        repository: Option<&str>,
        access: Access,
    ) -> Option<HttpResponse> {
        let push = access == Access::Push;
        let authorization = request.header("authorization");
        match &self.auth {
            RegistryAuth::Anonymous => None,
            RegistryAuth::Basic { username, password } => (authorization
                != Some(basic(username, password).as_str()))
            .then(|| HttpResponse::new(401).header("WWW-Authenticate", "Basic realm=\"fake\"")),
            RegistryAuth::Bearer { realm, service, .. } => {
                let actions = if push { "pull,push" } else { "pull" };
                let challenge = || {
                    let mut value = format!("Bearer realm=\"{realm}\",service=\"{service}\"");
                    if let Some(name) = repository {
                        write!(value, ",scope=\"repository:{name}:{actions}\"")
                            .expect("writing to a String cannot fail");
                    }
                    HttpResponse::new(401).header("WWW-Authenticate", &value)
                };
                let Some((scopes, anonymous)) = authorization
                    .and_then(|value| value.strip_prefix("Bearer "))
                    .and_then(|token| self.tokens.get(token))
                else {
                    return Some(challenge());
                };
                if push && *anonymous {
                    return Some(HttpResponse::new(403));
                }
                let name = repository?;
                let covered = scopes.iter().any(|scope| {
                    scope
                        .strip_prefix("repository:")
                        .and_then(|rest| rest.rsplit_once(':'))
                        .is_some_and(|(scoped, granted)| {
                            scoped == name && (!push || granted.split(',').any(|a| a == "push"))
                        })
                });
                (!covered).then(challenge)
            }
        }
    }
}

/// What a request does to a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    Pull,
    Push,
}

/// The API path after `/v2/`.
#[derive(Debug, Clone, Copy)]
enum Route<'a> {
    Root,
    Manifest(&'a str, &'a str),
    Blob(&'a str, &'a str),
    Uploads(&'a str),
    Upload(&'a str),
    Other,
}

impl<'a> Route<'a> {
    fn of(rest: &'a str) -> Route<'a> {
        if rest.is_empty() {
            return Route::Root;
        }
        if let Some(name) = rest.strip_suffix("/blobs/uploads/") {
            return Route::Uploads(name);
        }
        if let Some((name, _)) = rest.rsplit_once("/blobs/uploads/") {
            return Route::Upload(name);
        }
        if let Some((name, reference)) = rest.rsplit_once("/manifests/") {
            return Route::Manifest(name, reference);
        }
        if let Some((name, digest)) = rest.rsplit_once("/blobs/") {
            return Route::Blob(name, digest);
        }
        Route::Other
    }

    fn repository(self) -> Option<&'a str> {
        match self {
            Route::Manifest(name, _)
            | Route::Blob(name, _)
            | Route::Uploads(name)
            | Route::Upload(name) => Some(name),
            Route::Root | Route::Other => None,
        }
    }
}

/// `Basic <base64 of username:password>`.
fn basic(username: &str, password: &str) -> String {
    format!(
        "Basic {}",
        STANDARD.encode(format!("{username}:{password}"))
    )
}
