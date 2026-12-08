//! In-process HTTPS and plain HTTP servers for tests, over rustls on std threads.
//!
//! They speak just enough HTTP/1.1 for Pandra's client and for `git`: one request per connection,
//! a body only by `Content-Length`, and `Connection: close` after each response. Its certificate
//! is the committed `data/tls/server.pem`, issued by the test certificate authority in
//! `data/tls/ca.pem`, which tests name in the snapshot (`SSL_CERT_FILE`, `GIT_SSL_CAINFO`).

use std::fmt::Write as _;
use std::io::{self, BufRead as _, BufReader, Read as _};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::thread;

use rustls_pki_types::pem::PemObject as _;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// The test certificate authority, PEM.
pub const TEST_CA_PEM: &[u8] = include_bytes!("../data/tls/ca.pem");

/// The server certificate `TlsServer` presents, for `localhost` and `127.0.0.1`, PEM.
pub const TEST_SERVER_CERT_PEM: &[u8] = include_bytes!("../data/tls/server.pem");

/// The server certificate's private key, PEM.
const TEST_SERVER_KEY_PEM: &[u8] = include_bytes!("../data/tls/server-key.pem");

/// The most a request's head (request line and headers) may take.
const MAX_HEAD_BYTES: u64 = 64 * 1024;

/// The size of each zero chunk of [`HttpResponse::endless`].
const ENDLESS_CHUNK_BYTES: usize = 16 * 1024;

/// A request as the server read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    /// The method, such as `GET`.
    pub method: String,
    /// The path with its query.
    pub path: String,
    /// The headers in order, names in lower case.
    pub headers: Vec<(String, String)>,
    /// The body, empty without `Content-Length`.
    pub body: Vec<u8>,
}

impl HttpRequest {
    /// The value of the first header named `name`, compared in ASCII lower case.
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }

    /// The path without its query, and the query, empty when there is none.
    pub fn path_and_query(&self) -> (&str, &str) {
        self.path.split_once('?').unwrap_or((&self.path, ""))
    }

    /// The value of the first query parameter named `name`, as sent (not percent-decoded).
    pub fn query_param(&self, name: &str) -> Option<&str> {
        let (_, query) = self.path_and_query();
        query.split('&').find_map(|pair| {
            pair.split_once('=')
                .filter(|(key, _)| *key == name)
                .map(|(_, value)| value)
        })
    }
}

/// A response for the server to send.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Body,
}

#[derive(Debug, Clone)]
enum Body {
    Bytes(Vec<u8>),
    Stalled(Vec<u8>, Arc<Mutex<mpsc::Receiver<()>>>),
    Endless,
}

impl HttpResponse {
    /// A response with `status`, no headers, and an empty body.
    pub fn new(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Body::Bytes(Vec::new()),
        }
    }

    /// A response with `status` and the JSON document `body`, typed `application/json`.
    pub fn json(status: u16, body: &serde_json::Value) -> Self {
        Self::new(status)
            .header("Content-Type", "application/json")
            .body(body.to_string())
    }

    /// The status code, for a server that logs what it answered.
    pub fn status(&self) -> u16 {
        self.status
    }

    /// Sets the status, such as that of a [`HttpResponse::stalled`] answer.
    #[must_use]
    pub fn with_status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    /// Adds the header `name: value`.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    /// Sets the body, sent with `Content-Length`.
    #[must_use]
    pub fn body(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.body = Body::Bytes(bytes.into());
        self
    }

    /// Sends a partial body, then waits for the channel before closing the connection.
    pub fn stalled(bytes: impl Into<Vec<u8>>, release: mpsc::Receiver<()>) -> Self {
        Self {
            body: Body::Stalled(bytes.into(), Arc::new(Mutex::new(release))),
            ..Self::new(200)
        }
    }

    /// Status 200 with a chunked body of zeros that ends only when the client disconnects.
    pub fn endless() -> Self {
        Self {
            body: Body::Endless,
            ..Self::new(200)
        }
    }
}

type Handler = dyn Fn(&HttpRequest) -> HttpResponse + Send + Sync;

/// An HTTPS server on `127.0.0.1` with a port of its own, serving each connection on a thread.
///
/// Dropping it stops accepting connections; connections already accepted finish on their own.
#[derive(Debug)]
pub struct TlsServer {
    listener: Listener,
}

impl TlsServer {
    /// Starts a server that answers every request with `handler`.
    ///
    /// # Panics
    ///
    /// When the listener cannot be bound or the test certificates cannot be loaded.
    pub fn start(handler: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static) -> Self {
        let config = Arc::new(test_server_config());
        let listener = listen(handler, move |stream, handler, requests| {
            let connection =
                rustls::ServerConnection::new(Arc::clone(&config)).map_err(io::Error::other)?;
            let mut tls = rustls::StreamOwned::new(connection, stream);
            exchange(&mut tls, handler, requests)?;
            tls.conn.send_close_notify();
            io::Write::flush(&mut tls)?;
            tls.sock.shutdown(Shutdown::Write)
        });
        Self { listener }
    }

    /// Starts a server that answers every request with `handler` under a certificate for each of
    /// `names`, which [`named_ca_pem`] signed, so that a client reaches it by a name of the test's
    /// choosing at `127.0.0.1` and [`port`](Self::port).
    ///
    /// # Panics
    ///
    /// When the listener cannot be bound or the certificate cannot be made.
    pub fn start_named(
        names: &[&str],
        handler: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
    ) -> Self {
        let config = Arc::new(named_server_config(names));
        let listener = listen(handler, move |stream, handler, requests| {
            let connection =
                rustls::ServerConnection::new(Arc::clone(&config)).map_err(io::Error::other)?;
            let mut tls = rustls::StreamOwned::new(connection, stream);
            exchange(&mut tls, handler, requests)?;
            tls.conn.send_close_notify();
            io::Write::flush(&mut tls)?;
            tls.sock.shutdown(Shutdown::Write)
        });
        Self { listener }
    }

    /// `https://localhost:<port><path>`.
    pub fn url(&self, path: &str) -> String {
        format!("https://localhost:{}{path}", self.listener.port)
    }

    /// The port the server listens on at `127.0.0.1`.
    pub fn port(&self) -> u16 {
        self.listener.port
    }

    /// The absolute path of the test certificate authority's PEM file, which signed the
    /// certificate of [`start`](Self::start); [`named_ca_pem`] signed that of
    /// [`start_named`](Self::start_named).
    pub fn ca_file(&self) -> PathBuf {
        test_ca_file()
    }

    /// Every request so far, in the order they were read, each recorded before its handler ran.
    pub fn requests(&self) -> Vec<HttpRequest> {
        self.listener.requests()
    }
}

/// The absolute path of the test certificate authority's PEM file, [`TEST_CA_PEM`].
pub fn test_ca_file() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/tls/ca.pem")
}

/// The configuration of a TLS server for `localhost` and `127.0.0.1` with the committed
/// certificate, which [`TEST_CA_PEM`] signed, for a server a test runs itself.
///
/// # Panics
///
/// When the committed certificate and key cannot be loaded.
pub fn test_server_config() -> rustls::ServerConfig {
    let certs = CertificateDer::pem_slice_iter(TEST_SERVER_CERT_PEM)
        .collect::<Result<Vec<_>, _>>()
        .expect("the committed server certificate is PEM");
    let key = PrivateKeyDer::from_pem_slice(TEST_SERVER_KEY_PEM)
        .expect("the committed server key is PEM");
    rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default versions")
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("the committed certificate and key match")
}

/// The certificate authority of [`TlsServer::start_named`], made once per process.
struct NamedCa {
    issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
    pem: String,
}

fn named_ca() -> &'static NamedCa {
    static CA: OnceLock<NamedCa> = OnceLock::new();
    CA.get_or_init(|| {
        let mut params =
            rcgen::CertificateParams::new(Vec::<String>::new()).expect("parameters without names");
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Pandra Named Test CA");
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::CrlSign,
        ];
        let key = rcgen::KeyPair::generate().expect("a key");
        let cert = params
            .self_signed(&key)
            .expect("the authority's certificate");
        NamedCa {
            pem: pem_of(cert.der()),
            issuer: rcgen::Issuer::new(params, key),
        }
    })
}

/// The certificate authority that signs the certificates of [`TlsServer::start_named`], made the
/// first time a test needs it, PEM.
pub fn named_ca_pem() -> &'static str {
    &named_ca().pem
}

/// A certificate as one PEM block ending in a line end.
fn pem_of(der: &[u8]) -> String {
    use base64::Engine as _;
    let text = base64::engine::general_purpose::STANDARD.encode(der);
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in text.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}

/// The configuration of a TLS server whose certificate, signed by [`named_ca_pem`], names each of
/// `names`.
fn named_server_config(names: &[&str]) -> rustls::ServerConfig {
    let ca = named_ca();
    let mut params = rcgen::CertificateParams::new(
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>(),
    )
    .expect("parameters for the names");
    params.is_ca = rcgen::IsCa::NoCa;
    params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    params.use_authority_key_identifier_extension = true;
    let key = rcgen::KeyPair::generate().expect("a key");
    let cert = params
        .signed_by(&key, &ca.issuer)
        .expect("the server's certificate");
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key)
        .expect("the certificate and key match")
}

/// Sends `request`, one HTTP/1.1 request, over TLS on `io` to `server_name`, trusting only the
/// certificates of `roots` (PEM) and offering `http/1.1`, and returns the response's head and
/// body, read as far as its `Content-Length`, or until the server closed without one; the client
/// then closes first, as a client that keeps its connections does. An IP address as
/// `server_name` sends no server name.
///
/// # Errors
///
/// The handshake's error, such as a certificate no root signed, and the connection's.
///
/// # Panics
///
/// When `roots` holds no certificate or `server_name` is no name.
pub async fn tls_exchange<S>(
    io: S,
    roots: &[u8],
    server_name: &str,
    request: &str,
) -> io::Result<String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut store = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(roots) {
        store.add(cert.expect("PEM")).expect("a root");
    }
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("ring supports the default versions")
    .with_root_certificates(store)
    .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let name =
        rustls_pki_types::ServerName::try_from(server_name.to_owned()).expect("a server name");
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, io)
        .await?;
    tls.write_all(request.as_bytes()).await?;
    tls.flush().await?;
    let mut read = Vec::new();
    let mut chunk = vec![0; 16 * 1024];
    loop {
        if let Some(whole) = response_length(&read)
            && read.len() >= whole
        {
            read.truncate(whole);
            break;
        }
        match tls.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => read.extend_from_slice(&chunk[..n]),
            // A peer that closes without TLS's close message has still sent its whole answer.
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof && !read.is_empty() => break,
            Err(error) => return Err(error),
        }
    }
    Ok(String::from_utf8_lossy(&read).into_owned())
}

/// The length of the response whose start `read` holds, head and body, once its head is whole and
/// names a `Content-Length`.
fn response_length(read: &[u8]) -> Option<usize> {
    let end = read.windows(4).position(|window| window == b"\r\n\r\n")? + 4;
    let head = std::str::from_utf8(&read[..end]).ok()?;
    head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())?
            .map(|body| end + body)
    })
}

/// What a server keeps: its port, the requests it read, and the flag that stops it on drop.
#[derive(Debug)]
struct Listener {
    port: u16,
    requests: Arc<Mutex<Vec<HttpRequest>>>,
    stopped: Arc<AtomicBool>,
}

impl Listener {
    fn requests(&self) -> Vec<HttpRequest> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        // Wakes the accept loop so it sees the flag.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// Binds a loopback listener and serves each connection on a thread with `serve`.
fn listen(
    handler: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
    serve: impl Fn(TcpStream, &Handler, &Mutex<Vec<HttpRequest>>) -> io::Result<()>
    + Send
    + Sync
    + 'static,
) -> Listener {
    let listener = TcpListener::bind("127.0.0.1:0").expect("cannot bind the test server");
    let port = listener
        .local_addr()
        .expect("the listener has an address")
        .port();
    let handler: Arc<Handler> = Arc::new(handler);
    let serve = Arc::new(serve);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let stopped = Arc::new(AtomicBool::new(false));
    let (shared_requests, shared_stopped) = (Arc::clone(&requests), Arc::clone(&stopped));
    thread::spawn(move || {
        for stream in listener.incoming() {
            if shared_stopped.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else { break };
            let (serve, handler, requests) = (
                Arc::clone(&serve),
                Arc::clone(&handler),
                Arc::clone(&shared_requests),
            );
            thread::spawn(move || {
                // A client that goes away mid-response is not the server's problem.
                let _ = serve(stream, &*handler, &requests);
            });
        }
    });
    Listener {
        port,
        requests,
        stopped,
    }
}

/// Reads one request, records it, and writes the handler's response.
fn exchange(
    stream: &mut (impl io::Read + io::Write),
    handler: &Handler,
    requests: &Mutex<Vec<HttpRequest>>,
) -> io::Result<()> {
    let request = read_request(stream)?;
    requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(request.clone());
    let response = handler(&request);
    write_response(stream, &response)
}

/// A plain HTTP server on `127.0.0.1` with a port of its own, otherwise like [`TlsServer`].
#[derive(Debug)]
pub struct PlainServer {
    listener: Listener,
}

impl PlainServer {
    /// Starts a server that answers every request with `handler`.
    ///
    /// # Panics
    ///
    /// When the listener cannot be bound.
    pub fn start(handler: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static) -> Self {
        let listener = listen(handler, |mut stream, handler, requests| {
            exchange(&mut stream, handler, requests)?;
            stream.shutdown(Shutdown::Write)
        });
        Self { listener }
    }

    /// `http://127.0.0.1:<port><path>`.
    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.listener.port)
    }

    /// Every request so far, in the order they were read, each recorded before its handler ran.
    pub fn requests(&self) -> Vec<HttpRequest> {
        self.listener.requests()
    }
}

/// A user's HTTP proxy on `127.0.0.1` that answers every `CONNECT` with `200` and then relays the
/// connection to one port of `127.0.0.1`, whatever authority the request names, so a client that
/// asks for a real host name reaches a server the test runs.
#[derive(Debug)]
pub struct ConnectProxy {
    listener: Listener,
}

impl ConnectProxy {
    /// Starts a proxy that tunnels every `CONNECT` to `127.0.0.1:to`.
    ///
    /// # Panics
    ///
    /// When the listener cannot be bound.
    pub fn start(to: u16) -> Self {
        let listener = listen(
            |_| HttpResponse::new(200),
            move |mut stream, _, requests| {
                let request = read_request(&mut stream)?;
                requests
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(request.clone());
                if request.method != "CONNECT" {
                    return write_response(&mut stream, &HttpResponse::new(405));
                }
                let upstream = TcpStream::connect(("127.0.0.1", to))?;
                io::Write::write_all(&mut stream, b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
                let (mut up_read, mut down_write) = (upstream.try_clone()?, stream.try_clone()?);
                let back = thread::spawn(move || {
                    let _ = io::copy(&mut up_read, &mut down_write);
                    let _ = down_write.shutdown(Shutdown::Write);
                });
                let (mut down_read, mut up_write) = (stream, upstream);
                let _ = io::copy(&mut down_read, &mut up_write);
                let _ = up_write.shutdown(Shutdown::Write);
                let _ = back.join();
                Ok(())
            },
        );
        Self { listener }
    }

    /// `http://127.0.0.1:<port>`.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.listener.port)
    }

    /// The authority of each `CONNECT`, in the order they came.
    pub fn authorities(&self) -> Vec<String> {
        self.listener
            .requests()
            .into_iter()
            .map(|request| request.path)
            .collect()
    }
}

fn read_request(stream: &mut impl io::Read) -> io::Result<HttpRequest> {
    let mut reader = BufReader::new(stream);
    let mut head = Vec::new();
    let mut limited = (&mut reader).take(MAX_HEAD_BYTES);
    loop {
        let before = head.len();
        if limited.read_until(b'\n', &mut head)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the request head ended early",
            ));
        }
        if matches!(&head[before..], b"\r\n" | b"\n") {
            break;
        }
    }
    let head = String::from_utf8(head).map_err(io::Error::other)?;
    let mut lines = head.lines();
    let mut request_line = lines.next().unwrap_or_default().split(' ');
    let method = request_line.next().unwrap_or_default().to_owned();
    let path = request_line.next().unwrap_or_default().to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let mut request = HttpRequest {
        method,
        path,
        headers,
        body: Vec::new(),
    };
    if let Some(length) = request.header("content-length") {
        let length: u64 = length.parse().map_err(io::Error::other)?;
        reader.take(length).read_to_end(&mut request.body)?;
    }
    Ok(request)
}

fn write_response(stream: &mut impl io::Write, response: &HttpResponse) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {} \r\n", response.status);
    for (name, value) in &response.headers {
        write!(head, "{name}: {value}\r\n").expect("writing to a String cannot fail");
    }
    head.push_str("Connection: close\r\n");
    match &response.body {
        Body::Bytes(bytes) => {
            write!(head, "Content-Length: {}\r\n\r\n", bytes.len())
                .expect("writing to a String cannot fail");
            stream.write_all(head.as_bytes())?;
            stream.write_all(bytes)
        }
        Body::Stalled(bytes, release) => {
            write!(head, "Content-Length: {}\r\n\r\n", bytes.len() + 1)
                .expect("writing to a String cannot fail");
            stream.write_all(head.as_bytes())?;
            stream.write_all(bytes)?;
            stream.flush()?;
            let _ = release
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .recv();
            Ok(())
        }
        Body::Endless => {
            head.push_str("Transfer-Encoding: chunked\r\n\r\n");
            stream.write_all(head.as_bytes())?;
            let chunk = [0u8; ENDLESS_CHUNK_BYTES];
            let size = format!("{ENDLESS_CHUNK_BYTES:x}\r\n");
            loop {
                stream.write_all(size.as_bytes())?;
                stream.write_all(&chunk)?;
                stream.write_all(b"\r\n")?;
            }
        }
    }
}
