//! `CONNECT` tunnels to origins the proxy does not substitute on.

use std::time::Duration;

use pandra_http::NetPolicy;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

use crate::Origin;
use crate::plan::unbracket;

/// The most an upstream proxy's answer to `CONNECT` may take.
const MAX_RESPONSE_HEAD: usize = 8192;

/// A TCP stream to `origin`, directly or through the `http://` upstream proxy the policy selects
/// for https. A direct connection takes at most `connect_timeout`; a tunnel takes at most
/// `connect_timeout` to connect to the proxy and again for its answer to `CONNECT`. The error is
/// the reason a warning shows.
pub(crate) async fn open_tunnel(
    policy: &NetPolicy,
    origin: &Origin,
    connect_timeout: Duration,
) -> Result<TcpStream, String> {
    let authority = origin.authority();
    let Some(upstream) = policy.proxies().upstream_for(&authority) else {
        return connect(origin.host(), origin.port(), &authority, connect_timeout).await;
    };
    let uri = upstream.uri();
    let scheme = uri.scheme_str().unwrap_or_default();
    if scheme != "http" {
        return Err(format!(
            "a {scheme}:// upstream proxy cannot carry a tunnel through Pandra's secret proxy; only http:// can"
        ));
    }
    let host = uri.host().unwrap_or_default();
    let port = uri.port_u16().unwrap_or(80);
    let proxy_authority = format!("{host}:{port}");
    let mut stream = connect(unbracket(host), port, &proxy_authority, connect_timeout).await?;
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = upstream.basic_auth().and_then(|value| value.to_str().ok()) {
        request.push_str("Proxy-Authorization: ");
        request.push_str(auth);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    let exchange = async {
        stream.write_all(request.as_bytes()).await?;
        read_head(&mut stream).await
    };
    let head = tokio::time::timeout(connect_timeout, exchange)
        .await
        .map_err(|_| format!("upstream proxy {proxy_authority} did not answer CONNECT"))?
        .map_err(|error| format!("upstream proxy {proxy_authority}: {error}"))?;
    let head = head.ok_or_else(|| "upstream proxy sent an oversized response".to_owned())?;
    let status_line = head.split("\r\n").next().unwrap_or_default();
    if status_line.split(' ').nth(1) != Some("200") {
        return Err(format!("upstream proxy answered {status_line}"));
    }
    Ok(stream)
}

async fn connect(
    host: &str,
    port: u16,
    authority: &str,
    connect_timeout: Duration,
) -> Result<TcpStream, String> {
    match tokio::time::timeout(connect_timeout, TcpStream::connect((host, port))).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(error)) => Err(format!("connect to {authority}: {error}")),
        Err(_) => Err(format!("connect to {authority}: timed out")),
    }
}

/// The response head up to its blank line, read one byte at a time so nothing after it is
/// consumed; `None` when it exceeds the bound.
async fn read_head(stream: &mut TcpStream) -> std::io::Result<Option<String>> {
    let mut head = Vec::new();
    let mut byte = [0; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_RESPONSE_HEAD {
            return Ok(None);
        }
        if stream.read(&mut byte).await? == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "the connection closed before the response head ended",
            ));
        }
        head.push(byte[0]);
    }
    Ok(Some(String::from_utf8_lossy_owned(head)))
}
