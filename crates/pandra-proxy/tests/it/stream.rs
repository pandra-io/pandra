//! The proxy on streams: a served stream decrypted and forwarded as the host proxy's connections
//! are, the origins it intercepts, what dropping it ends, and `dial`.

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pandra_fs::{EnvVars, NetworkMode};
use pandra_http::NetPolicy;
use pandra_protocol::{HeaderForm, LocalEndpoint};
use pandra_proxy::{
    Binding, ConnectionFailure, Origin, Placeholder, ProxyError, ProxyPlan, Scheme, StreamProxy,
    dial,
};
use pandra_secrets::SecretValue;
use pandra_test_support::{HttpResponse, TEST_CA_PEM, TlsServer, test_ca_file, test_server_config};
use rustls::pki_types::ServerName;
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::net::TcpListener;
use tokio_rustls::client::TlsStream;

use super::proxy::{PlainServer, Seen, run_env};

/// How long a test waits for what it observes before it fails.
pub(super) const WAIT: Duration = Duration::from_secs(10);

/// The address of the test upstream, which the caller of `serve` admitted for its name.
pub(super) const LOOPBACK: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

/// A proxy whose plan binds `X-API-Key` (`real-key-456`) to `origin`, with clients that trust
/// `env`'s certificate file, and the binding's placeholder.
fn proxy_for(origin: &Origin, env: &EnvVars, seen: &Arc<Seen>) -> (StreamProxy, Placeholder) {
    let mut plan = ProxyPlan::new();
    let key = plan
        .add(Binding {
            origin: origin.clone(),
            header: "X-API-Key".into(),
            form: HeaderForm::Whole,
            value: SecretValue::new("real-key-456".into()),
        })
        .expect("the binding");
    let policy = NetPolicy::from_env(env, NetworkMode::Online).expect("policy");
    let events: Arc<Seen> = Arc::clone(seen);
    let proxy = StreamProxy::try_new(plan, &policy, events).expect("proxy");
    (proxy, key)
}

/// A TLS client for `host` over `io` that trusts only the certificates of `roots` (PEM) and
/// offers `h2` before `http/1.1`.
pub(super) async fn connect(
    io: DuplexStream,
    roots: &[u8],
    host: &str,
) -> std::io::Result<TlsStream<DuplexStream>> {
    let mut store = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(roots) {
        store.add(cert.expect("PEM")).expect("a root");
    }
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("versions")
    .with_root_certificates(store)
    .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let name = ServerName::try_from(host.to_owned()).expect("a server name");
    tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, io)
        .await
}

/// Reads from `tls` until what it read holds `wanted`, and returns it as text.
pub(super) async fn read_until(tls: &mut TlsStream<DuplexStream>, wanted: &str) -> String {
    let mut read = Vec::new();
    let mut buffer = [0; 4096];
    while !String::from_utf8_lossy(&read).contains(wanted) {
        let count = tokio::time::timeout(WAIT, tls.read(&mut buffer))
            .await
            .unwrap_or_else(|_| panic!("no {wanted:?} in {:?}", String::from_utf8_lossy(&read)))
            .expect("read");
        assert_ne!(
            count,
            0,
            "the stream ended before {wanted:?}: {:?}",
            String::from_utf8_lossy(&read)
        );
        read.extend_from_slice(&buffer[..count]);
    }
    String::from_utf8(read).expect("UTF-8")
}

#[tokio::test]
async fn a_served_stream_is_decrypted_substituted_and_streamed_back() {
    let (release, held) = mpsc::channel();
    let held = Mutex::new(Some(held));
    let server = TlsServer::start(move |_| {
        let held = held.lock().unwrap_or_else(PoisonError::into_inner).take();
        HttpResponse::stalled("first part", held.expect("one request"))
    });
    let origin = Origin::from_url(&server.url("/")).expect("origin");
    let seen = Arc::new(Seen::default());
    let (proxy, key) = proxy_for(&origin, &run_env(&server.ca_file(), &[]), &seen);
    let (client_io, proxy_io) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(proxy.serve(proxy_io, origin.clone(), LOOPBACK));

    let mut tls = connect(client_io, proxy.certificate_pem().as_bytes(), "localhost")
        .await
        .expect("a client that trusts the proxy's certificate completes TLS");
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    let request = format!(
        "GET /mcp HTTP/1.1\r\nHost: {}\r\nX-API-Key: {key}\r\nX-Other: {key}\r\n\r\n",
        origin.authority()
    );
    tls.write_all(request.as_bytes()).await.expect("write");
    // The upstream holds the rest of its body, so the part that arrives was streamed.
    let response = read_until(&mut tls, "first part").await;

    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    let requests = server.requests();
    let [upstream] = requests.as_slice() else {
        panic!("one upstream request: {requests:?}");
    };
    assert_eq!(upstream.path, "/mcp");
    assert_eq!(upstream.header("x-api-key"), Some("real-key-456"));
    assert_eq!(
        upstream.header("x-other"),
        Some(key.as_str()),
        "another header keeps the placeholder"
    );
    assert_eq!(seen.list(), []);
    release.send(()).expect("release the upstream");
    drop(tls);
    tokio::time::timeout(WAIT, task)
        .await
        .expect("the served stream ends")
        .expect("task");
}

#[tokio::test]
async fn a_client_that_does_not_trust_the_proxy_fails_once_and_sends_nothing() {
    let server = TlsServer::start(|_| HttpResponse::new(200));
    let origin = Origin::from_url(&server.url("/")).expect("origin");
    let seen = Arc::new(Seen::default());
    let (proxy, _) = proxy_for(&origin, &run_env(&server.ca_file(), &[]), &seen);
    let (client_io, proxy_io) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(proxy.serve(proxy_io, origin.clone(), LOOPBACK));

    let refused = connect(client_io, TEST_CA_PEM, "localhost").await;

    assert!(
        refused.is_err(),
        "the handshake fails without the proxy's certificate"
    );
    tokio::time::timeout(WAIT, task)
        .await
        .expect("the served stream ends")
        .expect("task");
    let failures = seen.list();
    let [ConnectionFailure::Failed { origin: failed, .. }] = failures.as_slice() else {
        panic!("one failure: {failures:?}");
    };
    assert_eq!(failed, &origin);
    assert_eq!(server.requests(), []);
}

#[tokio::test]
async fn only_a_bound_origin_is_intercepted() {
    let env = EnvVars::from_vars([]);
    let bound = Origin::from_url("https://api.example.test:443").expect("origin");
    let seen = Arc::new(Seen::default());
    let (proxy, _) = proxy_for(&bound, &env, &seen);
    let policy = NetPolicy::from_env(&env, NetworkMode::Online).expect("policy");
    let empty = StreamProxy::try_new(ProxyPlan::new(), &policy, seen).expect("proxy");
    let rows = [
        ("the bound origin", "https://api.example.test:443", true),
        ("another port", "https://api.example.test:8443", false),
        ("another host", "https://other.example.test:443", false),
    ];

    for (name, url, intercepted) in rows {
        let origin = Origin::from_url(url).expect("origin");
        assert_eq!(proxy.intercepts(&origin), intercepted, "{name}");
        assert!(!empty.intercepts(&origin), "{name} with an empty plan");
    }
    assert!(proxy.intercepts_port(443));
    assert!(!proxy.intercepts_port(8443));
    assert!(!empty.intercepts_port(443));
}

/// A client's connection to `origin` at `admitted`, served by `proxy`, with TLS completed.
pub(super) async fn open_at(
    proxy: &StreamProxy,
    origin: &Origin,
    admitted: IpAddr,
) -> TlsStream<DuplexStream> {
    let (client_io, proxy_io) = tokio::io::duplex(64 * 1024);
    tokio::spawn(proxy.serve(proxy_io, origin.clone(), admitted));
    connect(client_io, proxy.certificate_pem().as_bytes(), origin.host())
        .await
        .expect("TLS")
}

/// Sends `GET path` with `headers`, each `Name: value`, on `tls`, and returns the response's
/// head; the connection stays open for a response without a body.
pub(super) async fn send(
    tls: &mut TlsStream<DuplexStream>,
    origin: &Origin,
    path: &str,
    headers: &[String],
) -> String {
    write_request(tls, origin, "GET", path, headers, "").await;
    read_until(tls, "\r\n\r\n").await
}

/// Writes a request with `headers`, each `Name: value`, and `body` on `tls`.
async fn write_request(
    tls: &mut TlsStream<DuplexStream>,
    origin: &Origin,
    method: &str,
    path: &str,
    headers: &[String],
    body: &str,
) {
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\n",
        origin.authority(),
        body.len()
    );
    for header in headers {
        request.push_str(header);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    request.push_str(body);
    tls.write_all(request.as_bytes()).await.expect("write");
}

/// Sends one request over a served connection of `proxy` to `origin` at `admitted`, and returns
/// the response's head with the connection, which stays open.
async fn request_at(
    proxy: &StreamProxy,
    origin: &Origin,
    admitted: IpAddr,
) -> (String, TlsStream<DuplexStream>) {
    let mut tls = open_at(proxy, origin, admitted).await;
    let head = send(&mut tls, origin, "/", &[]).await;
    (head, tls)
}

/// An upstream on `127.0.0.1` that answers every request with an empty 200 and keeps each
/// connection open, unlike `TlsServer`; its port, and the requests it answered.
async fn keep_alive_upstream() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    let answered = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&answered);
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(test_server_config()));
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let count = Arc::clone(&count);
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(stream).await else {
                    return;
                };
                let mut head = Vec::new();
                let mut byte = [0; 1];
                while matches!(tls.read(&mut byte).await, Ok(1)) {
                    head.push(byte[0]);
                    if head.ends_with(b"\r\n\r\n") {
                        head.clear();
                        count.fetch_add(1, Ordering::SeqCst);
                        let ok = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
                        if tls.write_all(ok).await.is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });
    (port, answered)
}

#[tokio::test]
async fn a_forwarded_request_goes_only_to_its_connection_s_admitted_address() {
    let (port, answered) = keep_alive_upstream().await;
    let origin = Origin::new(Scheme::Https, "localhost", port).expect("origin");
    let seen = Arc::new(Seen::default());
    let (proxy, _) = proxy_for(&origin, &run_env(&test_ca_file(), &[]), &seen);
    // Kept open, as the upstream keeps its connection, which a shared pool could reuse.
    let (first, _open) = request_at(&proxy, &origin, LOOPBACK).await;
    assert!(first.starts_with("HTTP/1.1 200 "), "{first}");

    // `localhost` resolves to the upstream's 127.0.0.1, but nobody listens at the admitted `::1`.
    let (second, _) = request_at(&proxy, &origin, IpAddr::V6(Ipv6Addr::LOCALHOST)).await;

    assert!(second.starts_with("HTTP/1.1 502 "), "{second}");
    assert_eq!(
        answered.load(Ordering::SeqCst),
        1,
        "only the first request was answered"
    );
    let failures = seen.list();
    assert!(
        matches!(failures.as_slice(), [ConnectionFailure::Failed { origin: failed, .. }] if *failed == origin),
        "{failures:?}"
    );
}

#[tokio::test]
async fn a_pinned_connection_never_sends_the_user_s_proxy_to_the_admitted_address() {
    // The guest's address, on the port of the user's proxy, whose host is the origin's.
    let (trap, trap_address) = listener().await;
    let (unused, nobody) = listener().await;
    drop(unused);
    // A trailing space, which reqwest's URL parser drops and an HTTP URI does not allow.
    let proxy_url = format!(
        "http://user:secret@proxy.example.test:{} ",
        trap_address.port()
    );
    let env = EnvVars::from_vars([("HTTPS_PROXY".into(), proxy_url.into())]);
    let origin = Origin::new(Scheme::Https, "proxy.example.test", nobody.port()).expect("origin");
    let seen = Arc::new(Seen::default());
    let (proxy, _) = proxy_for(&origin, &env, &seen);

    let (head, _) = request_at(&proxy, &origin, trap_address.ip()).await;

    assert!(head.starts_with("HTTP/1.1 502 "), "{head}");
    let reached = std::future::poll_fn(|cx| std::task::Poll::Ready(trap.poll_accept(cx))).await;
    assert!(
        reached.is_pending(),
        "the proxy's credentials went to the admitted address"
    );
}

#[tokio::test]
async fn a_socks_proxy_is_refused_for_a_served_stream() {
    let env = EnvVars::from_vars([("HTTPS_PROXY".into(), "socks5://127.0.0.1:1".into())]);
    let origin = Origin::from_url("https://api.example.test:8443").expect("origin");
    let seen = Arc::new(Seen::default());
    let (proxy, _) = proxy_for(&origin, &env, &seen);
    let (mut client_io, proxy_io) = tokio::io::duplex(64 * 1024);

    tokio::time::timeout(WAIT, proxy.serve(proxy_io, origin.clone(), LOOPBACK))
        .await
        .expect("served at once");

    let mut byte = [0; 1];
    assert_eq!(
        client_io.read(&mut byte).await.expect("read"),
        0,
        "the stream is closed"
    );
    assert_eq!(
        seen.list(),
        [ConnectionFailure::Failed {
            origin,
            reason:
                "a socks5:// upstream proxy cannot carry a decrypted connection; only http:// can"
                    .to_owned(),
        }]
    );
}

#[tokio::test]
async fn a_request_through_the_user_s_proxy_goes_to_the_name() {
    let origin = Origin::from_url("https://api.example.test:8443").expect("origin");
    let user_proxy = PlainServer::start();
    // Named by a host the proxy's client looks up itself, which no served connection admitted.
    let proxy_url = user_proxy.url("").replace("127.0.0.1", "localhost");
    let env = EnvVars::from_vars([("HTTPS_PROXY".into(), proxy_url.into())]);
    let seen = Arc::new(Seen::default());
    let (proxy, _) = proxy_for(&origin, &env, &seen);
    let (client_io, proxy_io) = tokio::io::duplex(64 * 1024);
    tokio::spawn(proxy.serve(proxy_io, origin.clone(), IpAddr::V6(Ipv6Addr::LOCALHOST)));
    let mut tls = connect(
        client_io,
        proxy.certificate_pem().as_bytes(),
        "api.example.test",
    )
    .await
    .expect("TLS");

    let request = format!("GET / HTTP/1.1\r\nHost: {}\r\n\r\n", origin.authority());
    tls.write_all(request.as_bytes()).await.expect("write");
    // The test proxy answers `CONNECT` and then closes, so the request itself fails.
    read_until(&mut tls, "\r\n\r\n").await;

    let lines: Vec<String> = user_proxy
        .requests()
        .into_iter()
        .map(|(line, _)| line)
        .collect();
    assert_eq!(lines, [format!("CONNECT {} HTTP/1.1", origin.authority())]);
}

#[tokio::test]
async fn dropping_the_proxy_ends_every_served_connection() {
    let server = TlsServer::start(|_| HttpResponse::new(200));
    let origin = Origin::from_url(&server.url("/")).expect("origin");
    let seen = Arc::new(Seen::default());
    let (proxy, _) = proxy_for(&origin, &run_env(&server.ca_file(), &[]), &seen);
    // One connection answered and kept open, and one whose client never starts its handshake.
    let (client_io, proxy_io) = tokio::io::duplex(64 * 1024);
    let answered = tokio::spawn(proxy.serve(proxy_io, origin.clone(), LOOPBACK));
    let mut tls = connect(client_io, proxy.certificate_pem().as_bytes(), "localhost")
        .await
        .expect("TLS");
    let request = format!("GET / HTTP/1.1\r\nHost: {}\r\n\r\n", origin.authority());
    tls.write_all(request.as_bytes()).await.expect("write");
    let response = read_until(&mut tls, "\r\n\r\n").await;
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    let (_silent_client, silent_io) = tokio::io::duplex(64 * 1024);
    let in_handshake = tokio::spawn(proxy.serve(silent_io, origin, LOOPBACK));
    tokio::task::yield_now().await;
    assert!(!answered.is_finished(), "the answered connection is open");
    assert!(!in_handshake.is_finished(), "the handshake waits");

    drop(proxy);

    for (name, task) in [("answered", answered), ("in its handshake", in_handshake)] {
        tokio::time::timeout(WAIT, task)
            .await
            .unwrap_or_else(|_| panic!("the connection {name} did not end"))
            .expect("task");
    }
    let mut byte = [0; 1];
    let read = tokio::time::timeout(WAIT, tls.read(&mut byte))
        .await
        .expect("the client sees the end");
    assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
}

/// A policy that sends https through `user_proxy`, or directly without one.
fn policy_through(user_proxy: Option<&PlainServer>) -> NetPolicy {
    let vars = user_proxy.map(|server| ("HTTPS_PROXY".into(), server.url("").into()));
    NetPolicy::from_env(&EnvVars::from_vars(vars), NetworkMode::Online).expect("policy")
}

/// A listener on loopback and its address.
async fn listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    (listener, address)
}

#[tokio::test]
async fn dial_connects_to_the_address_it_is_given() {
    let user_proxy = PlainServer::start();
    let rows = [
        (
            "no proxy, a name that does not resolve",
            None,
            Some("unresolvable.invalid"),
        ),
        ("a proxy, no name", Some(&user_proxy), None),
    ];

    for (row, through, name) in rows {
        let policy = policy_through(through);
        let (listener, address) = listener().await;

        let stream = dial(&policy, address, name, WAIT)
            .await
            .unwrap_or_else(|error| panic!("{row}: {error}"));

        let (_, peer) = tokio::time::timeout(WAIT, listener.accept())
            .await
            .unwrap_or_else(|_| panic!("{row}: the listener got no connection"))
            .expect("accepted");
        assert_eq!(peer, stream.local_addr().expect("local"), "{row}");
    }
    assert_eq!(user_proxy.requests(), [], "nothing went through the proxy");
}

#[tokio::test]
async fn dial_tunnels_a_name_through_the_user_s_proxy() {
    let user_proxy = PlainServer::start();
    let policy = policy_through(Some(&user_proxy));
    let (listener, target) = listener().await;

    dial(&policy, target, Some("api.example.test"), WAIT)
        .await
        .expect("the tunnel");

    let lines: Vec<String> = user_proxy
        .requests()
        .into_iter()
        .map(|(line, _)| line)
        .collect();
    assert_eq!(
        lines,
        [format!(
            "CONNECT api.example.test:{} HTTP/1.1",
            target.port()
        )]
    );
    // A direct connection would be queued by the time `dial` returned.
    let direct = std::future::poll_fn(|cx| std::task::Poll::Ready(listener.poll_accept(cx))).await;
    assert!(direct.is_pending(), "the target got a direct connection");
}

#[tokio::test]
async fn dial_reports_why_it_cannot_connect() {
    let user_proxy = PlainServer::start();
    // On Linux, bound and never listened on, so a connection is refused and the port stays this
    // test's, where a dropped listener's port could be taken by a test beside it. macOS leaves a
    // connection to such a port unanswered until it times out, so there the port is a dropped
    // listener's.
    #[cfg(target_os = "linux")]
    let (_unlistened, nobody) = {
        let unlistened = tokio::net::TcpSocket::new_v4().expect("a socket");
        unlistened
            .bind("127.0.0.1:0".parse().expect("an address"))
            .expect("bind");
        let nobody = unlistened.local_addr().expect("address");
        (unlistened, nobody)
    };
    #[cfg(not(target_os = "linux"))]
    let nobody = listener().await.1;
    let rows = [
        ("nobody listens", None, None, ErrorKind::ConnectionRefused),
        (
            "an empty name for the proxy",
            Some(&user_proxy),
            Some(""),
            ErrorKind::InvalidInput,
        ),
    ];

    for (row, through, name, kind) in rows {
        let policy = policy_through(through);

        let error = dial(&policy, nobody, name, WAIT).await.expect_err(row);

        assert_eq!(error.kind(), kind, "{row}: {error}");
    }
    assert_eq!(user_proxy.requests(), [], "nothing went through the proxy");
}

/// Linux queues one connection on a backlog of 0; macOS takes 0 as its default backlog.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn dial_gives_up_after_its_timeout() {
    use tokio::net::{TcpSocket, TcpStream};

    let socket = TcpSocket::new_v4().expect("a socket");
    socket
        .bind("127.0.0.1:0".parse().expect("an address"))
        .expect("bind");
    let address = socket.local_addr().expect("address");
    // A backlog of 0 queues one connection, which nobody accepts; the next one is never answered.
    let _listener = socket.listen(0).expect("listen");
    let _queued = tokio::time::timeout(WAIT, TcpStream::connect(address))
        .await
        .expect("the kernel queues the first connection")
        .expect("the queued connection");

    let error = dial(
        &policy_through(None),
        address,
        None,
        Duration::from_millis(200),
    )
    .await
    .expect_err("the connection is never answered");

    assert_eq!(error.kind(), ErrorKind::TimedOut, "{error}");
}

#[tokio::test]
async fn a_plain_origin_is_not_served_on_a_stream() {
    let origin = Origin::from_url("http://127.0.0.1:8080").expect("origin");
    let seen = Arc::new(Seen::default());
    let (proxy, _) = proxy_for(&origin, &EnvVars::from_vars([]), &seen);
    let (mut client_io, proxy_io) = tokio::io::duplex(64 * 1024);

    tokio::time::timeout(WAIT, proxy.serve(proxy_io, origin.clone(), LOOPBACK))
        .await
        .expect("served at once");

    let mut byte = [0; 1];
    assert_eq!(
        client_io.read(&mut byte).await.expect("read"),
        0,
        "the stream is closed"
    );
    assert_eq!(
        seen.list(),
        [ConnectionFailure::Failed {
            origin,
            reason: "plain http is not served on a stream".to_owned(),
        }]
    );
}

/// The port of a test server's URL.
pub(super) fn port_of(server: &TlsServer) -> u16 {
    server
        .url("")
        .rsplit(':')
        .next()
        .and_then(|port| port.parse().ok())
        .expect("a port")
}

/// A proxy of `plan` with clients that trust the test certificate authority.
fn proxy_of(plan: ProxyPlan, seen: &Arc<Seen>) -> StreamProxy {
    let policy =
        NetPolicy::from_env(&run_env(&test_ca_file(), &[]), NetworkMode::Online).expect("policy");
    let events: Arc<Seen> = Arc::clone(seen);
    StreamProxy::try_new(plan, &policy, events).expect("proxy")
}

/// A `Bearer` binding of `value` to `origin`.
fn bearer(origin: &Origin, value: &str) -> Binding {
    Binding {
        origin: origin.clone(),
        header: "authorization".into(),
        form: HeaderForm::Bearer,
        value: SecretValue::new(value.into()),
    }
}

#[tokio::test]
async fn a_value_bound_at_two_origins_is_replaced_at_both() {
    let a = TlsServer::start(|_| HttpResponse::new(200));
    let b = TlsServer::start(|_| HttpResponse::new(200));
    let a_origin = Origin::new(Scheme::Https, "localhost", port_of(&a)).expect("origin");
    let b_origin = Origin::new(Scheme::Https, "127.0.0.1", port_of(&b)).expect("origin");
    let mut plan = ProxyPlan::new();
    let p = plan.add(bearer(&a_origin, "tok")).expect("binding");
    plan.add_origin(&p, b_origin.clone())
        .expect("the second origin");
    let mut elsewhere = ProxyPlan::new();
    let foreign = elsewhere.add(bearer(&a_origin, "x")).expect("binding");
    let seen = Arc::new(Seen::default());
    let proxy = proxy_of(plan, &seen);
    // The placeholder also in a header it is not bound to, which is no misplacement at either
    // of its origins.
    let header = [
        format!("Authorization: Bearer {p}"),
        format!("X-Note: see {p}"),
    ];
    let last = |server: &TlsServer| {
        let requests = server.requests();
        let request = requests.last().expect("a request");
        request.header("authorization").expect("sent").to_owned()
    };

    let mut open_a = open_at(&proxy, &a_origin, LOOPBACK).await;
    send(&mut open_a, &a_origin, "/", &header).await;
    let mut open_b = open_at(&proxy, &b_origin, LOOPBACK).await;
    send(&mut open_b, &b_origin, "/", &header).await;
    assert_eq!(last(&a), "Bearer tok");
    assert_eq!(last(&b), "Bearer tok");
    assert_eq!(
        seen.misplaced(),
        Vec::<String>::new(),
        "the placeholder is bound at both origins"
    );

    proxy
        .replace(&p, SecretValue::new("tok2".into()))
        .expect("replace");
    // On the connections opened before the change.
    send(&mut open_a, &a_origin, "/", &header).await;
    send(&mut open_b, &b_origin, "/", &header).await;
    assert_eq!(last(&a), "Bearer tok2");
    assert_eq!(last(&b), "Bearer tok2");

    assert!(
        matches!(
            proxy.replace(&p, SecretValue::new("a\nb".into())),
            Err(ProxyError::HeaderValue { header, .. }) if header == "authorization"
        ),
        "a value the header cannot carry"
    );
    assert!(
        matches!(
            proxy.replace(&foreign, SecretValue::new("y".into())),
            Err(ProxyError::UnknownPlaceholder)
        ),
        "another plan's placeholder"
    );
    send(&mut open_a, &a_origin, "/", &header).await;
    assert_eq!(last(&a), "Bearer tok2", "a refused replace changes nothing");
}

#[tokio::test]
async fn a_401_reports_the_placeholders_its_request_carried() {
    let server = TlsServer::start(|request| match request.path.as_str() {
        "/401" => HttpResponse::new(401),
        "/403" => HttpResponse::new(403),
        _ => HttpResponse::new(200),
    });
    let origin = Origin::new(Scheme::Https, "localhost", port_of(&server)).expect("origin");
    let mut plan = ProxyPlan::new();
    let p = plan.add(bearer(&origin, "tok")).expect("binding");
    let q = plan
        .add(Binding {
            origin: origin.clone(),
            header: "x-api-key".into(),
            form: HeaderForm::Whole,
            value: SecretValue::new("key".into()),
        })
        .expect("binding");
    let seen = Arc::new(Seen::default());
    let proxy = proxy_of(plan, &seen);
    let with_p = format!("Authorization: Bearer {p}");
    let with_q = format!("X-API-Key: {q}");
    let rows = [
        (
            "P, 401",
            "/401",
            vec![with_p.clone()],
            "401",
            vec![p.clone()],
        ),
        ("P, 403", "/403", vec![with_p.clone()], "403", vec![]),
        ("P, 200", "/", vec![with_p.clone()], "200", vec![]),
        (
            "Q alone, 401",
            "/401",
            vec![with_q.clone()],
            "401",
            vec![q.clone()],
        ),
        (
            "both, 401",
            "/401",
            vec![with_p.clone(), with_q.clone()],
            "401",
            vec![p.clone(), q.clone()],
        ),
        (
            "P in two headers, 401",
            "/401",
            vec![with_p.clone(), with_p.clone()],
            "401",
            vec![p.clone()],
        ),
        ("no placeholder, 401", "/401", vec![], "401", vec![]),
    ];

    for (row, path, headers, status, rejected) in rows {
        let before = seen.rejected().len();
        let mut tls = open_at(&proxy, &origin, LOOPBACK).await;

        let head = send(&mut tls, &origin, path, &headers).await;

        assert!(
            head.starts_with(&format!("HTTP/1.1 {status} ")),
            "{row}: {head}"
        );
        assert_eq!(seen.rejected()[before..], rejected, "{row}");
    }
}

#[tokio::test]
async fn a_placeholder_redirected_to_another_origin_is_reported_there() {
    let other = TlsServer::start(|_| HttpResponse::new(200));
    let other_origin = Origin::new(Scheme::Https, "127.0.0.1", port_of(&other)).expect("origin");
    let location = format!("{other_origin}/x");
    let bound = TlsServer::start(move |_| HttpResponse::new(307).header("Location", &location));
    let bound_origin = Origin::new(Scheme::Https, "localhost", port_of(&bound)).expect("origin");
    let mut plan = ProxyPlan::new();
    let p = plan.add(bearer(&bound_origin, "tok")).expect("binding");
    plan.add(bearer(&other_origin, "its own")).expect("binding");
    let seen = Arc::new(Seen::default());
    let proxy = proxy_of(plan, &seen);
    let header = [format!("Authorization: Bearer {p}")];

    let mut tls = open_at(&proxy, &bound_origin, LOOPBACK).await;
    let head = send(&mut tls, &bound_origin, "/", &header).await;
    assert!(head.starts_with("HTTP/1.1 307 "), "{head}");
    assert_eq!(
        seen.list(),
        [ConnectionFailure::CrossOriginRedirect {
            origin: bound_origin,
            location: format!("{other_origin}/x"),
        }]
    );

    // The client follows with the placeholder, on the other origin's served connection.
    let mut tls = open_at(&proxy, &other_origin, LOOPBACK).await;
    let head = send(&mut tls, &other_origin, "/x", &header).await;

    assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
    let requests = other.requests();
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {p}").as_str()),
        "passed on unchanged"
    );
    assert_eq!(seen.misplaced(), ["127.0.0.1"]);
}

/// Sends `method path` with `body` on a connection of its own and returns the whole response,
/// head and body, once the proxy closed the connection.
async fn exchange(
    proxy: &StreamProxy,
    origin: &Origin,
    method: &str,
    path: &str,
    body: &str,
) -> String {
    let mut tls = open_at(proxy, origin, LOOPBACK).await;
    let close = ["Connection: close".to_owned()];
    write_request(&mut tls, origin, method, path, &close, body).await;
    let mut response = Vec::new();
    let read = tokio::time::timeout(WAIT, tls.read_to_end(&mut response)).await;
    // The proxy may end the TLS session without a close_notify once it answered.
    assert!(read.is_ok(), "the response did not end");
    String::from_utf8(response).expect("UTF-8")
}

/// The token endpoint of these rows, on `origin`, whose answer fills `template`.
fn endpoint(origin: &Origin, template: &'static str) -> LocalEndpoint {
    LocalEndpoint {
        origin_url: origin.to_string(),
        path: "/oauth/token",
        body_template: template,
    }
}

#[tokio::test]
async fn a_token_request_is_answered_without_the_upstream() {
    let server = TlsServer::start(|_| HttpResponse::new(200));
    let origin = Origin::new(Scheme::Https, "localhost", port_of(&server)).expect("origin");
    let mut elsewhere = ProxyPlan::new();
    let placeholder = elsewhere
        .add(bearer(&origin, "tok"))
        .expect("a placeholder");
    let mut plan = ProxyPlan::new();
    plan.answer_locally(
        endpoint(&origin, r#"{"first":"@placeholder@"}"#),
        &placeholder,
    )
    .expect("the endpoint");
    plan.answer_locally(
        endpoint(
            &origin,
            r#"{"access_token":"@placeholder@","refresh_token":"fixed","expires_in":@expires_in@,"expires_at":@expires_at_ms@}"#,
        ),
        &placeholder,
    )
    .expect("the endpoint again");
    let seen = Arc::new(Seen::default());
    let proxy = proxy_of(plan, &seen);
    assert!(
        proxy.intercepts(&origin),
        "an endpoint's origin, without a binding"
    );
    assert!(proxy.intercepts_port(origin.port()));

    let answer = exchange(
        &proxy,
        &origin,
        "POST",
        "/oauth/token?x=1",
        "grant_type=refresh_token&refresh_token=pandra-placeholder",
    )
    .await;

    let (head, body) = answer.split_once("\r\n\r\n").expect("a head");
    assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
    let head = head.to_ascii_lowercase();
    assert!(
        head.contains("\r\ncontent-type: application/json"),
        "{head}"
    );
    assert!(head.contains("\r\ncache-control: no-store"), "{head}");
    assert_eq!(
        body,
        format!(
            r#"{{"access_token":"{placeholder}","refresh_token":"fixed","expires_in":315360000,"expires_at":4102444800000}}"#
        )
    );
    assert_eq!(server.requests(), [], "nothing went upstream");
    assert_eq!(seen.list(), []);

    // The path spelled with a dot segment, which the URL sent upstream would drop.
    let answer = exchange(&proxy, &origin, "POST", "/oauth/./token", "").await;
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    assert_eq!(server.requests(), [], "nothing went upstream");

    for (method, path) in [("GET", "/oauth/token"), ("POST", "/oauth/revoke")] {
        let answer = exchange(&proxy, &origin, method, path, "").await;
        assert!(
            answer.starts_with("HTTP/1.1 200 "),
            "{method} {path}: {answer}"
        );
    }
    let forwarded: Vec<(String, String)> = server
        .requests()
        .into_iter()
        .map(|request| (request.method, request.path))
        .collect();
    assert_eq!(
        forwarded,
        [
            ("GET".to_owned(), "/oauth/token".to_owned()),
            ("POST".to_owned(), "/oauth/revoke".to_owned())
        ]
    );
}

#[tokio::test]
async fn an_upgrade_is_refused_whatever_its_target() {
    let server = TlsServer::start(|_| HttpResponse::new(200));
    let origin = Origin::new(Scheme::Https, "localhost", port_of(&server)).expect("origin");
    let mut plan = ProxyPlan::new();
    plan.add(bearer(&origin, "tok")).expect("binding");
    let seen = Arc::new(Seen::default());
    let proxy = proxy_of(plan, &seen);
    let upgrade = [
        "Connection: Upgrade".to_owned(),
        "Upgrade: websocket".to_owned(),
    ];

    for (method, target) in [("GET", "/ws"), ("OPTIONS", "*")] {
        let before = seen.list().len();
        let mut tls = open_at(&proxy, &origin, LOOPBACK).await;
        write_request(&mut tls, &origin, method, target, &upgrade, "").await;

        let head = read_until(&mut tls, "\r\n\r\n").await;

        assert!(
            head.starts_with("HTTP/1.1 501 "),
            "{method} {target}: {head}"
        );
        assert!(
            matches!(&seen.list()[before..], [ConnectionFailure::Failed { reason, .. }] if reason == "upgrade requests are not supported through the secret proxy"),
            "{method} {target}: {:?}",
            seen.list()
        );
    }
    assert_eq!(server.requests(), [], "nothing was forwarded");
}
