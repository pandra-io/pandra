//! The registry client against the in-process registry over plain HTTP, with token realms and
//! blob storage on HTTPS servers.

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use pandra_fs::{CancelToken, Dirs, EnvVars, NetworkMode};
use pandra_http::{HttpClient, HttpError, NetPolicy, RetryPolicy, TimeoutPolicy};
use pandra_oci::{
    Credential, CredentialChain, CredentialKind, CredentialSource, OciClient, OciClientError,
    RegistryHost, Session,
};
use pandra_package::{
    Descriptor, Digest, FileMode, MANIFEST_MEDIA_TYPE, MAX_OCI_MANIFEST_BYTES, OciArtifact,
    OciError, Package, PackagePath, Tree, to_canonical_vec,
};
use pandra_secrets::SecretValue;
use pandra_test_support::{
    FakeOciRegistry, HttpRequest, HttpResponse, PlainServer, RegistryAuth, TempDir, TlsServer,
    TokenRequest,
};
use serde_json::json;

pub(crate) const REPOSITORY: &str = "acme/x";

/// Whether a blob read ended as a row expects.
type Expect = fn(&Result<Vec<u8>, OciClientError>) -> bool;

/// The attempts every request gets.
const ATTEMPTS: u32 = 4;

fn artifact(name: &str) -> OciArtifact {
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": name,
        "skills": ["review"],
    }))
    .expect("manifest");
    let mut tree = Tree::new();
    for (path, contents) in [
        ("agent.json", manifest),
        (
            "skills/review/SKILL.md",
            b"---\nname: review\ndescription: Reviews code\n---\nBody\n".to_vec(),
        ),
    ] {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            contents,
            FileMode::Regular,
        )
        .expect("insert");
    }
    Package::from_tree(tree).expect("package").to_oci()
}

/// A registry on a plain HTTP server, a home for credentials, and an HTTP client trusting the
/// test certificate authority of the HTTPS servers.
pub(crate) struct Fixture {
    pub(crate) registry: FakeOciRegistry,
    pub(crate) server: PlainServer,
    _temp: TempDir,
    dirs: Dirs,
    env: EnvVars,
    http: HttpClient,
    cancel: CancelToken,
    artifact: OciArtifact,
}

impl Fixture {
    pub(crate) fn new() -> Fixture {
        let registry = FakeOciRegistry::new();
        let artifact = artifact("reviewer");
        registry.put_package(REPOSITORY, Some("1.0"), &artifact);
        let server = PlainServer::start(registry.handler());
        let temp = TempDir::new();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).expect("create home");
        let ca = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../pandra-test-support/data/tls/ca.pem");
        let env = EnvVars::from_vars([
            (OsString::from("HOME"), home.into_os_string()),
            (OsString::from("SSL_CERT_FILE"), ca.into_os_string()),
        ]);
        let dirs = Dirs::from_env(&env).expect("dirs");
        let policy = NetPolicy::from_env(&env, NetworkMode::Online).expect("a policy");
        let retry = RetryPolicy {
            attempts: ATTEMPTS,
            base_delay: Duration::ZERO,
            max_retry_after: Duration::ZERO,
        };
        let http = HttpClient::new(&policy, TimeoutPolicy::default(), retry).expect("a client");
        Fixture {
            registry,
            server,
            _temp: temp,
            dirs,
            env,
            http,
            cancel: CancelToken::new(),
            artifact,
        }
    }

    pub(crate) fn client(&self) -> OciClient<'_> {
        OciClient {
            http: &self.http,
            chain: CredentialChain {
                env: &self.env,
                dirs: &self.dirs,
                cancel: &self.cancel,
            },
            cancel: &self.cancel,
        }
    }

    fn host(&self) -> RegistryHost {
        let url = self.server.url("");
        RegistryHost::parse(url.trim_start_matches("http://")).expect("a loopback host")
    }

    pub(crate) fn session(&self) -> Session {
        Session::new(self.host())
    }

    /// Stores Pandra's own login for the registry.
    pub(crate) fn own(&self, username: &str, password: &str) {
        fs::create_dir_all(self.dirs.data_dir()).expect("create the data directory");
        let record = json!({"version": 1, "hosts": {self.host().as_str(): {"username": username, "password": password}}});
        fs::write(
            self.dirs.data_dir().join("registry-credentials.json"),
            record.to_string(),
        )
        .expect("write");
    }

    /// Writes Docker's `auths` entry for the registry and returns the file.
    fn docker_auths(&self, entry: &serde_json::Value) -> PathBuf {
        let dir = self.dirs.home().join(".docker");
        fs::create_dir_all(&dir).expect("create .docker");
        let file = dir.join("config.json");
        let config = json!({"auths": {self.host().as_str(): entry}});
        fs::write(&file, config.to_string()).expect("write");
        file
    }

    fn bearer(&self, realm: &TlsServer, identity_token: Option<&str>) {
        self.registry.set_auth(RegistryAuth::Bearer {
            realm: realm.url("/token"),
            service: "fake".to_owned(),
            username: "u".to_owned(),
            password: "p".to_owned(),
            anonymous_pull: false,
            identity_token: identity_token.map(str::to_owned),
        });
    }

    /// A Bearer registry whose realm also issues pull tokens without credentials.
    pub(crate) fn bearer_anonymous(&self, realm: &TlsServer) {
        self.registry.set_auth(RegistryAuth::Bearer {
            realm: realm.url("/token"),
            service: "fake".to_owned(),
            username: "u".to_owned(),
            password: "p".to_owned(),
            anonymous_pull: true,
            identity_token: None,
        });
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.server.requests()
    }
}

pub(crate) fn authorizations(requests: &[HttpRequest]) -> Vec<Option<String>> {
    requests
        .iter()
        .map(|request| request.header("authorization").map(str::to_owned))
        .collect()
}

pub(crate) fn basic_registry(fixture: &Fixture, username: &str, password: &str) {
    fixture.registry.set_auth(RegistryAuth::Basic {
        username: username.to_owned(),
        password: password.to_owned(),
    });
}

#[tokio::test]
async fn basic_and_bearer_flows() {
    let fixture = Fixture::new();
    basic_registry(&fixture, "u", "p");
    fixture.own("u", "p");
    let client = fixture.client();
    client
        .get_manifest(&mut fixture.session(), REPOSITORY, "1.0")
        .await
        .expect("the manifest");
    assert_eq!(
        authorizations(&fixture.requests()),
        [None, Some("Basic dTpw".to_owned())],
        "nothing before the challenge"
    );
    fixture.own("u", "wrong");
    let refused = client
        .get_manifest(&mut fixture.session(), REPOSITORY, "1.0")
        .await;
    assert!(
        matches!(
            refused,
            Err(OciClientError::Unauthorized {
                credential_source: CredentialSource::PandraFile
            })
        ),
        "{refused:?}"
    );
    assert_eq!(
        fixture.requests().len(),
        4,
        "two requests for the refused login"
    );

    let fixture = Fixture::new();
    let realm = TlsServer::start(fixture.registry.token_handler());
    fixture.bearer(&realm, None);
    fixture.own("u", "p");
    fixture
        .client()
        .get_manifest(&mut fixture.session(), REPOSITORY, "1.0")
        .await
        .expect("the manifest");
    assert_eq!(
        fixture.registry.tokens_issued(),
        [TokenRequest {
            query: "service=fake&scope=repository%3Aacme%2Fx%3Apull".to_owned(),
            basic_user: Some("u".to_owned()),
            form: None,
        }]
    );
    let sent = authorizations(&fixture.requests());
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], None);
    assert!(
        sent[1]
            .as_deref()
            .is_some_and(|value| value.starts_with("Bearer ")),
        "{sent:?}: no Basic to the API after a Bearer challenge"
    );

    let fixture = Fixture::new();
    let realm = TlsServer::start(fixture.registry.token_handler());
    fixture.bearer_anonymous(&realm);
    fixture
        .client()
        .get_manifest(&mut fixture.session(), REPOSITORY, "1.0")
        .await
        .expect("an anonymous pull");
    assert_eq!(authorizations(&realm.requests()), [None]);

    let fixture = Fixture::new();
    let realm = TlsServer::start(fixture.registry.token_handler());
    fixture.bearer(&realm, Some("rt"));
    fixture.docker_auths(&json!({"identitytoken": "rt", "username": "<token>"}));
    fixture
        .client()
        .get_manifest(&mut fixture.session(), REPOSITORY, "1.0")
        .await
        .expect("the manifest");
    let issued = fixture.registry.tokens_issued();
    assert_eq!(issued.len(), 1);
    assert_eq!(issued[0].query, "");
    assert_eq!(
        issued[0].form.as_deref(),
        Some(
            "grant_type=refresh_token&refresh_token=rt&service=fake&scope=repository%3Aacme%2Fx%3Apull&client_id=pandra"
        )
    );
}

#[tokio::test]
async fn token_answers_are_bounded() {
    // `{"token":"t","pad":"aaa…"}` of exactly `len` bytes: a valid token at any length.
    fn answer(len: usize) -> Vec<u8> {
        let head = br#"{"token":"t","pad":""#;
        let mut body = head.to_vec();
        body.resize(len - 2, b'a');
        body.extend_from_slice(b"\"}");
        body
    }
    async fn pull_with_token_answer(len: usize) -> Result<(), OciClientError> {
        let fixture = Fixture::new();
        let realm = TlsServer::start(move |_| HttpResponse::new(200).body(answer(len)));
        fixture.bearer_anonymous(&realm);
        fixture
            .client()
            .get_manifest(&mut fixture.session(), REPOSITORY, "1.0")
            .await
            .map(drop)
    }
    let limit = 64 * 1024;
    // At the bound the token is read, and refused by the registry, which did not issue it.
    let at = pull_with_token_answer(limit).await;
    assert!(
        matches!(at, Err(OciClientError::Unauthorized { .. })),
        "{at:?}"
    );
    let past = pull_with_token_answer(limit + 1).await;
    assert!(
        matches!(past, Err(OciClientError::TooLarge { what: "token", .. })),
        "{past:?}"
    );
}

#[tokio::test]
async fn tokens_are_cached_per_scope() {
    let fixture = Fixture::new();
    fixture
        .registry
        .put_package("acme/y", Some("1.0"), &fixture.artifact);
    let realm = TlsServer::start(fixture.registry.token_handler());
    fixture.bearer(&realm, None);
    fixture.own("u", "p");
    let client = fixture.client();
    let mut session = fixture.session();
    for _ in 0..2 {
        client
            .get_manifest(&mut session, REPOSITORY, "1.0")
            .await
            .expect("the manifest");
    }
    assert_eq!(fixture.registry.tokens_issued().len(), 1);
    client
        .get_manifest(&mut session, "acme/y", "1.0")
        .await
        .expect("the other repository");
    assert_eq!(fixture.registry.tokens_issued().len(), 2);
    fixture.registry.forget_tokens();
    client
        .get_manifest(&mut session, REPOSITORY, "1.0")
        .await
        .expect("a new token after the old one stopped working");
    assert_eq!(fixture.registry.tokens_issued().len(), 3);
}

#[tokio::test]
async fn rejected_credentials_never_retry_anonymously() {
    let fixture = Fixture::new();
    let realm = TlsServer::start(fixture.registry.token_handler());
    fixture.bearer_anonymous(&realm);
    let file = fixture.docker_auths(&json!({"username": "u", "password": "wrong"}));
    let refused = fixture
        .client()
        .get_manifest(&mut fixture.session(), REPOSITORY, "1.0")
        .await;
    match refused {
        Err(OciClientError::Unauthorized {
            credential_source: CredentialSource::DockerAuths { file: from },
        }) => assert_eq!(from, file),
        other => panic!("{other:?}"),
    }
    assert_eq!(fixture.registry.tokens_issued(), []);
    assert_eq!(fixture.requests().len(), 1);
    assert_eq!(
        realm.requests().len(),
        1,
        "no anonymous token request after the refusal"
    );
}

#[tokio::test]
async fn anonymous_pull_round_trip() {
    let fixture = Fixture::new();
    let client = fixture.client();
    let mut session = fixture.session();
    assert!(fixture.requests().is_empty(), "a new session sends nothing");
    let fetched = client
        .get_manifest(&mut session, REPOSITORY, "1.0")
        .await
        .expect("the manifest");
    assert_eq!(fetched.bytes, fixture.artifact.manifest_bytes());
    assert_eq!(fetched.digest, fixture.artifact.digest());
    assert_eq!(
        fetched.manifest.layer.size,
        u64::try_from(fixture.artifact.layer().len()).expect("fits")
    );
    let config = client
        .get_blob(&mut session, REPOSITORY, &fetched.manifest.config, 1 << 20)
        .await
        .expect("the config");
    assert_eq!(config, fixture.artifact.config());
    let layer = client
        .get_blob(&mut session, REPOSITORY, &fetched.manifest.layer, 1 << 20)
        .await
        .expect("the layer");
    assert_eq!(layer, fixture.artifact.layer());
    let by_digest = client
        .get_manifest(
            &mut session,
            REPOSITORY,
            &fixture.artifact.digest().to_string(),
        )
        .await
        .expect("the manifest by digest");
    assert_eq!(by_digest.bytes, fixture.artifact.manifest_bytes());
    let first = &fixture.requests()[0];
    assert_eq!(
        (first.method.as_str(), first.path.as_str()),
        ("GET", "/v2/acme/x/manifests/1.0")
    );
}

#[tokio::test]
async fn hostile_manifests_are_refused() {
    let fixture = Fixture::new();
    let client = fixture.client();
    let mut session = fixture.session();
    let manifest_response = |body: Vec<u8>| {
        HttpResponse::new(200)
            .header("Content-Type", MANIFEST_MEDIA_TYPE)
            .body(body)
    };
    let mut big = fixture.artifact.manifest_bytes().to_vec();
    big.resize(MAX_OCI_MANIFEST_BYTES + 1, b' ');
    fixture
        .registry
        .set_override("/manifests/big", manifest_response(big));
    let result = client.get_manifest(&mut session, REPOSITORY, "big").await;
    assert!(
        matches!(
            result,
            Err(OciClientError::TooLarge {
                what: "manifest",
                ..
            })
        ),
        "{result:?}"
    );

    fixture.registry.set_override(
        "/manifests/index",
        HttpResponse::new(200)
            .header(
                "Content-Type",
                "application/vnd.oci.image.index.v1+json; charset=utf-8",
            )
            .body("{}"),
    );
    match client.get_manifest(&mut session, REPOSITORY, "index").await {
        Err(OciClientError::NotAnAgentPackage { media_type }) => {
            assert_eq!(media_type, "application/vnd.oci.image.index.v1+json");
        }
        other => panic!("{other:?}"),
    }

    let mut other: serde_json::Value =
        serde_json::from_slice(fixture.artifact.manifest_bytes()).expect("JSON");
    other["artifactType"] = json!("application/vnd.other");
    fixture.registry.set_override(
        "/manifests/other",
        manifest_response(to_canonical_vec(&other).expect("canonical")),
    );
    let result = client.get_manifest(&mut session, REPOSITORY, "other").await;
    assert!(
        matches!(
            result,
            Err(OciClientError::Manifest(OciError::Field {
                field: "artifactType"
            }))
        ),
        "{result:?}"
    );

    let zeros = Digest::from_bytes([0; 32]).to_string();
    fixture.registry.set_override(
        &format!("/manifests/{zeros}"),
        manifest_response(fixture.artifact.manifest_bytes().to_vec()),
    );
    let result = client.get_manifest(&mut session, REPOSITORY, &zeros).await;
    assert!(
        matches!(result, Err(OciClientError::DigestMismatch { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn hostile_blobs_are_refused() {
    let fixture = Fixture::new();
    let client = fixture.client();
    let mut session = fixture.session();
    let fetched = client
        .get_manifest(&mut session, REPOSITORY, "1.0")
        .await
        .expect("the manifest");
    let config = fetched.manifest.config;
    let before = fixture.requests().len();
    let too_big = client
        .get_blob(&mut session, REPOSITORY, &config, config.size - 1)
        .await;
    assert!(
        matches!(too_big, Err(OciClientError::TooLarge { what: "blob", .. })),
        "{too_big:?}"
    );
    assert_eq!(
        fixture.requests().len(),
        before,
        "refused before any request"
    );

    let bytes = fixture.artifact.config().to_vec();
    let mut longer = bytes.clone();
    longer.extend_from_slice(&[b' '; 10]);
    let shorter = bytes[..bytes.len() - 1].to_vec();
    let mut wrong = bytes.clone();
    wrong[0] ^= 1;
    let path = format!("/blobs/{}", config.digest);
    let rows: [(&str, Vec<u8>, Expect); 3] = [
        ("longer", longer, |result| {
            matches!(result, Err(OciClientError::TooLarge { what: "blob", .. }))
        }),
        ("shorter", shorter, |result| {
            matches!(result, Err(OciClientError::SizeMismatch { what: "blob" }))
        }),
        ("wrong", wrong, |result| {
            matches!(result, Err(OciClientError::DigestMismatch { .. }))
        }),
    ];
    for (name, served, expected) in rows {
        fixture
            .registry
            .set_override(&path, HttpResponse::new(200).body(served));
        let result = client
            .get_blob(&mut session, REPOSITORY, &config, 1 << 20)
            .await;
        assert!(expected(&result), "{name}: {result:?}");
    }
}

#[tokio::test]
async fn redirected_blobs_carry_no_credentials() {
    let fixture = Fixture::new();
    basic_registry(&fixture, "u", "p");
    fixture.own("u", "p");
    let storage = TlsServer::start(fixture.registry.blob_handler());
    fixture.registry.set_blob_redirect(Some(storage.url("")));
    let client = fixture.client();
    let mut session = fixture.session();
    let fetched = client
        .get_manifest(&mut session, REPOSITORY, "1.0")
        .await
        .expect("the manifest");
    let layer = client
        .get_blob(&mut session, REPOSITORY, &fetched.manifest.layer, 1 << 20)
        .await
        .expect("the redirected layer");
    assert_eq!(layer, fixture.artifact.layer());
    assert_eq!(authorizations(&storage.requests()), [None]);
    let blob_request = fixture.requests().pop().expect("the blob request");
    assert_eq!(blob_request.header("authorization"), Some("Basic dTpw"));

    let foreign_realm = TlsServer::start(|_| HttpResponse::new(200).body(r#"{"token":"t"}"#));
    let challenge = format!("Bearer realm=\"{}\"", foreign_realm.url("/token"));
    let refusing =
        TlsServer::start(move |_| HttpResponse::new(401).header("WWW-Authenticate", &challenge));
    fixture.registry.set_blob_redirect(Some(refusing.url("")));
    let result = client
        .get_blob(&mut session, REPOSITORY, &fetched.manifest.layer, 1 << 20)
        .await;
    assert!(
        matches!(result, Err(OciClientError::Rejected { status: 401, .. })),
        "{result:?}"
    );
    assert!(
        foreign_realm.requests().is_empty(),
        "the redirect target's realm is never asked"
    );

    fixture
        .registry
        .set_blob_redirect(Some("http://example.invalid".to_owned()));
    let result = client
        .get_blob(&mut session, REPOSITORY, &fetched.manifest.layer, 1 << 20)
        .await;
    assert!(
        matches!(
            result,
            Err(OciClientError::Http(HttpError::InsecureRedirect))
        ),
        "{result:?}"
    );
}

#[tokio::test]
async fn errors_name_the_source() {
    let fixture = Fixture::new();
    let client = fixture.client();
    let mut session = fixture.session();
    let result = client
        .get_manifest(&mut session, REPOSITORY, "missing")
        .await;
    assert!(
        matches!(
            result,
            Err(OciClientError::NotFound {
                credential_source: CredentialSource::Anonymous
            })
        ),
        "{result:?}"
    );
    fixture
        .registry
        .set_override("/manifests/forbidden", HttpResponse::new(403));
    let result = client
        .get_manifest(&mut session, REPOSITORY, "forbidden")
        .await;
    assert!(
        matches!(result, Err(OciClientError::Denied { .. })),
        "{result:?}"
    );
    fixture
        .registry
        .set_override("/manifests/teapot", HttpResponse::new(418).body("teapot"));
    match client
        .get_manifest(&mut session, REPOSITORY, "teapot")
        .await
    {
        Err(OciClientError::Rejected { status, message }) => {
            assert_eq!((status, message.as_str()), (418, "teapot"));
        }
        other => panic!("{other:?}"),
    }
    // One byte past the kept prefix, with a tail that differs from the head.
    let mut long = vec![b'a'; 4096];
    long.push(b'b');
    fixture
        .registry
        .set_override("/manifests/long", HttpResponse::new(418).body(long));
    match client.get_manifest(&mut session, REPOSITORY, "long").await {
        Err(OciClientError::Rejected { status, message }) => {
            assert_eq!((status, message), (418, "a".repeat(4096)));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn blob_errors_name_the_source_before_content_checks() {
    let fixture = Fixture::new();
    let client = fixture.client();
    let mut session = fixture.session();
    // An 80-byte descriptor whose error answers are longer than the blob would be.
    let descriptor = Descriptor {
        media_type: "application/octet-stream".to_owned(),
        digest: Digest::sha256(b"absent"),
        size: 80,
    };
    let path = format!("/blobs/{}", descriptor.digest);
    let error_body = vec![b'e'; 100];
    let rows: [(u16, u32, Expect); 3] = [
        (403, 1, |result| {
            matches!(result, Err(OciClientError::Denied { .. }))
        }),
        (404, 1, |result| {
            matches!(result, Err(OciClientError::NotFound { .. }))
        }),
        (500, ATTEMPTS, |result| {
            matches!(result, Err(OciClientError::Unreachable { .. }))
        }),
    ];
    for (status, requests, expected) in rows {
        fixture
            .registry
            .set_override(&path, HttpResponse::new(status).body(error_body.clone()));
        let before = fixture.requests().len();
        let result = client
            .get_blob(&mut session, REPOSITORY, &descriptor, 1 << 20)
            .await;
        assert!(expected(&result), "{status}: {result:?}");
        assert_eq!(
            fixture.requests().len() - before,
            usize::try_from(requests).expect("fits"),
            "{status}"
        );
    }

    let fixture = Fixture::new();
    basic_registry(&fixture, "u", "p");
    fixture.own("u", "p");
    let result = fixture
        .client()
        .head_manifest(&mut fixture.session(), REPOSITORY, "missing")
        .await;
    assert!(
        matches!(
            result,
            Err(OciClientError::NotFound {
                credential_source: CredentialSource::PandraFile
            })
        ),
        "{result:?}"
    );
    let head = fixture
        .client()
        .head_manifest(&mut fixture.session(), REPOSITORY, "1.0")
        .await
        .expect("a known manifest");
    assert_eq!(head.digest, Some(fixture.artifact.digest()));
}

fn typed(username: &str, password: &str) -> Credential {
    Credential {
        username: username.to_owned(),
        secret: SecretValue::new(password.to_owned()),
        kind: CredentialKind::Password,
        source: CredentialSource::PandraFile,
    }
}

#[tokio::test]
async fn check_credential_uses_only_the_given_credential() {
    let fixture = Fixture::new();
    basic_registry(&fixture, "me", "tok");
    fixture.docker_auths(&json!({"username": "other", "password": "pw"}));
    let client = fixture.client();
    client
        .check_credential(&fixture.host(), typed("me", "tok"))
        .await
        .expect("accepted");
    assert_eq!(
        authorizations(&fixture.requests()),
        [None, Some("Basic bWU6dG9r".to_owned())]
    );
    let refused = client
        .check_credential(&fixture.host(), typed("me", "wrong"))
        .await;
    assert!(
        matches!(
            refused,
            Err(OciClientError::Unauthorized {
                credential_source: CredentialSource::PandraFile
            })
        ),
        "{refused:?}"
    );
    assert!(
        fixture
            .requests()
            .iter()
            .all(|request| request.path == "/v2/"
                && request.header("authorization") != Some("Basic b3RoZXI6cHc=")),
        "only /v2/, and never Docker's login"
    );

    let fixture = Fixture::new();
    fixture
        .client()
        .check_credential(&fixture.host(), typed("me", "tok"))
        .await
        .expect("a registry without a challenge");
    assert_eq!(authorizations(&fixture.requests()), [None]);

    let fixture = Fixture::new();
    let realm = TlsServer::start(fixture.registry.token_handler());
    fixture.registry.set_auth(RegistryAuth::Bearer {
        realm: realm.url("/token"),
        service: "fake".to_owned(),
        username: "me".to_owned(),
        password: "tok".to_owned(),
        anonymous_pull: false,
        identity_token: None,
    });
    fixture
        .client()
        .check_credential(&fixture.host(), typed("me", "tok"))
        .await
        .expect("accepted");
    assert_eq!(
        fixture.registry.tokens_issued(),
        [TokenRequest {
            query: "service=fake".to_owned(),
            basic_user: Some("me".to_owned()),
            form: None,
        }]
    );
}

#[tokio::test]
async fn uploads_post_and_put() {
    let fixture = Fixture::new();
    let client = fixture.client();
    let mut session = fixture.session();
    let present = fixture.artifact.config().to_vec();
    client
        .upload_blob(
            &mut session,
            REPOSITORY,
            &Digest::sha256(&present),
            &present,
        )
        .await
        .expect("a present blob");
    let methods: Vec<String> = fixture.requests().into_iter().map(|r| r.method).collect();
    assert_eq!(methods, ["HEAD"], "nothing uploaded when the blob is there");

    let fixture = Fixture::new();
    let realm = TlsServer::start(fixture.registry.token_handler());
    fixture.bearer(&realm, None);
    fixture.own("u", "p");
    let client = fixture.client();
    let mut session = fixture.session();
    let bytes = b"a new blob".to_vec();
    let digest = Digest::sha256(&bytes);
    client
        .upload_blob(&mut session, REPOSITORY, &digest, &bytes)
        .await
        .expect("uploaded");
    assert_eq!(
        fixture.registry.blob(REPOSITORY, &digest),
        Some(bytes.clone())
    );
    let put = fixture
        .requests()
        .into_iter()
        .find(|request| request.method == "PUT")
        .expect("a PUT");
    let expected_query = format!("?digest=sha256%3A{}", digest.hex());
    assert!(put.path.ends_with(&expected_query), "{}", put.path);
    assert_eq!(put.header("content-type"), Some("application/octet-stream"));
    assert!(
        put.header("authorization")
            .is_some_and(|value| value.starts_with("Bearer "))
    );
    let posts = fixture
        .requests()
        .iter()
        .filter(|request| request.method == "POST")
        .count();
    assert_eq!(posts, 1);
    assert_eq!(
        fixture.registry.tokens_issued()[0].query,
        "service=fake&scope=repository%3Aacme%2Fx%3Apull%2Cpush"
    );

    // A location on another origin gets the bytes but not the token.
    let elsewhere = TlsServer::start(|_| HttpResponse::new(201));
    fixture.registry.set_override(
        "/blobs/uploads/",
        HttpResponse::new(202).header("Location", &elsewhere.url("/upload/1")),
    );
    let other = b"another blob".to_vec();
    client
        .upload_blob(&mut session, REPOSITORY, &Digest::sha256(&other), &other)
        .await
        .expect("uploaded elsewhere");
    let received = elsewhere.requests();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].body, other);
    assert_eq!(received[0].header("authorization"), None);
}

#[tokio::test]
async fn manifests_are_put_byte_for_byte() {
    let fixture = Fixture::new();
    let client = fixture.client();
    let mut session = fixture.session();
    let bytes = fixture.artifact.manifest_bytes();
    let digest = client
        .put_manifest(&mut session, "acme/new", "1.2.0", bytes)
        .await
        .expect("put");
    assert_eq!(digest, fixture.artifact.digest());
    assert_eq!(
        fixture.registry.manifest("acme/new", "1.2.0").as_deref(),
        Some(bytes)
    );
    let put = fixture.requests().pop().expect("the PUT");
    assert_eq!(put.header("content-type"), Some(MANIFEST_MEDIA_TYPE));

    let zeros = Digest::from_bytes([0; 32]).to_string();
    fixture.registry.set_override(
        "/manifests/reserialized",
        HttpResponse::new(201).header("Docker-Content-Digest", &zeros),
    );
    let result = client
        .put_manifest(&mut session, "acme/new", "reserialized", bytes)
        .await;
    assert!(
        matches!(result, Err(OciClientError::DigestMismatch { .. })),
        "{result:?}"
    );
    fixture
        .registry
        .set_override("/manifests/big", HttpResponse::new(413).body("too big"));
    match client
        .put_manifest(&mut session, "acme/new", "big", bytes)
        .await
    {
        Err(OciClientError::Rejected { status, message }) => {
            assert_eq!((status, message.as_str()), (413, "too big"));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn identity_tokens_never_answer_basic() {
    let fixture = Fixture::new();
    basic_registry(&fixture, "<token>", "rt");
    let file = fixture.docker_auths(&json!({"identitytoken": "rt", "username": "<token>"}));
    let refused = fixture
        .client()
        .get_manifest(&mut fixture.session(), REPOSITORY, "1.0")
        .await;
    match refused {
        Err(OciClientError::Unauthorized {
            credential_source: CredentialSource::DockerAuths { file: from },
        }) => assert_eq!(from, file),
        other => panic!("{other:?}"),
    }
    assert_eq!(authorizations(&fixture.requests()), [None]);
}

#[tokio::test]
async fn redirected_blob_heads_are_followed() {
    let fixture = Fixture::new();
    basic_registry(&fixture, "u", "p");
    fixture.own("u", "p");
    let storage = TlsServer::start(|_| HttpResponse::new(200));
    let bytes = b"stored elsewhere".to_vec();
    let digest = Digest::sha256(&bytes);
    fixture.registry.set_override(
        &format!("/blobs/{digest}"),
        HttpResponse::new(307).header("Location", &storage.url("/blob")),
    );
    fixture
        .client()
        .upload_blob(&mut fixture.session(), REPOSITORY, &digest, &bytes)
        .await
        .expect("the blob is there behind a redirect");
    assert!(
        fixture
            .requests()
            .iter()
            .all(|request| request.method == "HEAD"),
        "no upload for a blob the registry has"
    );
    assert_eq!(authorizations(&storage.requests()), [None]);
}
