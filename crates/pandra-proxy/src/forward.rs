//! TLS termination for substitution origins, and forwarding with streamed bodies both ways.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use http_body_util::BodyExt as _;
use hyper::body::Incoming;
use hyper::header::{CONNECTION, HOST, HeaderMap, LOCATION, UPGRADE};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use pandra_fs::{CancelToken, error_chain};
use pandra_http::NetPolicy;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::plan::{PLACEHOLDER_KEY_LEN, PLACEHOLDER_PREFIX};
use crate::server::{BoundPlaceholder, BoxBody, CONNECT_TIMEOUT, Shared, text_response};
use crate::substitute::{basic_credential, substitute};
use crate::{ConnectionFailure, Origin, ProxyError, Scheme};

/// Headers that describe one connection and are never forwarded.
const HOP_BY_HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// The clients upstream requests go out with.
#[derive(Clone)]
pub(crate) struct Upstream {
    /// Through the run's proxies, as `NO_PROXY` allows.
    client: reqwest::Client,
    /// Never through a proxy: for bound plain HTTP origins, which are loopback, so the
    /// substituted value never crosses the network in clear text.
    direct: reqwest::Client,
}

impl Upstream {
    /// Clients with the policy's trust and proxies, redirects off, and HTTP/1.1, which look names
    /// up through the system. With `pin`, they use no proxy and connect to its host at its address
    /// only, so the pin never answers for a proxy's host.
    pub(crate) fn new(
        policy: &NetPolicy,
        pin: Option<(&str, SocketAddr)>,
    ) -> Result<Upstream, ProxyError> {
        let proxies = policy.proxies().to_reqwest().map_err(ProxyError::Trust)?;
        let builder = || {
            let builder = reqwest::Client::builder()
                .tls_backend_preconfigured(Arc::unwrap_or_clone(policy.tls_config()))
                .redirect(reqwest::redirect::Policy::none())
                .http1_only()
                .connect_timeout(CONNECT_TIMEOUT);
            match pin {
                Some((host, address)) => builder.resolve(host, address),
                None => builder,
            }
        };
        let client_error = |error: reqwest::Error| ProxyError::Client {
            reason: error_chain(&error),
        };
        let client = if proxies.is_empty() || pin.is_some() {
            builder().no_proxy()
        } else {
            proxies
                .into_iter()
                .fold(builder(), reqwest::ClientBuilder::proxy)
        }
        .build()
        .map_err(client_error)?;
        let direct = builder().no_proxy().build().map_err(client_error)?;
        Ok(Upstream { client, direct })
    }
}

/// Serves HTTP/1.1 over a TLS session the proxy terminates on `io` for `origin`, a substitution
/// origin, forwarding its requests with `upstream`.
pub(crate) async fn serve_tls<S>(
    shared: Arc<Shared>,
    upstream: Upstream,
    io: S,
    origin: Origin,
    stop: CancelToken,
) where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let config = match shared.ca.server_config(origin.host()) {
        Ok(config) => config,
        Err(error) => {
            shared.events.connection_failed(ConnectionFailure::Failed {
                origin,
                reason: format!("no certificate for the origin: {error}"),
            });
            return;
        }
    };
    let acceptor = tokio_rustls::TlsAcceptor::from(config);
    let accepted = tokio::select! {
        result = acceptor.accept(io) => result,
        () = stop.cancelled() => return,
    };
    let tls = match accepted {
        Ok(tls) => tls,
        Err(error) => {
            // A client that does not trust the run CA ends here with an unknown-CA alert.
            shared.events.connection_failed(ConnectionFailure::Failed {
                origin,
                reason: format!(
                    "the harness did not complete TLS with Pandra's certificate: {error}"
                ),
            });
            return;
        }
    };
    let service = service_fn(move |req| {
        let shared = Arc::clone(&shared);
        let origin = origin.clone();
        let upstream = upstream.clone();
        async move { Ok::<_, !>(forward(&shared, &upstream, &origin, req).await) }
    });
    let conn =
        hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(tls), service);
    tokio::select! {
        _ = conn => {}
        () = stop.cancelled() => {}
    }
}

/// A plain proxy request in absolute form; substitution applies when its origin is planned,
/// which only a loopback origin can be.
pub(crate) async fn forward_plain(
    shared: Arc<Shared>,
    req: Request<Incoming>,
) -> Response<BoxBody> {
    let origin = req
        .uri()
        .authority()
        .filter(|_| req.uri().scheme_str() == Some("http"))
        .and_then(|authority| {
            let port = authority.port_u16().unwrap_or(80);
            Origin::new(Scheme::Http, authority.host(), port).ok()
        });
    let Some(origin) = origin else {
        return text_response(
            StatusCode::BAD_REQUEST,
            "a proxy request needs an absolute http URL",
        );
    };
    forward(&shared, &shared.upstream, &origin, req).await
}

/// Sends `req` to `origin` with its placeholders substituted, and streams the response back.
pub(crate) async fn forward(
    shared: &Shared,
    upstream: &Upstream,
    origin: &Origin,
    req: Request<Incoming>,
) -> Response<BoxBody> {
    let failed = |reason: String| {
        shared.events.connection_failed(ConnectionFailure::Failed {
            origin: origin.clone(),
            reason,
        });
    };
    if req.headers().contains_key(UPGRADE) {
        failed("upgrade requests are not supported through the secret proxy".to_owned());
        return text_response(
            StatusCode::NOT_IMPLEMENTED,
            "upgrade requests are not supported",
        );
    }
    let path = req.uri().path_and_query().map_or("/", |path| path.as_str());
    // `OPTIONS *` and other targets that are not a path would make the URL name another host.
    if !path.starts_with('/') {
        return text_response(StatusCode::BAD_REQUEST, "the request target is not a path");
    }
    let Ok(url) = reqwest::Url::parse(&format!("{origin}{path}")) else {
        return text_response(StatusCode::BAD_REQUEST, "the request target is not a path");
    };
    // A token request never reaches the provider, and is not reported. It is matched on the path
    // the request would be sent to, without dot segments, however the guest spelled it.
    if let Some(answer) = shared.local.answer(origin, req.method(), url.path()) {
        return answer;
    }
    let (parts, body) = req.into_parts();
    let mut headers = parts.headers;
    strip_hop_by_hop(&mut headers);
    headers.remove(HOST);
    let (replaced, bound) = {
        let rules = shared.rules();
        let here = rules.get(origin);
        let replaced = substitute(&mut headers, here.map_or(&[][..], Vec::as_slice));
        (replaced, here.is_some())
    };
    if carries_misplaced(&headers, &shared.bound_at, origin) {
        shared.events.placeholder_misplaced(origin.host());
    }
    // Streamed as it arrives; hyper's size hint keeps a request without a body without one.
    let body = reqwest::Body::wrap(body);
    // A bound plain HTTP origin is loopback: its substituted request never goes to a proxy.
    let client = if origin.scheme() == Scheme::Http && bound {
        &upstream.direct
    } else {
        &upstream.client
    };
    let response = match client
        .request(parts.method, url)
        .headers(headers)
        .body(body)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            // Without the URL: its query is the harness's, and the event names the origin.
            failed(error_chain(&error.without_url()));
            return text_response(StatusCode::BAD_GATEWAY, "upstream request failed");
        }
    };
    if response.status() == StatusCode::UNAUTHORIZED {
        for placeholder in &replaced {
            shared.events.credential_rejected(placeholder);
        }
    }
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok());
    // Only a bound origin's redirect matters: its request carried a secret the new origin lacks.
    let redirected = bound
        .then(|| redirect_target(origin, response.status().as_u16(), location))
        .flatten();
    if let Some(location) = redirected {
        shared
            .events
            .connection_failed(ConnectionFailure::CrossOriginRedirect {
                origin: origin.clone(),
                location,
            });
    }
    // The body streams back as it arrives: an event stream has no end.
    let mut out: Response<reqwest::Body> = response.into();
    strip_hop_by_hop(out.headers_mut());
    out.map(|body| BoxBody::new(body.map_err(std::io::Error::other)))
}

/// Whether a header value holds, anywhere in it or in the password of a `Basic` credential, a
/// whole placeholder of this proxy, shape prefix included, that is not bound at `origin`.
/// `bound_at` holds each placeholder by its random part, so the search is one pass over each
/// value with a lookup at each `pandra-ph-`, whatever the number of placeholders and origins.
fn carries_misplaced(
    headers: &HeaderMap,
    bound_at: &HashMap<String, BoundPlaceholder>,
    origin: &Origin,
) -> bool {
    let misplaced_in = |bytes: &[u8]| {
        // Placeholders are ASCII, so a byte that is not UTF-8 is never part of one.
        let text = String::from_utf8_lossy(bytes);
        text.match_indices(PLACEHOLDER_PREFIX).any(|(at, _)| {
            let start = at + PLACEHOLDER_PREFIX.len();
            text.get(start..start + PLACEHOLDER_KEY_LEN)
                .and_then(|key| bound_at.get(key))
                .is_some_and(|bound| {
                    text[..at].ends_with(&bound.shape) && !bound.origins.contains(origin)
                })
        })
    };
    let password = |value: &[u8]| {
        let credential = basic_credential(value)?;
        let colon = credential.iter().position(|&byte| byte == b':')?;
        Some(credential[colon + 1..].to_vec())
    };
    !bound_at.is_empty()
        && headers.values().any(|value| {
            misplaced_in(value.as_bytes())
                || password(value.as_bytes()).is_some_and(|password| misplaced_in(&password))
        })
}

/// Removes the hop-by-hop headers and every header the `Connection` header names.
fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let named: Vec<String> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    for name in HOP_BY_HOP
        .iter()
        .copied()
        .chain(named.iter().map(String::as_str))
    {
        headers.remove(name);
    }
}

/// The target of a redirect to another origin, without its query or fragment; `None` for any
/// other response.
fn redirect_target(origin: &Origin, status: u16, location: Option<&str>) -> Option<String> {
    if ![301, 302, 303, 307, 308].contains(&status) {
        return None;
    }
    let resolved = reqwest::Url::parse(&format!("{origin}/"))
        .ok()?
        .join(location?)
        .ok()?;
    let target = Origin::from_url(resolved.as_str()).ok()?;
    (target != *origin).then(|| format!("{target}{}", resolved.path()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_target_rows() {
        let origin = Origin::from_url("https://a.example/").expect("origin");
        for (status, location, expected) in [
            (
                307,
                Some("https://b.example:8443/x?q=1"),
                Some("https://b.example:8443/x"),
            ),
            (307, Some("https://a.example/other"), None),
            (200, Some("https://b.example/x"), None),
            (302, Some("/x"), None),
            (
                307,
                Some("//other.example/x?q"),
                Some("https://other.example/x"),
            ),
            (308, Some("http://a.example/x"), Some("http://a.example/x")),
            (301, None, None),
        ] {
            assert_eq!(
                redirect_target(&origin, status, location).as_deref(),
                expected,
                "{status} {location:?}"
            );
        }
    }
}
