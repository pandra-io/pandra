//! The proxy through its public API: the token, `CONNECT` tunnels, what dropping the proxy closes,
//! substitution on planned origins, redirects, streaming, failures, and plain HTTP.

use std::ffi::OsString;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use pandra_fs::{EnvVars, NetworkMode};
use pandra_http::NetPolicy;
use pandra_protocol::HeaderForm;
use pandra_proxy::{
    Binding, ConnectionFailure, Origin, Placeholder, ProxyEvents, ProxyPlan, RunningProxy,
};
use pandra_secrets::SecretValue;
use pandra_test_support::{HttpResponse, TEST_CA_PEM, TlsServer};
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

/// What the proxy reported: failed connections, rejected placeholders, and the hosts a
/// placeholder was misplaced on.
#[derive(Default, Debug)]
pub(super) struct Seen {
    failures: Mutex<Vec<ConnectionFailure>>,
    rejected: Mutex<Vec<Placeholder>>,
    misplaced: Mutex<Vec<String>>,
}

impl ProxyEvents for Seen {
    fn connection_failed(&self, failure: ConnectionFailure) {
        locked(&self.failures).push(failure);
    }

    fn credential_rejected(&self, placeholder: &Placeholder) {
        locked(&self.rejected).push(placeholder.clone());
    }

    fn placeholder_misplaced(&self, host: &str) {
        locked(&self.misplaced).push(host.to_owned());
    }
}

fn locked<T>(list: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    list.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Seen {
    pub(super) fn list(&self) -> Vec<ConnectionFailure> {
        locked(&self.failures).clone()
    }

    /// The placeholders reported as rejected, in order.
    pub(super) fn rejected(&self) -> Vec<Placeholder> {
        locked(&self.rejected).clone()
    }

    /// The hosts reported for a misplaced placeholder, in order.
    pub(super) fn misplaced(&self) -> Vec<String> {
        locked(&self.misplaced).clone()
    }

    /// The failures once at least one arrived; the proxy's tasks run on the test's runtime.
    async fn wait(&self) -> Vec<ConnectionFailure> {
        for _ in 0..10_000 {
            let list = self.list();
            if !list.is_empty() {
                return list;
            }
            tokio::task::yield_now().await;
        }
        panic!("no failure was reported");
    }
}

/// A client through `proxy_url` trusting only `roots` (PEM), following `redirects`.
fn client_with(
    proxy_url: &str,
    roots: &[&[u8]],
    redirects: reqwest::redirect::Policy,
) -> reqwest::Client {
    let mut store = rustls::RootCertStore::empty();
    for pem in roots {
        for cert in CertificateDer::pem_slice_iter(pem) {
            store.add(cert.expect("PEM")).expect("a root");
        }
    }
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("versions")
    .with_root_certificates(store)
    .with_no_client_auth();
    reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(proxy_url).expect("proxy URL"))
        .tls_backend_preconfigured(tls)
        .redirect(redirects)
        .build()
        .expect("client")
}

fn client(proxy_url: &str, roots: &[&[u8]]) -> reqwest::Client {
    client_with(proxy_url, roots, reqwest::redirect::Policy::none())
}

/// A client that trusts the proxy's bundle, as a harness does, and `extra`.
fn trusting(proxy: &RunningProxy, extra: &[&[u8]]) -> reqwest::Client {
    trusting_with(proxy, extra, reqwest::redirect::Policy::none())
}

fn trusting_with(
    proxy: &RunningProxy,
    extra: &[&[u8]],
    redirects: reqwest::redirect::Policy,
) -> reqwest::Client {
    let bundle = proxy.launch_files().remove(0).contents;
    let mut roots: Vec<&[u8]> = vec![&bundle];
    roots.extend_from_slice(extra);
    client_with(&proxy.url(), &roots, redirects)
}

/// The run's environment: the test CA as the trusted file, plus `vars`.
pub(super) fn run_env(ca_file: &Path, vars: &[(&str, &str)]) -> EnvVars {
    EnvVars::from_vars(
        [(
            OsString::from("SSL_CERT_FILE"),
            ca_file.as_os_str().to_owned(),
        )]
        .into_iter()
        .chain(
            vars.iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value))),
        ),
    )
}

async fn start_with(
    plan: ProxyPlan,
    env: &EnvVars,
    network: NetworkMode,
    seen: &Arc<Seen>,
) -> RunningProxy {
    let policy = NetPolicy::from_env(env, network).expect("policy");
    let events: Arc<Seen> = Arc::clone(seen);
    RunningProxy::start(plan, &policy, env, events)
        .await
        .expect("proxy")
}

async fn start(plan: ProxyPlan, env: &EnvVars, seen: &Arc<Seen>) -> RunningProxy {
    start_with(plan, env, NetworkMode::Online, seen).await
}

/// A plan binding `Authorization` (Bearer `real-token-123`) and `X-API-Key` (`real-key-456`) to
/// the origin of `url`.
fn plan_for(url: &str) -> (ProxyPlan, Placeholder, Placeholder) {
    let origin = Origin::from_url(url).expect("origin");
    let mut plan = ProxyPlan::new();
    let bearer = plan
        .add(Binding {
            origin: origin.clone(),
            header: "Authorization".into(),
            form: HeaderForm::Bearer,
            value: SecretValue::new("real-token-123".into()),
        })
        .expect("bearer");
    let key = plan
        .add(Binding {
            origin,
            header: "X-API-Key".into(),
            form: HeaderForm::Whole,
            value: SecretValue::new("real-key-456".into()),
        })
        .expect("key");
    (plan, bearer, key)
}

fn port_of(url: &str) -> u16 {
    url.rsplit(':')
        .next()
        .expect("port")
        .parse()
        .expect("a port")
}

/// The response head to a raw `CONNECT` with `extra` header lines.
async fn raw_connect(port: u16, extra: &str) -> String {
    raw_request(
        port,
        &format!("CONNECT localhost:443 HTTP/1.1\r\nHost: localhost:443\r\n{extra}\r\n"),
    )
    .await
}

/// The response head, in lower case, to `request` sent as it is.
async fn raw_request(port: u16, request: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut head = Vec::new();
    let mut byte = [0; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).await.expect("read") == 0 {
            break;
        }
        head.push(byte[0]);
    }
    String::from_utf8(head).expect("UTF-8").to_ascii_lowercase()
}

#[tokio::test]
async fn connect_without_the_token_gets_407() {
    let server = TlsServer::start(|_| HttpResponse::new(200));
    let seen = Arc::new(Seen::default());
    let proxy = start(ProxyPlan::new(), &run_env(&server.ca_file(), &[]), &seen).await;
    let port = port_of(&proxy.url());

    let head = raw_connect(port, "").await;
    assert!(
        head.starts_with("http/1.1 407 proxy authentication required\r\n"),
        "{head}"
    );
    assert!(
        head.contains("proxy-authenticate: basic realm=\"pandra\"\r\n"),
        "{head}"
    );
    let head = raw_connect(port, "Proxy-Authorization: Basic d3Jvbmc=\r\n").await;
    assert!(head.starts_with("http/1.1 407 "), "a wrong token: {head}");
    // A plain request is checked the same way, before anything is forwarded.
    let head = raw_request(
        port,
        "GET http://127.0.0.1:1/x HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n",
    )
    .await;
    assert!(
        head.starts_with("http/1.1 407 ")
            && head.contains("proxy-authenticate: basic realm=\"pandra\"\r\n"),
        "a plain request without the token: {head}"
    );

    let token = proxy
        .url()
        .split_once("pandra:")
        .and_then(|(_, rest)| rest.split_once('@'))
        .map(|(token, _)| token.to_owned())
        .expect("the token in the URL");
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("pandra:{token}"));
    // Without its last base64 group, the credentials lose the token's last characters but agree
    // with every byte they keep.
    let truncated = &basic[..basic.len() - 4];
    let head = raw_connect(port, &format!("Proxy-Authorization: Basic {truncated}\r\n")).await;
    assert!(
        head.starts_with("http/1.1 407 "),
        "a token cut short: {head}"
    );
    let head = raw_connect(port, &format!("Proxy-Authorization: Basic {basic}\r\n")).await;
    assert!(head.starts_with("http/1.1 200 "), "the right token: {head}");
    assert_eq!(seen.list(), [], "a missing token is no event");
}

#[tokio::test]
async fn connect_tunnels_to_a_tls_origin_untouched() {
    let bound = TlsServer::start(|_| HttpResponse::new(200));
    let other = TlsServer::start(|_| HttpResponse::new(200).body("hello"));
    let mut plan = ProxyPlan::new();
    let origin = Origin::from_url(&bound.url("/")).expect("origin");
    let bearer = plan
        .add(Binding {
            origin: origin.clone(),
            header: "Authorization".into(),
            form: HeaderForm::Bearer,
            value: SecretValue::new("real-token".into()),
        })
        .expect("bearer");
    let key = plan
        .add(Binding {
            origin,
            header: "X-API-Key".into(),
            form: HeaderForm::Whole,
            value: SecretValue::new("real-key".into()),
        })
        .expect("key");
    let seen = Arc::new(Seen::default());
    let proxy = start(plan, &run_env(&other.ca_file(), &[]), &seen).await;

    // The client trusts only the test CA, so a TLS session the proxy opened would fail.
    let response = client(&proxy.url(), &[TEST_CA_PEM])
        .get(other.url("/x"))
        .header("Authorization", format!("Bearer {bearer}"))
        .header("X-API-Key", key.as_str())
        .send()
        .await
        .expect("tunnelled");
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.expect("body"), "hello");
    let request = &other.requests()[0];
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {bearer}").as_str())
    );
    assert_eq!(request.header("x-api-key"), Some(key.as_str()));
    assert_eq!(seen.list(), []);
}

#[tokio::test]
async fn tunnel_through_an_upstream_http_proxy() {
    let server = TlsServer::start(|_| HttpResponse::new(200));
    let ca = server.ca_file();
    let seen_b = Arc::new(Seen::default());
    let upstream = start(ProxyPlan::new(), &run_env(&ca, &[]), &seen_b).await;

    let seen = Arc::new(Seen::default());
    let proxy = start(
        ProxyPlan::new(),
        &run_env(&ca, &[("HTTPS_PROXY", &upstream.url())]),
        &seen,
    )
    .await;
    let response = client(&proxy.url(), &[TEST_CA_PEM])
        .get(server.url("/"))
        .send()
        .await
        .expect("through both proxies");
    assert_eq!(response.status(), 200);
    assert_eq!(seen.list(), []);

    // Without the upstream proxy's token, its 407 fails the tunnel.
    let without_token = format!("http://127.0.0.1:{}", port_of(&upstream.url()));
    let seen = Arc::new(Seen::default());
    let proxy = start(
        ProxyPlan::new(),
        &run_env(&ca, &[("HTTPS_PROXY", &without_token)]),
        &seen,
    )
    .await;
    let result = client(&proxy.url(), &[TEST_CA_PEM])
        .get(server.url("/"))
        .send()
        .await;
    assert!(result.is_err(), "{result:?}");
    match seen.list().as_slice() {
        [ConnectionFailure::Failed { reason, .. }] => assert!(reason.contains("407"), "{reason}"),
        other => panic!("one failure: {other:?}"),
    }

    let seen = Arc::new(Seen::default());
    let proxy = start(
        ProxyPlan::new(),
        &run_env(&ca, &[("HTTPS_PROXY", "socks5://127.0.0.1:1")]),
        &seen,
    )
    .await;
    let result = client(&proxy.url(), &[TEST_CA_PEM])
        .get(server.url("/"))
        .send()
        .await;
    assert!(result.is_err(), "{result:?}");
    match seen.list().as_slice() {
        [ConnectionFailure::Failed { reason, .. }] => assert_eq!(
            reason,
            "a socks5:// upstream proxy cannot carry a tunnel through Pandra's secret proxy; only http:// can"
        ),
        other => panic!("one failure: {other:?}"),
    }
}

#[tokio::test]
async fn tunnel_failure_is_reported() {
    let server = TlsServer::start(|_| HttpResponse::new(200));
    let seen = Arc::new(Seen::default());
    let proxy = start(ProxyPlan::new(), &run_env(&server.ca_file(), &[]), &seen).await;
    let result = client(&proxy.url(), &[TEST_CA_PEM])
        .get("https://127.0.0.1:1/")
        .send()
        .await;
    assert!(result.is_err(), "{result:?}");
    match seen.list().as_slice() {
        [ConnectionFailure::Failed { origin, .. }] => {
            assert_eq!(origin.to_string(), "https://127.0.0.1:1");
        }
        other => panic!("one failure: {other:?}"),
    }
}

#[tokio::test]
async fn dropping_the_proxy_closes_the_listener() {
    let server = TlsServer::start(|_| HttpResponse::new(200));
    let seen = Arc::new(Seen::default());
    let proxy = start(ProxyPlan::new(), &run_env(&server.ca_file(), &[]), &seen).await;
    let port = port_of(&proxy.url());
    TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("listening while the proxy lives");
    drop(proxy);
    for _ in 0..10_000 {
        match TcpStream::connect(("127.0.0.1", port)).await {
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => return,
            _ => tokio::task::yield_now().await,
        }
    }
    panic!("the listener still accepts after the drop");
}

#[tokio::test]
async fn substituted_origin_receives_the_values() {
    // Offline models an offline invocation: forwarding does not enforce it.
    for network in [NetworkMode::Online, NetworkMode::Offline] {
        let server = TlsServer::start(|_| HttpResponse::new(200));
        let (plan, bearer, key) = plan_for(&server.url("/"));
        let seen = Arc::new(Seen::default());
        let proxy = start_with(plan, &run_env(&server.ca_file(), &[]), network, &seen).await;
        let response = trusting(&proxy, &[])
            .get(server.url("/mcp"))
            .header("Authorization", format!("Bearer {bearer}"))
            .header("X-API-Key", key.as_str())
            .header("X-Other", key.as_str())
            .send()
            .await
            .expect("through the proxy");
        assert_eq!(response.status(), 200, "{network:?}");
        let request = &server.requests()[0];
        assert_eq!(request.path, "/mcp");
        assert_eq!(
            request.header("authorization"),
            Some("Bearer real-token-123")
        );
        assert_eq!(request.header("x-api-key"), Some("real-key-456"));
        assert_eq!(request.header("x-other"), Some(key.as_str()));
        let host = server.url("").trim_start_matches("https://").to_owned();
        assert_eq!(request.header("host"), Some(host.as_str()));
        assert_eq!(seen.list(), [], "{network:?}");
    }
}

#[tokio::test]
async fn redirects_go_back_to_the_client() {
    let b = TlsServer::start(|_| HttpResponse::new(200));
    let b_url = b.url("/x");
    let a = TlsServer::start(move |request| match request.path.as_str() {
        "/old" => HttpResponse::new(307).header("Location", "/new"),
        "/away" => HttpResponse::new(307).header("Location", &b_url),
        _ => HttpResponse::new(200),
    });
    let (plan, bearer, key) = plan_for(&a.url("/"));
    let seen = Arc::new(Seen::default());
    let proxy = start(plan, &run_env(&a.ca_file(), &[]), &seen).await;
    let follow = trusting_with(
        &proxy,
        &[TEST_CA_PEM],
        reqwest::redirect::Policy::limited(5),
    );

    let response = follow
        .get(a.url("/old"))
        .header("Authorization", format!("Bearer {bearer}"))
        .send()
        .await
        .expect("same origin");
    assert_eq!(response.status(), 200);
    let requests = a.requests();
    assert_eq!(requests[1].path, "/new");
    assert_eq!(
        requests[1].header("authorization"),
        Some("Bearer real-token-123")
    );
    assert_eq!(seen.list(), []);

    let response = follow
        .get(a.url("/away"))
        .header("Authorization", format!("Bearer {bearer}"))
        .header("X-API-Key", key.as_str())
        .send()
        .await
        .expect("another origin");
    assert_eq!(response.status(), 200);
    let at_b = &b.requests()[0];
    // reqwest drops Authorization on a cross-origin redirect; the custom header keeps only the
    // placeholder, never the value.
    assert_eq!(at_b.header("authorization"), None);
    assert_eq!(at_b.header("x-api-key"), Some(key.as_str()));
    let b_port = b.url("").rsplit(':').next().expect("port").to_owned();
    assert_eq!(
        seen.list(),
        [ConnectionFailure::CrossOriginRedirect {
            origin: Origin::from_url(&a.url("/")).expect("origin"),
            location: format!("https://localhost:{b_port}/x"),
        }]
    );
}

#[tokio::test]
async fn responses_stream_as_they_arrive() {
    let server = TlsServer::start(|_| HttpResponse::endless());
    let (plan, _, _) = plan_for(&server.url("/"));
    let seen = Arc::new(Seen::default());
    let proxy = start(plan, &run_env(&server.ca_file(), &[]), &seen).await;
    let mut response = trusting(&proxy, &[])
        .get(server.url("/events"))
        .send()
        .await
        .expect("the head arrives before the body ends");
    let chunk = tokio::time::timeout(Duration::from_secs(1), response.chunk())
        .await
        .expect("the first chunk arrives while the body goes on")
        .expect("a chunk")
        .expect("not the end");
    assert!(!chunk.is_empty() && chunk.iter().all(|byte| *byte == 0));
}

#[tokio::test]
async fn upstream_failure_is_502_and_reported() {
    let ca = TlsServer::start(|_| HttpResponse::new(200)).ca_file();
    let (plan, _, _) = plan_for("https://localhost:1/");
    let seen = Arc::new(Seen::default());
    let proxy = start(plan, &run_env(&ca, &[]), &seen).await;
    let response = trusting(&proxy, &[])
        .get("https://localhost:1/x")
        .send()
        .await
        .expect("an answer from the proxy");
    assert_eq!(response.status(), 502);
    match seen.list().as_slice() {
        [ConnectionFailure::Failed { origin, .. }] => {
            assert_eq!(origin.to_string(), "https://localhost:1");
        }
        other => panic!("one failure: {other:?}"),
    }
}

#[tokio::test]
async fn a_client_without_the_run_ca_fails_only_substituted_origins() {
    let bound = TlsServer::start(|_| HttpResponse::new(200));
    let other = TlsServer::start(|_| HttpResponse::new(200));
    let (plan, _, _) = plan_for(&bound.url("/"));
    let seen = Arc::new(Seen::default());
    let proxy = start(plan, &run_env(&bound.ca_file(), &[]), &seen).await;
    let without = client(&proxy.url(), &[TEST_CA_PEM]);
    let result = without.get(bound.url("/")).send().await;
    assert!(result.is_err(), "{result:?}");
    match seen.wait().await.as_slice() {
        [ConnectionFailure::Failed { origin, reason }] => {
            assert_eq!(origin, &Origin::from_url(&bound.url("/")).expect("origin"));
            assert!(
                reason.starts_with("the harness did not complete TLS"),
                "{reason}"
            );
        }
        other => panic!("one failure: {other:?}"),
    }
    let response = without.get(other.url("/")).send().await.expect("tunnelled");
    assert_eq!(response.status(), 200);
    assert!(
        bound.requests().is_empty(),
        "nothing reached the bound origin"
    );
}

/// A request line and its headers, names in lower case.
pub(super) type Recorded = (String, Vec<(String, String)>);

/// A plain HTTP server on loopback that records each request's line and headers and answers 200
/// (or a response of the test's choosing); it also serves as an upstream proxy, which receives the
/// absolute-form request line.
pub(super) struct PlainServer {
    port: u16,
    seen: Arc<Mutex<Vec<Recorded>>>,
}

/// The answer of a plain server that only says yes.
const PLAIN_OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

impl PlainServer {
    pub(super) fn start() -> Self {
        Self::answering(PLAIN_OK.to_owned())
    }

    fn answering(response: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                reader.read_line(&mut line).expect("request line");
                let mut headers = Vec::new();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).expect("header");
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
                    }
                }
                shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((line.trim_end().to_owned(), headers));
                let _ = stream.write_all(response.as_bytes());
            }
        });
        Self { port, seen }
    }

    pub(super) fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    pub(super) fn requests(&self) -> Vec<Recorded> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// One bound and one unbound plain request through a proxy started with `env`.
async fn plain_requests(env: &EnvVars) -> (PlainServer, PlainServer, Placeholder) {
    let bound = PlainServer::start();
    let unbound = PlainServer::start();
    let mut plan = ProxyPlan::new();
    let key = plan
        .add(Binding {
            origin: Origin::from_url(&bound.url("/")).expect("origin"),
            header: "X-API-Key".into(),
            form: HeaderForm::Whole,
            value: SecretValue::new("real-key-456".into()),
        })
        .expect("binding");
    let seen = Arc::new(Seen::default());
    let proxy = start(plan, env, &seen).await;
    let harness = client(&proxy.url(), &[]);
    for url in [bound.url("/mcp"), unbound.url("/other")] {
        let response = harness
            .get(url)
            .header("X-API-Key", key.as_str())
            .send()
            .await
            .expect("forwarded");
        assert_eq!(response.status(), 200, "the plain request was answered");
    }
    assert_eq!(seen.list(), [], "no failure");
    (bound, unbound, key)
}

#[tokio::test]
async fn loopback_http_origin_is_substituted() {
    let ca = TlsServer::start(|_| HttpResponse::new(200)).ca_file();

    let (bound, unbound, key) = plain_requests(&run_env(&ca, &[])).await;
    let (line, headers) = &bound.requests()[0];
    assert_eq!(line, "GET /mcp HTTP/1.1");
    assert_eq!(header(headers, "x-api-key"), Some("real-key-456"));
    assert_eq!(header(headers, "proxy-authorization"), None);
    let (line, headers) = &unbound.requests()[0];
    assert_eq!(line, "GET /other HTTP/1.1");
    assert_eq!(header(headers, "x-api-key"), Some(key.as_str()));
    assert_eq!(header(headers, "proxy-authorization"), None);

    // With the user's HTTP_PROXY, the bound origin is still reached directly, and only the
    // unbound request goes through the user's proxy, with the placeholder.
    let user_proxy = PlainServer::start();
    let (bound, unbound, key) =
        plain_requests(&run_env(&ca, &[("HTTP_PROXY", &user_proxy.url(""))])).await;
    let (_, headers) = &bound.requests()[0];
    assert_eq!(header(headers, "x-api-key"), Some("real-key-456"));
    assert!(unbound.requests().is_empty(), "the user's proxy answered");
    let through = user_proxy.requests();
    assert_eq!(through.len(), 1, "{through:?}");
    let (line, headers) = &through[0];
    assert_eq!(line, &format!("GET {} HTTP/1.1", unbound.url("/other")));
    assert_eq!(header(headers, "x-api-key"), Some(key.as_str()));
    assert_eq!(header(headers, "proxy-authorization"), None);
}

#[tokio::test]
async fn upgrade_requests_are_refused() {
    let server = TlsServer::start(|_| HttpResponse::new(200));
    let (plan, _, _) = plan_for(&server.url("/"));
    let seen = Arc::new(Seen::default());
    let proxy = start(plan, &run_env(&server.ca_file(), &[]), &seen).await;
    let response = trusting(&proxy, &[])
        .get(server.url("/ws"))
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .send()
        .await
        .expect("an answer from the proxy");
    assert_eq!(response.status(), 501);
    match seen.list().as_slice() {
        [ConnectionFailure::Failed { reason, .. }] => assert_eq!(
            reason,
            "upgrade requests are not supported through the secret proxy"
        ),
        other => panic!("one failure: {other:?}"),
    }
    assert!(server.requests().is_empty(), "nothing was forwarded");
}

#[tokio::test]
async fn redirects_of_unbound_plain_requests_are_not_reported() {
    let ca = TlsServer::start(|_| HttpResponse::new(200)).ca_file();
    let away = PlainServer::answering(
        "HTTP/1.1 302 Found\r\nLocation: https://elsewhere.example/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_owned(),
    );
    let seen = Arc::new(Seen::default());
    let proxy = start(ProxyPlan::new(), &run_env(&ca, &[]), &seen).await;
    let response = client(&proxy.url(), &[])
        .get(away.url("/"))
        .send()
        .await
        .expect("forwarded");
    assert_eq!(response.status(), 302, "the redirect reaches the client");
    assert_eq!(
        seen.list(),
        [],
        "no secret was bound, so nothing to warn about"
    );
}

#[tokio::test]
async fn an_oversized_upstream_proxy_answer_fails_the_tunnel() {
    let server = TlsServer::start(|_| HttpResponse::new(200));
    // A `200` whose head is 8193 bytes, one past the bound, blank line included.
    let head_start = "HTTP/1.1 200 OK\r\nX-Pad: ";
    let head_end = "\r\n\r\n";
    let padding = "a".repeat(8193 - head_start.len() - head_end.len());
    let upstream = PlainServer::answering(format!("{head_start}{padding}{head_end}"));
    let seen = Arc::new(Seen::default());
    let proxy = start(
        ProxyPlan::new(),
        &run_env(&server.ca_file(), &[("HTTPS_PROXY", &upstream.url(""))]),
        &seen,
    )
    .await;
    let result = client(&proxy.url(), &[TEST_CA_PEM])
        .get(server.url("/"))
        .send()
        .await;
    assert!(result.is_err(), "{result:?}");
    match seen.list().as_slice() {
        [ConnectionFailure::Failed { reason, .. }] => {
            assert_eq!(reason, "upstream proxy sent an oversized response");
        }
        other => panic!("one failure: {other:?}"),
    }
    assert!(server.requests().is_empty(), "nothing reached the origin");
}
