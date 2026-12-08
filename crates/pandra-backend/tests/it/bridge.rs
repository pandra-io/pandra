//! The bridge between ssh's `nc -U` and the guest's server: its socket, and its connections.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use pandra_backend::{bind_bridge, serve_bridge};
use pandra_test_support::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixStream;

use crate::LIMIT;

#[tokio::test]
async fn bind_bridge_removes_a_socket_left_at_its_path() {
    let dir = TempDir::new();
    let path = dir.path().join("run.ssh");
    drop(std::os::unix::net::UnixListener::bind(&path).expect("a killed owner's socket"));

    let listener = bind_bridge(&path).expect("bind over the old socket");

    assert_eq!(
        fs::metadata(&path)
            .expect("the socket")
            .permissions()
            .mode()
            & 0o777,
        0o600,
        "the socket's mode"
    );
    let (client, accepted) = tokio::join!(UnixStream::connect(&path), listener.accept());
    client.expect("connect");
    accepted.expect("accept");
}

#[tokio::test]
async fn bind_bridge_leaves_a_regular_file_and_fails() {
    let dir = TempDir::new();
    let path = dir.path().join("run.ssh");
    fs::write(&path, "not a socket").expect("a regular file");

    let error = bind_bridge(&path).expect_err("a regular file is in the way");

    assert_eq!(error.kind(), io::ErrorKind::AddrInUse, "{error}");
    assert_eq!(fs::read_to_string(&path).expect("the file"), "not a socket");
}

/// One end of a pair whose other end echoes, or an error while `refuse` exists, or whose other
/// end is closed at once while `close` beside it exists.
fn connect(refuse: &Path) -> io::Result<UnixStream> {
    if refuse.exists() {
        return Err(io::Error::other("the guest refuses"));
    }
    let (ours, theirs) = UnixStream::pair()?;
    if refuse.with_file_name("close").exists() {
        return Ok(ours);
    }
    tokio::spawn(async move {
        let (mut read, mut write) = theirs.into_split();
        let _ = tokio::io::copy(&mut read, &mut write).await;
    });
    Ok(ours)
}

async fn echoes(client: &mut UnixStream, bytes: &[u8]) {
    client.write_all(bytes).await.expect("write");
    let mut back = vec![0; bytes.len()];
    tokio::time::timeout(LIMIT, client.read_exact(&mut back))
        .await
        .expect("the echo within the limit")
        .expect("read the echo");
    assert_eq!(back, bytes, "the echo");
}

fn serve(path: &Path, refuse: &Path) -> tokio::task::JoinHandle<()> {
    let listener = bind_bridge(path).expect("bind the bridge");
    let refuse = refuse.to_owned();
    tokio::spawn(serve_bridge(listener, move || {
        std::future::ready(connect(&refuse))
    }))
}

#[tokio::test]
async fn serve_bridge_serves_clients_at_once() {
    let dir = TempDir::new();
    let path = dir.path().join("run.ssh");
    let server = serve(&path, &dir.path().join("refuse"));

    let mut first = UnixStream::connect(&path).await.expect("the first client");
    let mut second = UnixStream::connect(&path).await.expect("the second client");
    echoes(&mut first, b"first").await;
    echoes(&mut second, b"second").await;
    echoes(&mut first, b"first again").await;
    server.abort();
}

#[tokio::test]
async fn a_failed_connector_closes_only_its_client() {
    let dir = TempDir::new();
    let path = dir.path().join("run.ssh");
    let refuse = dir.path().join("refuse");
    let server = serve(&path, &refuse);
    let mut open = UnixStream::connect(&path)
        .await
        .expect("a client before the failure");
    echoes(&mut open, b"before").await;

    fs::write(&refuse, "").expect("make the connector fail");
    let mut refused = UnixStream::connect(&path)
        .await
        .expect("the refused client connects");
    let mut rest = Vec::new();
    let read = tokio::time::timeout(LIMIT, refused.read_to_end(&mut rest)).await;
    assert_eq!(
        read.expect("closed within the limit").expect("read"),
        0,
        "closed"
    );
    fs::remove_file(&refuse).expect("let the connector succeed");

    let mut next = UnixStream::connect(&path).await.expect("the next client");
    echoes(&mut next, b"next").await;
    echoes(&mut open, b"still open").await;
    server.abort();
}

#[tokio::test]
async fn the_guest_sides_end_closes_the_client() {
    let dir = TempDir::new();
    let path = dir.path().join("run.ssh");
    let server = serve(&path, &dir.path().join("refuse"));
    fs::write(dir.path().join("close"), "").expect("make the guest's side close");
    let mut client = UnixStream::connect(&path).await.expect("a client");

    let mut rest = Vec::new();
    let read = tokio::time::timeout(LIMIT, client.read_to_end(&mut rest)).await;
    assert_eq!(
        read.expect("closed within the limit").expect("read"),
        0,
        "closed"
    );
    let write = client.write_all(b"an idle client's next byte").await;

    assert_eq!(
        write.map_err(|error| error.kind()),
        Err(io::ErrorKind::BrokenPipe),
        "the bridge holds the client's connection no longer"
    );
    server.abort();
}
