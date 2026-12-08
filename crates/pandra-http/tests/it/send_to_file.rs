//! Responses streamed to a file: hashed as they are written, started again on a retry, and
//! removed on every outcome but a success, with every refusal before the file exists.

use std::fs;
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use pandra_fs::{CancelToken, NetworkMode, to_hex};
use pandra_http::{
    FileResponse, HeaderSecret, HttpClient, HttpError, NetPolicy, Redirects, Request, TimeoutPolicy,
};
use pandra_test_support::{HttpResponse, PlainServer, TempDir, TlsServer};

use crate::client::{HELLO_SHA256, plain_client, retry, snapshot};

/// Whether an error is the refusal a row expects.
type Refusal = fn(&HttpError) -> bool;

fn file_request(url: &str, max_body: u64) -> Request<'_> {
    Request {
        redirects: Redirects::Follow,
        ..Request::get(url, max_body)
    }
}

#[tokio::test]
async fn send_to_file_writes_and_hashes() {
    use std::os::unix::fs::PermissionsExt as _;

    let server = PlainServer::start(|_| HttpResponse::new(200).body("hello"));
    let url = server.url("/blob");
    let dir = TempDir::new();
    let path = dir.path().join("blob");
    let mut reported = Vec::new();
    let answer = plain_client(NetworkMode::Online)
        .send_to_file(
            &file_request(&url, 5),
            100,
            &path,
            &CancelToken::new(),
            &mut |len| {
                reported.push(len);
            },
        )
        .await
        .expect("an answer");
    assert_eq!(reported, [0, 5]);
    match answer {
        FileResponse::Written {
            sha256,
            len,
            final_url,
        } => {
            assert_eq!(
                (to_hex(&sha256).as_str(), len, final_url.as_str()),
                (HELLO_SHA256, 5, url.as_str())
            );
        }
        FileResponse::Refused(response) => panic!("{response:?}"),
    }
    assert_eq!(fs::read(&path).expect("read the file"), b"hello");
    let mode = fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the file is private");
}

#[tokio::test]
async fn send_to_file_starts_the_file_again_on_a_retry() {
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
    let path = dir.path().join("blob");
    let url = server.url("/blob");
    let mut reported = Vec::new();
    let answer = client
        .send_to_file(
            &file_request(&url, 100),
            100,
            &path,
            &CancelToken::new(),
            &mut |len| {
                reported.push(len);
            },
        )
        .await
        .expect("the retry gets the body");
    // The count starts with each attempt, as the file does.
    assert_eq!(reported, [0, 7, 0, 5]);
    drop(release);
    let FileResponse::Written { sha256, len, .. } = answer else {
        panic!("{answer:?}");
    };
    // The hash restarts with each attempt, so it only describes the file if the file does too.
    assert_eq!(fs::read(&path).expect("read the file"), b"hello");
    assert_eq!((to_hex(&sha256).as_str(), len), (HELLO_SHA256, 5));
}

#[tokio::test]
async fn send_to_file_refuses_without_a_file() {
    let server = PlainServer::start(|_| HttpResponse::new(404).body("not here at all"));
    let url = server.url("/blob");
    let dir = TempDir::new();
    let path = dir.path().join("blob");
    let answer = plain_client(NetworkMode::Online)
        .send_to_file(
            &file_request(&url, 100),
            8,
            &path,
            &CancelToken::new(),
            &mut |_| {},
        )
        .await
        .expect("an answer");
    match answer {
        FileResponse::Refused(response) => {
            assert_eq!(
                (response.status, response.body.as_slice()),
                (404, &b"not here"[..])
            );
        }
        FileResponse::Written { .. } => panic!("a 404 is written"),
    }
    assert!(!path.exists(), "a refusal leaves no file");
}

#[tokio::test]
async fn send_to_file_stops_past_the_bound() {
    let server = PlainServer::start(|request| match request.path.as_str() {
        "/endless" => HttpResponse::endless(),
        _ => HttpResponse::new(200).body(vec![b'x'; 1001]),
    });
    let client = plain_client(NetworkMode::Online);
    let dir = TempDir::new();
    let path = dir.path().join("blob");
    for name in ["/sized", "/endless"] {
        let url = server.url(name);
        let sent = client
            .send_to_file(
                &file_request(&url, 1000),
                100,
                &path,
                &CancelToken::new(),
                &mut |_| {},
            )
            .await;
        assert!(
            matches!(sent, Err(HttpError::TooLarge { limit: 1000 })),
            "{name}: {sent:?}"
        );
        assert!(!path.exists(), "{name}: no file past the bound");
    }
}

#[tokio::test]
async fn send_to_file_needs_a_new_path() {
    let server = PlainServer::start(|_| HttpResponse::new(200).body("hello"));
    let url = server.url("/blob");
    let dir = TempDir::new();
    let path = dir.path().join("blob");
    fs::write(&path, "kept").expect("write");
    let sent = plain_client(NetworkMode::Online)
        .send_to_file(
            &file_request(&url, 100),
            100,
            &path,
            &CancelToken::new(),
            &mut |_| {},
        )
        .await;
    assert!(matches!(sent, Err(HttpError::Io(_))), "{sent:?}");
    assert_eq!(
        fs::read(&path).expect("read"),
        b"kept",
        "the file is untouched"
    );
    assert_eq!(server.requests(), [], "nothing is sent");
}

#[tokio::test]
async fn send_to_file_refuses_before_the_file() {
    let server = PlainServer::start(|_| HttpResponse::new(200).body("hello"));
    let url = server.url("/blob");
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let bad = HeaderSecret::new("Bearer bad\nvalue".to_owned());
    let with_bad_authorization = Request {
        authorization: Some(&bad),
        ..file_request(&url, 100)
    };
    let with_bad_header = Request {
        headers: &[("Bad Name", "value")],
        ..file_request(&url, 100)
    };
    let rows: [(&str, NetworkMode, Request<'_>, CancelToken, Refusal); 5] = [
        (
            "a header that is not a valid header",
            NetworkMode::Online,
            with_bad_header,
            CancelToken::new(),
            |e| matches!(e, HttpError::Transport { .. }),
        ),
        (
            "offline",
            NetworkMode::Offline,
            file_request(&url, 100),
            CancelToken::new(),
            |e| matches!(e, HttpError::Offline { .. }),
        ),
        (
            "a URL that cannot be sent",
            NetworkMode::Online,
            file_request("http://r.example/blob", 100),
            CancelToken::new(),
            |e| matches!(e, HttpError::InsecureUrl),
        ),
        (
            "cancelled",
            NetworkMode::Online,
            file_request(&url, 100),
            cancelled,
            |e| matches!(e, HttpError::Cancelled),
        ),
        (
            "an Authorization that is not a header value",
            NetworkMode::Online,
            with_bad_authorization,
            CancelToken::new(),
            |e| matches!(e, HttpError::Transport { .. }),
        ),
    ];
    for (name, network, request, cancel, refusal) in rows {
        let dir = TempDir::new();
        let taken = dir.path().join("taken");
        fs::write(&taken, "kept").expect("write");
        let fresh = dir.path().join("fresh");
        let client = plain_client(network);
        for path in [&taken, &fresh] {
            let sent = client
                .send_to_file(&request, 100, path, &cancel, &mut |_| {})
                .await;
            match sent {
                Err(error) => assert!(refusal(&error), "{name}: {error:?}"),
                Ok(answer) => panic!("{name}: {answer:?}"),
            }
        }
        assert_eq!(
            fs::read(&taken).expect("read"),
            b"kept",
            "{name}: the file is untouched"
        );
        assert!(!fresh.exists(), "{name}: no file is created");
    }
    assert_eq!(server.requests(), [], "nothing is sent");
}
