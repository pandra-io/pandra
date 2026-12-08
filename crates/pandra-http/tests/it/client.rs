//! Downloads over HTTPS from the in-process test server: hashing, redirects, credentials, limits,
//! retries, cancellation, stalls, and offline mode.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use pandra_fs::{CancelToken, EnvVars, NetworkMode, to_hex};
use pandra_http::{
    ArtifactDigest, Download, DownloadRequest, HeaderSecret, HttpClient, HttpError, Method,
    NetPolicy, Netrc, Redirects, Request, Response, RetryPolicy, TimeoutPolicy,
};
use pandra_test_support::{HttpRequest, HttpResponse, PlainServer, TempDir, TlsServer};

/// SHA-256 of `hello`.
pub(crate) const HELLO_SHA256: &str =
    "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

/// SHA-512 of `hello`.
const HELLO_SHA512: &str = "9b71d224bd62f3785d96d46ad3ea3d73319bfbc2890caadae2dff72519673ca72323c3d99ba5c11d7c7acc6e14b8c5da0c4663475c2e5c3adef46f73bcdec043";

/// SHA-512 of `other`.
const OTHER_SHA512: &str = "e25ac3845f8cbe12801a2dfa5a89d4c55dc47900f3b6edc9a9ee590f3c2b9312f665d0039c93828b7b58f33950bc817a0955a9c5000a8d3e280569f08745ca68";

/// The bytes of a literal lowercase hex digest.
fn digest_bytes<const N: usize>(hex: &str) -> [u8; N] {
    std::array::from_fn(|index| {
        u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).expect("literal digest byte")
    })
}

pub(crate) fn snapshot(server: &TlsServer, extra: &[(&str, &Path)]) -> EnvVars {
    EnvVars::from_vars(
        [("SSL_CERT_FILE", server.ca_file().as_path())]
            .iter()
            .chain(extra)
            .map(|(name, value)| (OsString::from(name), value.as_os_str().to_owned())),
    )
}

pub(crate) fn retry() -> RetryPolicy {
    RetryPolicy {
        base_delay: Duration::ZERO,
        ..RetryPolicy::default()
    }
}

fn client(server: &TlsServer, network: NetworkMode) -> HttpClient {
    let policy = NetPolicy::from_env(&snapshot(server, &[]), network).expect("a policy");
    HttpClient::new(&policy, TimeoutPolicy::default(), retry()).expect("a client")
}

fn request(url: &str) -> DownloadRequest<'_> {
    DownloadRequest {
        url,
        max_bytes: 1024 * 1024,
        expected: None,
        netrc: None,
    }
}

async fn get(client: &HttpClient, url: &str) -> Result<Download, HttpError> {
    client.download(&request(url), &CancelToken::new()).await
}

/// The port the request was sent to, from its `Host` header.
fn port(request: &HttpRequest) -> String {
    let host = request.header("host").expect("a Host header");
    host.rsplit_once(':').expect("a port").1.to_owned()
}

#[tokio::test]
async fn downloads_and_hashes_the_body() {
    let server = TlsServer::start(|_| HttpResponse::new(200).body("hello"));
    let url = server.url("/file");
    let download = get(&client(&server, NetworkMode::Online), &url)
        .await
        .expect("a download");
    assert_eq!(download.bytes, b"hello");
    assert_eq!(to_hex(&download.sha256), HELLO_SHA256);
    assert_eq!(download.final_url, url);
    let sent = &server.requests()[0];
    assert!(
        sent.header("user-agent")
            .is_some_and(|agent| agent.starts_with("pandra/")),
        "{sent:?}"
    );
    assert_eq!(sent.header("accept-encoding"), Some("identity"));
}

#[tokio::test]
async fn redirects_follow_decision_17() {
    let server = TlsServer::start(|request| {
        let hops: u32 = request.path.trim_start_matches("/r/").parse().unwrap_or(0);
        match request.path.as_str() {
            "/userinfo" => HttpResponse::new(302).header(
                "Location",
                &format!("https://u:p@localhost:{}/x", port(request)),
            ),
            "/plain" => HttpResponse::new(302).header("Location", "http://localhost/x"),
            _ if hops > 0 => HttpResponse::new(302).header("Location", &format!("/r/{}", hops - 1)),
            _ => HttpResponse::new(200).body("done"),
        }
    });
    let policy = NetPolicy::from_env(&snapshot(&server, &[]), NetworkMode::Online).expect("policy");
    let client =
        HttpClient::new(&policy, TimeoutPolicy::default(), RetryPolicy::default()).expect("client");
    for path in ["/r/5", "/r/10"] {
        let download = get(&client, &server.url(path)).await.expect(path);
        assert_eq!(download.bytes, b"done", "{path}");
    }
    assert!(matches!(
        get(&client, &server.url("/r/11")).await,
        Err(HttpError::TooManyRedirects)
    ));
    assert!(matches!(
        get(&client, &server.url("/plain")).await,
        Err(HttpError::InsecureRedirect)
    ));
    assert!(matches!(
        get(&client, &server.url("/userinfo")).await,
        Err(HttpError::InsecureRedirect)
    ));
    let before = server.requests().len();
    assert!(matches!(
        get(&client, "http://localhost/x").await,
        Err(HttpError::InsecureUrl)
    ));
    assert!(matches!(
        get(&client, "https://u:p@localhost/x").await,
        Err(HttpError::InsecureUrl)
    ));
    // A user name without a password is user information too.
    let user_alone = server.url("/x").replace("https://", "https://u@");
    let result = get(&client, &user_alone).await;
    assert!(
        matches!(result, Err(HttpError::InsecureUrl)),
        "a user name alone: {result:?}"
    );
    assert_eq!(
        server.requests().len(),
        before,
        "no request for an http URL"
    );
}

#[tokio::test]
async fn credentials_stay_on_their_host() {
    let server = TlsServer::start(|request| match request.path.as_str() {
        "/a?token=dummy" => HttpResponse::new(302).header(
            "Location",
            &format!("https://127.0.0.1:{}/b", port(request)),
        ),
        "/b" => HttpResponse::new(302).header("Location", "/b2"),
        "/b2" => HttpResponse::new(302).header(
            "Location",
            &format!("https://localhost:{}/c", port(request)),
        ),
        "/away?token=dummy" => {
            let closed = TcpListener::bind("127.0.0.1:0").expect("bind");
            let closed = closed.local_addr().expect("address").port();
            HttpResponse::new(302).header(
                "Location",
                &format!("https://127.0.0.1:{closed}/b?token=dummy"),
            )
        }
        "/same" => HttpResponse::new(302).header("Location", "/c"),
        _ => HttpResponse::new(200).body("ok"),
    });
    let temp = TempDir::new();
    let netrc_file = temp.path().join("netrc");
    fs::write(&netrc_file, "machine localhost login u password p\n").expect("write");
    let env = snapshot(&server, &[("NETRC", &netrc_file)]);
    let netrc = Netrc::load(&env).expect("read").expect("a .netrc");
    let policy = NetPolicy::from_env(&env, NetworkMode::Online).expect("a policy");
    let client = HttpClient::new(&policy, TimeoutPolicy::default(), retry()).expect("a client");

    let url = server.url("/a?token=dummy");
    let download = client
        .download(
            &DownloadRequest {
                netrc: Some(&netrc),
                ..request(&url)
            },
            &CancelToken::new(),
        )
        .await
        .expect("the redirects end at localhost");
    assert_eq!(download.bytes, b"ok");
    let requests = server.requests();
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert_eq!(requests[0].header("authorization"), Some("Basic dTpw"));
    for later in &requests[1..] {
        assert_eq!(later.header("authorization"), None, "{later:?}");
        assert_eq!(later.header("referer"), None, "{later:?}");
    }

    let away = server.url("/away?token=dummy");
    match get(&client, &away).await {
        Err(error @ HttpError::Transport { .. }) => {
            let shown = format!("{error} {error:?}");
            assert!(!shown.contains("token=dummy"), "{shown}");
        }
        other => panic!("a closed port: {other:?}"),
    }

    let before = server.requests().len();
    let same = server.url("/same");
    client
        .download(
            &DownloadRequest {
                netrc: Some(&netrc),
                ..request(&same)
            },
            &CancelToken::new(),
        )
        .await
        .expect("the redirect stays on localhost");
    let sent: Vec<(String, bool)> = server.requests()[before..]
        .iter()
        .map(|r| (r.path.clone(), r.header("authorization").is_some()))
        .collect();
    assert_eq!(
        sent,
        [("/same".to_owned(), true), ("/c".to_owned(), false)],
        "a redirect within the first origin drops the credentials too"
    );
}

#[tokio::test]
async fn limits_are_enforced() {
    let server = TlsServer::start(|request| match request.path.as_str() {
        "/endless" => HttpResponse::endless(),
        _ => HttpResponse::new(200).body(vec![b'x'; 1024 * 1024]),
    });
    let client = client(&server, NetworkMode::Online);
    let cancel = CancelToken::new();
    let url = server.url("/sized");
    let mut progressed = false;
    let sized = client
        .download_with_progress(
            &DownloadRequest {
                max_bytes: 512 * 1024,
                ..request(&url)
            },
            &cancel,
            &mut |_, _| progressed = true,
        )
        .await;
    assert!(
        matches!(sized, Err(HttpError::TooLarge { limit: 524_288 })),
        "{sized:?}"
    );
    assert!(
        !progressed,
        "Content-Length is checked before the body is read"
    );
    let url = server.url("/endless");
    let endless = client
        .download(
            &DownloadRequest {
                max_bytes: 64 * 1024,
                ..request(&url)
            },
            &cancel,
        )
        .await;
    assert!(
        matches!(endless, Err(HttpError::TooLarge { .. })),
        "{endless:?}"
    );
    // `send` reads its body in a loop of its own, without a Content-Length to check first.
    let sent = client.send(&Request::get(&url, 64 * 1024), &cancel).await;
    assert!(
        matches!(sent, Err(HttpError::TooLarge { limit: 65_536 })),
        "{sent:?}"
    );
}

#[tokio::test]
async fn retries_follow_c7_4() {
    let rows: [(&[u16], bool, Option<u16>, usize); 6] = [
        (&[503, 503, 503, 200], false, None, 4),
        (&[302, 503, 503, 503, 503], false, Some(503), 5),
        (&[408, 200], false, None, 2),
        (&[404], false, Some(404), 1),
        (&[503, 503, 503, 503], false, Some(503), 4),
        (&[200, 200], true, None, 2),
    ];
    for (statuses, cut_body, error, requests) in rows {
        // A receiver whose sender is gone: the fake sends the partial body and closes the
        // connection at once, so the body ends short of its length without a timeout to wait for.
        let wait = Mutex::new(cut_body.then(|| mpsc::channel().1));
        let queue = Mutex::new(VecDeque::from(statuses.to_vec()));
        let server = TlsServer::start(move |sent| {
            // The response cut short is to an authenticated request: its retry must be too.
            if cut_body && sent.header("authorization") != Some("Basic dTpw") {
                return HttpResponse::new(401);
            }
            let status = queue.lock().expect("lock").pop_front().unwrap_or(500);
            if let Some(wait) = wait.lock().expect("lock").take() {
                return HttpResponse::stalled("partial", wait);
            }
            HttpResponse::new(status)
                .header("Location", "/next")
                .body("hello")
        });
        let policy =
            NetPolicy::from_env(&snapshot(&server, &[]), NetworkMode::Online).expect("policy");
        let client = HttpClient::new(&policy, TimeoutPolicy::default(), retry()).expect("client");
        let temp = TempDir::new();
        let netrc_file = temp.path().join("netrc");
        fs::write(&netrc_file, "machine localhost login u password p\n").expect("write");
        let netrc_env = snapshot(&server, &[("NETRC", &netrc_file)]);
        let netrc = Netrc::load(&netrc_env).expect("read").expect("a .netrc");
        let url = server.url("/");
        let mut progress = Vec::new();
        let result = client
            .download_with_progress(
                &DownloadRequest {
                    netrc: Some(&netrc),
                    ..request(&url)
                },
                &CancelToken::new(),
                &mut |received, total| progress.push((received, total)),
            )
            .await;
        match (error, result) {
            (None, Ok(download)) => {
                assert_eq!(download.bytes, b"hello", "{statuses:?}");
                assert_eq!(to_hex(&download.sha256), HELLO_SHA256, "{statuses:?}");
            }
            (Some(expected), Err(HttpError::Status { status })) => {
                assert_eq!(status, expected, "{statuses:?}");
            }
            (_, other) => panic!("{statuses:?}: {other:?}"),
        }
        if cut_body {
            assert_eq!(
                progress,
                [(7, Some(8)), (0, Some(5)), (5, Some(5))],
                "a body cut short"
            );
        }
        assert_eq!(server.requests().len(), requests, "{statuses:?}");
    }
}

#[tokio::test]
async fn sha256_is_checked() {
    let server = TlsServer::start(|_| HttpResponse::new(200).body("hello"));
    let url = server.url("/");
    let result = client(&server, NetworkMode::Online)
        .download(
            &DownloadRequest {
                expected: Some(ArtifactDigest::Sha256([0; 32])),
                ..request(&url)
            },
            &CancelToken::new(),
        )
        .await;
    match result {
        Err(HttpError::DigestMismatch { expected, actual }) => {
            assert_eq!(expected, "0".repeat(64));
            assert_eq!(actual, HELLO_SHA256);
        }
        other => panic!("{other:?}"),
    }
    let matching = client(&server, NetworkMode::Online)
        .download(
            &DownloadRequest {
                expected: Some(ArtifactDigest::Sha256(digest_bytes(HELLO_SHA256))),
                ..request(&url)
            },
            &CancelToken::new(),
        )
        .await;
    assert!(matching.is_ok(), "{matching:?}");
}

#[tokio::test]
async fn a_sha512_mismatch_is_refused() {
    let server = TlsServer::start(|_| HttpResponse::new(200).body("hello"));
    let url = server.url("/");
    let result = client(&server, NetworkMode::Online)
        .download(
            &DownloadRequest {
                expected: Some(ArtifactDigest::Sha512(Box::new(digest_bytes(OTHER_SHA512)))),
                ..request(&url)
            },
            &CancelToken::new(),
        )
        .await;
    match result {
        Err(HttpError::DigestMismatch { expected, actual }) => {
            assert_eq!(expected, OTHER_SHA512);
            assert_eq!(actual, HELLO_SHA512);
        }
        other => panic!("{other:?}"),
    }
    let matching = client(&server, NetworkMode::Online)
        .download(
            &DownloadRequest {
                expected: Some(ArtifactDigest::Sha512(Box::new(digest_bytes(HELLO_SHA512)))),
                ..request(&url)
            },
            &CancelToken::new(),
        )
        .await
        .expect("a download");
    assert_eq!(matching.bytes, b"hello");
}

#[tokio::test]
async fn cancellation_stops_a_transfer() {
    let server = TlsServer::start(|_| HttpResponse::endless());
    let cancel = CancelToken::new();
    let token = cancel.clone();
    let mut progress = move |_: u64, _: Option<u64>| token.cancel();
    let url = server.url("/");
    let result = client(&server, NetworkMode::Online)
        .download_with_progress(
            &DownloadRequest {
                max_bytes: u64::MAX,
                ..request(&url)
            },
            &cancel,
            &mut progress,
        )
        .await;
    assert!(matches!(result, Err(HttpError::Cancelled)), "{result:?}");
}

#[tokio::test]
async fn stalled_transfers_time_out() {
    let (release, wait) = mpsc::channel::<()>();
    let wait = Arc::new(Mutex::new(wait));
    let server = TlsServer::start(move |_| {
        let _ = wait.lock().expect("lock").recv();
        HttpResponse::new(200)
    });
    let policy = NetPolicy::from_env(&snapshot(&server, &[]), NetworkMode::Online).expect("policy");
    let timeouts = TimeoutPolicy {
        idle: Duration::from_millis(100),
        ..TimeoutPolicy::default()
    };
    let retry = RetryPolicy {
        attempts: 1,
        ..retry()
    };
    let client = HttpClient::new(&policy, timeouts, retry).expect("a client");
    let result = get(&client, &server.url("/")).await;
    drop(release);
    assert!(matches!(result, Err(HttpError::Timeout)), "{result:?}");
}

#[tokio::test]
async fn offline_sends_nothing() {
    let server = TlsServer::start(|_| HttpResponse::new(200));
    let url = server.url("/file");
    match get(&client(&server, NetworkMode::Offline), &url).await {
        Err(HttpError::Offline { what }) => assert_eq!(what, url),
        other => panic!("{other:?}"),
    }
    assert_eq!(server.requests(), []);
}

pub(crate) fn plain_client(network: NetworkMode) -> HttpClient {
    let policy = NetPolicy::from_env(&EnvVars::from_vars([]), network).expect("a policy");
    HttpClient::new(&policy, TimeoutPolicy::default(), retry()).expect("a client")
}

#[tokio::test]
async fn send_never_follows_redirects() {
    let server = PlainServer::start(|request| {
        if request.path == "/start" {
            HttpResponse::new(302).header("Location", "/elsewhere")
        } else {
            HttpResponse::new(200).body("followed")
        }
    });
    let url = server.url("/start");
    let response = plain_client(NetworkMode::Online)
        .send(&Request::get(&url, 1024), &CancelToken::new())
        .await
        .expect("an answer");
    assert_eq!(response.status, 302);
    let paths: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(paths, ["/start"]);
}

#[tokio::test]
async fn send_refuses_plain_http_off_loopback() {
    let cancel = CancelToken::new();
    let online = plain_client(NetworkMode::Online);
    // The listener accepts nothing it is not asked to; a request reaching it would be recorded.
    let server = PlainServer::start(|_| HttpResponse::new(200));
    for url in [
        "http://r.example/x",
        "ftp://127.0.0.1/x",
        "http://user@127.0.0.1/x",
    ] {
        let result = online.send(&Request::get(url, 10), &cancel).await;
        assert!(
            matches!(result, Err(HttpError::InsecureUrl)),
            "{url}: {result:?}"
        );
    }
    let offline = plain_client(NetworkMode::Offline)
        .send(&Request::get("http://r.example/x", 10), &cancel)
        .await;
    assert!(
        matches!(offline, Err(HttpError::Offline { .. })),
        "{offline:?}"
    );
    let loopback = server.url("/ok");
    let answer = online
        .send(&Request::get(&loopback, 10), &cancel)
        .await
        .expect("loopback HTTP is accepted");
    assert_eq!(answer.status, 200);
    assert_eq!(server.requests().len(), 1);
}

fn quick_retry() -> RetryPolicy {
    RetryPolicy {
        attempts: 4,
        base_delay: Duration::ZERO,
        max_retry_after: Duration::ZERO,
    }
}

fn tls_client(server: &TlsServer) -> HttpClient {
    let policy = NetPolicy::from_env(&snapshot(server, &[]), NetworkMode::Online).expect("policy");
    HttpClient::new(&policy, TimeoutPolicy::default(), quick_retry()).expect("a client")
}

#[tokio::test]
async fn send_returns_every_status() {
    let server = TlsServer::start(|request| match request.path.as_str() {
        "/401" => {
            HttpResponse::new(401).header("WWW-Authenticate", "Bearer realm=\"https://x/token\"")
        }
        "/500" => HttpResponse::new(500),
        _ => HttpResponse::new(200),
    });
    let client = tls_client(&server);
    let cancel = CancelToken::new();
    let url = server.url("/401");
    let response = client
        .send(&Request::get(&url, 1024), &cancel)
        .await
        .expect("a 401");
    assert_eq!(response.status, 401);
    assert_eq!(
        response.header("www-authenticate"),
        Some("Bearer realm=\"https://x/token\"")
    );
    let url = server.url("/500");
    let response = client
        .send(&Request::get(&url, 1024), &cancel)
        .await
        .expect("a 500");
    assert_eq!(response.status, 500);
    let gets = server
        .requests()
        .iter()
        .filter(|r| r.path == "/500")
        .count();
    assert_eq!(gets, 4, "a GET is retried three times");
    let put = Request {
        method: Method::Put,
        body: Some(b"x"),
        ..Request::get(&url, 1024)
    };
    let response = client.send(&put, &cancel).await.expect("a 500");
    assert_eq!(response.status, 500);
    let puts: Vec<HttpRequest> = server
        .requests()
        .into_iter()
        .filter(|r| r.method == "PUT")
        .collect();
    assert_eq!(puts.len(), 1, "a PUT is never retried");
    assert_eq!(puts[0].body, b"x");
}

#[tokio::test]
async fn authorization_is_sent_once() {
    let b_url = Arc::new(std::sync::OnceLock::<String>::new());
    let a = TlsServer::start({
        let b_url = Arc::clone(&b_url);
        move |request| match request.path.as_str() {
            "/a" => HttpResponse::new(302).header("Location", "/a2"),
            "/a2" => HttpResponse::new(302).header(
                "Location",
                &format!("{}/b", b_url.get().expect("B is running")),
            ),
            // B on the first URL's host, `localhost`, at its own port.
            "/other-port" => HttpResponse::new(302).header(
                "Location",
                &format!(
                    "{}/port",
                    b_url
                        .get()
                        .expect("B is running")
                        .replace("127.0.0.1", "localhost")
                ),
            ),
            _ => HttpResponse::new(200),
        }
    });
    let a_c = a.url("/c");
    let b = TlsServer::start(move |request| match request.path.as_str() {
        "/b" => HttpResponse::new(302).header("Location", "/b2"),
        "/port" => HttpResponse::new(200),
        _ => HttpResponse::new(302).header("Location", &a_c),
    });
    let b_base = b.url("").replace("localhost", "127.0.0.1");
    b_url.set(b_base).expect("set once");
    let secret = HeaderSecret::new("Basic dXNlcjpwYXNz".to_owned());
    let url = a.url("/a");
    let request = Request {
        authorization: Some(&secret),
        redirects: Redirects::Follow,
        ..Request::get(&url, 1024)
    };
    let response = tls_client(&a)
        .send(&request, &CancelToken::new())
        .await
        .expect("the redirects end at A");
    assert_eq!(response.status, 200);
    assert_eq!(response.final_url, a.url("/c"));

    let url = a.url("/other-port");
    let request = Request {
        authorization: Some(&secret),
        redirects: Redirects::Follow,
        ..Request::get(&url, 1024)
    };
    let response = tls_client(&a)
        .send(&request, &CancelToken::new())
        .await
        .expect("the redirect ends at B");
    assert_eq!(response.final_url, b.url("/port"));

    let sent: Vec<(String, bool)> = a
        .requests()
        .iter()
        .chain(b.requests().iter())
        .map(|r| (r.path.clone(), r.header("authorization").is_some()))
        .collect();
    let expected: Vec<(String, bool)> = vec![
        ("/a".into(), true),
        ("/a2".into(), true),
        ("/c".into(), false),
        ("/other-port".into(), true),
        ("/b".into(), false),
        ("/b2".into(), false),
        ("/port".into(), false),
    ];
    assert_eq!(
        sent, expected,
        "a hop within the second origin, back to the first, or to another port of the first \
         host carries nothing"
    );
}

#[tokio::test]
async fn followed_redirects_are_bounded_and_https() {
    let plain = PlainServer::start(|_| HttpResponse::new(200));
    let plain_url = plain.url("/local");
    let server = TlsServer::start(move |request| {
        let hops: u32 = request.path.trim_start_matches("/r/").parse().unwrap_or(0);
        match request.path.as_str() {
            "/plain" => HttpResponse::new(307).header("Location", &plain_url),
            _ if hops > 0 => HttpResponse::new(302).header("Location", &format!("/r/{}", hops - 1)),
            _ => HttpResponse::new(200).body("done"),
        }
    });
    let client = tls_client(&server);
    let cancel = CancelToken::new();
    let follow = |url| Request {
        redirects: Redirects::Follow,
        ..Request::get(url, 1024)
    };
    let url = server.url("/r/10");
    let response = client.send(&follow(&url), &cancel).await.expect("ten hops");
    assert_eq!(response.body, b"done");
    let before = server.requests().len();
    let url = server.url("/r/11");
    let refused = client.send(&follow(&url), &cancel).await;
    assert!(
        matches!(refused, Err(HttpError::TooManyRedirects)),
        "{refused:?}"
    );
    assert_eq!(
        server.requests().len() - before,
        11,
        "the eleventh hop is not sent"
    );
    // A write gets the 3xx back: its body never goes on to where a redirect points.
    let url = server.url("/r/1");
    let put = Request {
        method: Method::Put,
        body: Some(b"upload"),
        ..follow(&url)
    };
    let before = server.requests().len();
    let response = client.send(&put, &cancel).await.expect("the 302");
    assert_eq!(response.status, 302);
    assert_eq!(server.requests().len() - before, 1);
    let url = server.url("/plain");
    let refused = client.send(&follow(&url), &cancel).await;
    assert!(
        matches!(refused, Err(HttpError::InsecureRedirect)),
        "{refused:?}"
    );
    assert!(
        plain.requests().is_empty(),
        "an HTTPS origin cannot send the client to loopback HTTP"
    );
}

#[tokio::test]
async fn bodies_are_bounded() {
    let server = TlsServer::start(|request| match request.path.as_str() {
        "/endless" => HttpResponse::endless(),
        "/missing" => HttpResponse::new(404).body(vec![b'e'; 2000]),
        _ => HttpResponse::new(200).body(vec![b'x'; 2000]),
    });
    let client = tls_client(&server);
    let cancel = CancelToken::new();
    for path in ["/sized", "/endless"] {
        let url = server.url(path);
        let sent = client.send(&Request::get(&url, 1000), &cancel).await;
        assert!(
            matches!(sent, Err(HttpError::TooLarge { limit: 1000 })),
            "{path}: {sent:?}"
        );
    }
    // An error's body is cut to the bound, so the caller still learns the status.
    let url = server.url("/missing");
    let response = client
        .send(&Request::get(&url, 1000), &cancel)
        .await
        .expect("a 404");
    assert_eq!(response.status, 404);
    assert_eq!(response.body, vec![b'e'; 1000]);
}

#[test]
fn header_secret_never_prints() {
    let secret = HeaderSecret::new("Bearer topsecret".to_owned());
    assert_eq!(format!("{secret:?}"), "HeaderSecret([redacted])");
    let request = Request {
        method: Method::Post,
        authorization: Some(&secret),
        body: Some(b"grant_type=refresh_token&refresh_token=topsecret"),
        ..Request::get("https://r.example/token", 10)
    };
    let shown = format!("{request:?}");
    assert!(!shown.contains("topsecret"), "{shown}");
    assert!(
        shown.contains("https://r.example/token") && shown.contains("48"),
        "{shown}"
    );
    let response = Response {
        status: 200,
        body: br#"{"token":"topsecret"}"#.to_vec(),
        headers: vec![("set-cookie".to_owned(), "topsecret".to_owned())],
        final_url: "https://r.example/token".to_owned(),
    };
    let shown = format!("{response:?}");
    assert!(!shown.contains("topsecret"), "{shown}");
    assert!(shown.contains("200") && shown.contains("21"), "{shown}");
}

#[tokio::test]
async fn download_to_file_streams_and_hashes() {
    use std::os::unix::fs::PermissionsExt as _;

    const SIZE: u64 = 3 * 1024 * 1024;
    let body = vec![b'a'; 3 * 1024 * 1024];
    let server = TlsServer::start(move |_| HttpResponse::new(200).body(body.clone()));
    let url = server.url("/claude");
    let dir = TempDir::new();
    let path = dir.path().join("claude");
    let mut calls = Vec::new();
    let mut progress = |received: u64, total: Option<u64>| {
        // The bytes reported have reached the file, so nothing is buffered whole first.
        let on_disk = fs::metadata(&path)
            .expect("the file exists while it streams")
            .len();
        calls.push((received, total, on_disk));
    };
    let request = DownloadRequest {
        max_bytes: SIZE,
        ..request(&url)
    };
    let file = client(&server, NetworkMode::Online)
        .download_to_file(&request, &path, &CancelToken::new(), &mut progress)
        .await
        .expect("a download");

    assert_eq!(
        to_hex(&file.sha256),
        "6f850bc94ae6f7de14297c01616c36d712d22864497b28a63b81d776b035e656"
    );
    assert_eq!((file.len, file.final_url.as_str()), (SIZE, url.as_str()));
    assert_eq!(
        fs::read(&path).expect("read the file"),
        vec![b'a'; 3 * 1024 * 1024]
    );
    let mode = fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the download is private");
    assert!(
        calls.len() > 1,
        "the body arrived in several chunks: {}",
        calls.len()
    );
    for (received, _, on_disk) in &calls {
        assert_eq!(received, on_disk, "progress after the bytes reach disk");
    }
    assert_eq!(
        calls.last().map(|(r, t, _)| (*r, *t)),
        Some((SIZE, Some(SIZE)))
    );
}

#[tokio::test]
async fn download_to_file_starts_the_file_again_on_a_retry() {
    let (release, wait) = mpsc::channel();
    let wait = Mutex::new(Some(wait));
    let server = TlsServer::start(move |_| match wait.lock().expect("lock").take() {
        Some(wait) => HttpResponse::stalled("partial", wait),
        None => HttpResponse::new(200).body("hello"),
    });
    let policy = NetPolicy::from_env(&snapshot(&server, &[]), NetworkMode::Online).expect("policy");
    let client = HttpClient::new(
        &policy,
        TimeoutPolicy {
            idle: Duration::from_millis(100),
            ..TimeoutPolicy::default()
        },
        retry(),
    )
    .expect("client");
    let dir = TempDir::new();
    let path = dir.path().join("claude");
    let url = server.url("/claude");
    let file = client
        .download_to_file(&request(&url), &path, &CancelToken::new(), &mut |_, _| {})
        .await
        .expect("the retry downloads the body");
    drop(release);
    // The digest restarts with each attempt, so it only describes the file if the file does too.
    assert_eq!(fs::read(&path).expect("read the file"), b"hello");
    assert_eq!((to_hex(&file.sha256).as_str(), file.len), (HELLO_SHA256, 5));
}

#[tokio::test]
async fn send_charged_counts_the_bytes_of_every_attempt() {
    // The first answer, a success or an error, sends `partial` (7 bytes) and closes the
    // connection short of its length; the retry gets `hello` (5 bytes): 12 bytes read in all.
    for (status, budget, expected) in [
        (200, 12, Ok(&b"hello"[..])),
        (200, 11, Err("too large")),
        (404, 12, Ok(&b"hello"[..])),
        (404, 11, Err("too large")),
    ] {
        let row = format!("a first answer of {status}, budget {budget}");
        let cut = Mutex::new(Some(mpsc::channel().1));
        let server = TlsServer::start(move |_| match cut.lock().expect("lock").take() {
            Some(release) => HttpResponse::stalled("partial", release).with_status(status),
            None => HttpResponse::new(200).body("hello"),
        });
        let url = server.url("/");
        let mut left = budget;
        let result = client(&server, NetworkMode::Online)
            .send_charged(&Request::get(&url, 1024), &mut left, &CancelToken::new())
            .await;
        let got = match &result {
            Ok(response) => Ok(response.body.as_slice()),
            Err(HttpError::TooLarge { .. }) => Err("too large"),
            Err(other) => panic!("{row}: {other:?}"),
        };
        assert_eq!(got, expected, "{row}");
        assert_eq!(server.requests().len(), 2, "{row}");
        assert_eq!(left, 0, "{row}: every byte read is charged");
    }
}
