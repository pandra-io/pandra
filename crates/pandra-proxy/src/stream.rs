//! The proxy on streams its caller hands it, such as the connections of a VM's guest, which have
//! no listener and no token, and the upstream connections such a caller relays to.

use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use pandra_fs::{CancelToken, error_chain};
use pandra_http::NetPolicy;
use pandra_secrets::SecretValue;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

use crate::forward::{Upstream, serve_tls};
use crate::plan::value_fits;
use crate::server::Shared;
use crate::substitute::HeaderRule;
use crate::tunnel::open_tunnel;
use crate::{ConnectionFailure, Origin, Placeholder, ProxyError, ProxyEvents, ProxyPlan, Scheme};

/// The secret proxy of one VM run: the run's certificate authority, its bindings, and its upstream
/// clients, serving the decrypted connections its caller hands it until it is dropped.
pub struct StreamProxy {
    shared: Arc<Shared>,
    stop: CancelToken,
}

/// Shows no binding: the bindings hold the run's credentials.
impl fmt::Debug for StreamProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamProxy").finish_non_exhaustive()
    }
}

impl StreamProxy {
    /// Makes the proxy of `plan`, the run's complete plan, with a certificate authority of its own
    /// and clients that follow `policy`.
    ///
    /// # Errors
    ///
    /// [`ProxyError`] when the certificate authority or the upstream clients cannot be made.
    pub fn try_new(
        plan: ProxyPlan,
        policy: &NetPolicy,
        events: Arc<dyn ProxyEvents>,
    ) -> Result<StreamProxy, ProxyError> {
        Ok(StreamProxy {
            shared: Arc::new(Shared::new(plan, policy, events)?),
            stop: CancelToken::new(),
        })
    }

    /// The certificate of the proxy's authority, one PEM block ending in a line end.
    pub fn certificate_pem(&self) -> String {
        pem::encode(&pem::Pem::new("CERTIFICATE", self.shared.ca.der.to_vec()))
    }

    /// Whether the plan bound `origin` or put a token endpoint on it, so that its connections are
    /// served here.
    pub fn intercepts(&self, origin: &Origin) -> bool {
        self.shared.intercepts(origin)
    }

    /// Whether the plan bound any origin on `port` or put a token endpoint on one.
    pub fn intercepts_port(&self, port: u16) -> bool {
        self.shared.intercepts_port(port)
    }

    /// Makes `value` the one `placeholder` stands for, at every origin it is bound at, from the
    /// next request on, also on connections already open.
    ///
    /// # Errors
    ///
    /// [`ProxyError::UnknownPlaceholder`] for a placeholder this proxy's plan did not draw, and
    /// [`ProxyError::HeaderValue`] for a value its header cannot carry; the old value stays.
    pub fn replace(&self, placeholder: &Placeholder, value: SecretValue) -> Result<(), ProxyError> {
        let mut rules = self.shared.rules_mut();
        let mut bound: Vec<(&Origin, &mut HeaderRule)> = rules
            .iter_mut()
            .flat_map(|(origin, rules)| rules.iter_mut().map(move |rule| (origin, rule)))
            .filter(|(_, rule)| rule.placeholder == *placeholder)
            .collect();
        let Some(((origin, last), others)) = bound.split_last_mut() else {
            return Err(ProxyError::UnknownPlaceholder);
        };
        // Every binding of one placeholder has its first binding's header and form.
        if !value_fits(last.form, &value) {
            return Err(ProxyError::HeaderValue {
                origin: (*origin).clone(),
                header: last.name.as_str().to_owned(),
            });
        }
        for (_, rule) in others {
            rule.value = value.duplicate();
        }
        last.value = value;
        Ok(())
    }

    /// Serves `stream`, a client's connection to `origin` at `address`, the address the caller
    /// admitted for the origin's name: terminates its TLS with a certificate of the proxy's
    /// authority and forwards its requests as the host's proxy does, with clients of the
    /// connection's own. Without a user's proxy for the origin they use no proxy and connect only
    /// to `address`, never to an address they looked up; through the user's `http://` proxy they
    /// ask for the name, which that proxy resolves. A plain `http` origin, and an origin whose
    /// user's proxy is not `http://` (a SOCKS proxy can resolve the name on the host), is reported
    /// as a failed connection and not served. The future holds the proxy's state rather than the proxy, so a caller can spawn
    /// it, and it ends when the proxy is dropped.
    pub fn serve<S>(
        &self,
        stream: S,
        origin: Origin,
        address: IpAddr,
    ) -> impl Future<Output = ()> + Send + 'static
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let shared = Arc::clone(&self.shared);
        let stop = self.stop.clone();
        let route = shared.policy.proxies().upstream_for(&origin.authority());
        // Only an `http://` proxy resolves the name itself, as the tunnels need (`open_tunnel`).
        let refused_scheme = route
            .as_ref()
            .and_then(|proxy| proxy.uri().scheme_str().map(str::to_owned))
            .filter(|scheme| scheme != "http");
        let pin = route
            .is_none()
            .then(|| (origin.host(), SocketAddr::new(address, origin.port())));
        let upstream = Upstream::new(&shared.policy, pin);
        async move {
            let failed = |reason| {
                shared.events.connection_failed(ConnectionFailure::Failed {
                    origin: origin.clone(),
                    reason,
                });
            };
            match (origin.scheme(), upstream) {
                (Scheme::Http, _) => failed("plain http is not served on a stream".into()),
                (Scheme::Https, _) if let Some(scheme) = refused_scheme => failed(format!(
                    "a {scheme}:// upstream proxy cannot carry a decrypted connection; only http:// can"
                )),
                (Scheme::Https, Ok(upstream)) => {
                    serve_tls(Arc::clone(&shared), upstream, stream, origin.clone(), stop).await;
                }
                (Scheme::Https, Err(error)) => failed(format!(
                    "the upstream client cannot be made: {}",
                    error_chain(&error)
                )),
            }
        }
    }
}

/// Ends every connection the proxy serves.
impl Drop for StreamProxy {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// A TCP connection for a caller that resolved `name` to `target`: a tunnel through the `http://`
/// proxy `policy` selects for `name`, which then resolves the name itself, or else a direct
/// connection to `target`. `name` is never resolved here; the proxy's own host is. A direct
/// connection takes at most `timeout`; a tunnel takes at most `timeout` to connect to the proxy
/// and again for the proxy's answer to `CONNECT`, whose head is read up to 8 KiB.
///
/// # Errors
///
/// `InvalidInput` for a name that makes no origin, `TimedOut` when a direct connection takes
/// longer than `timeout`, the connection's own error, and an error of kind `Other` with the
/// reason when the tunnel cannot be opened.
pub async fn dial(
    policy: &NetPolicy,
    target: SocketAddr,
    name: Option<&str>,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let tunneled = name.filter(|name| {
        let authority = format!("{name}:{}", target.port());
        policy.proxies().upstream_for(&authority).is_some()
    });
    let stream = match tunneled {
        Some(name) => {
            let origin = Origin::new(Scheme::Https, name, target.port())
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
            open_tunnel(policy, &origin, timeout)
                .await
                .map_err(io::Error::other)?
        }
        None => tokio::time::timeout(timeout, TcpStream::connect(target))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the connection timed out"))??,
    };
    stream.set_nodelay(true)?;
    Ok(stream)
}
