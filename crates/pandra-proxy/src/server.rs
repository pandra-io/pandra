//! The loopback listener: the token check, `CONNECT`, and the proxy's lifetime.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use http_body_util::{BodyExt as _, Empty, Full};
use hyper::body::{Bytes, Incoming};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use pandra_fs::{CancelToken, EnvVars};
use pandra_http::NetPolicy;
use tokio::net::{TcpListener, TcpStream};

use crate::auth::ProxyToken;
use crate::bundle::{BUNDLE_FILE, build_bundle};
use crate::ca::RunCa;
use crate::env::{ProxyFile, ProxyVar, launch_vars};
use crate::forward::{Upstream, forward_plain, serve_tls};
use crate::local::LocalAnswers;
use crate::substitute::HeaderRule;
use crate::tunnel::open_tunnel;
use crate::{ConnectionFailure, Origin, ProxyError, ProxyEvents, ProxyPlan, Scheme};

/// How long opening a connection upstream may take; there is no read or total timeout, since an
/// event stream stays open.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the accept loop waits after a failed accept, so a full descriptor table does not
/// spin it.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// The permission bits of the certificate bundle.
const BUNDLE_MODE: u32 = 0o600;

/// The body of every response the proxy makes or forwards.
pub(crate) type BoxBody = http_body_util::combinators::BoxBody<Bytes, std::io::Error>;

/// The bindings by origin.
pub(crate) type Rules = HashMap<Origin, Vec<HeaderRule>>;

/// A placeholder as the search for one sent where it is not bound reads it.
pub(crate) struct BoundPlaceholder {
    /// The text before `pandra-ph-`, empty for an unshaped placeholder.
    pub(crate) shape: String,
    /// The origins it is bound at.
    pub(crate) origins: HashSet<Origin>,
}

/// What every connection of one proxy shares.
pub(crate) struct Shared {
    /// The token a client of the listener proves, `None` for a proxy without a listener.
    pub(crate) token: Option<ProxyToken>,
    /// Only a value changes while the proxy serves (`StreamProxy::replace`), never an origin or a
    /// placeholder; no guard is held across an await.
    rules: RwLock<Rules>,
    /// Each placeholder of the plan by its random part, for the search for one sent where it is
    /// not bound; never changed, so the search needs no lock.
    pub(crate) bound_at: HashMap<String, BoundPlaceholder>,
    /// The token endpoints answered without the upstream.
    pub(crate) local: LocalAnswers,
    pub(crate) ca: RunCa,
    pub(crate) upstream: Upstream,
    pub(crate) policy: NetPolicy,
    pub(crate) events: Arc<dyn ProxyEvents>,
}

impl Shared {
    /// The state of a proxy of `plan`, without a token, with a certificate authority of its own
    /// and clients that follow `policy`.
    pub(crate) fn new(
        mut plan: ProxyPlan,
        policy: &NetPolicy,
        events: Arc<dyn ProxyEvents>,
    ) -> Result<Shared, ProxyError> {
        let mut bound_at: HashMap<String, BoundPlaceholder> = HashMap::new();
        for planned in &plan.bindings {
            let bound = bound_at
                .entry(planned.placeholder.key().to_owned())
                .or_insert_with(|| BoundPlaceholder {
                    shape: planned.placeholder.shape().to_owned(),
                    origins: HashSet::new(),
                });
            bound.origins.insert(planned.binding.origin.clone());
        }
        let local = std::mem::take(&mut plan.endpoints);
        Ok(Shared {
            token: None,
            local,
            rules: RwLock::new(HeaderRule::from_plan(plan)),
            bound_at,
            ca: RunCa::generate()?,
            upstream: Upstream::new(policy, None)?,
            policy: policy.clone(),
            events,
        })
    }
}

impl Shared {
    /// The bindings, to read.
    pub(crate) fn rules(&self) -> RwLockReadGuard<'_, Rules> {
        self.rules.read().expect("no writer of the rules panics")
    }

    /// Whether the connections to `origin` are decrypted: it is bound, or an endpoint is on it.
    pub(crate) fn intercepts(&self, origin: &Origin) -> bool {
        self.local.origins().any(|answered| answered == origin) || self.rules().contains_key(origin)
    }

    /// Whether an origin on `port` is decrypted.
    pub(crate) fn intercepts_port(&self, port: u16) -> bool {
        self.local.origins().any(|origin| origin.port() == port)
            || self.rules().keys().any(|origin| origin.port() == port)
    }

    /// The bindings, to change a value.
    pub(crate) fn rules_mut(&self) -> RwLockWriteGuard<'_, Rules> {
        self.rules.write().expect("no writer of the rules panics")
    }
}

/// The secret proxy of one run, listening on loopback until it is dropped.
pub struct RunningProxy {
    token_url: String,
    bundle: Vec<u8>,
    launch_vars: Vec<ProxyVar>,
    stop: CancelToken,
    accept: tokio::task::JoinHandle<()>,
}

impl fmt::Debug for RunningProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunningProxy").finish_non_exhaustive()
    }
}

impl RunningProxy {
    /// Makes the run's CA and bundle, binds a loopback port, and starts accepting.
    ///
    /// `upstream` is the policy upstream requests and tunnels follow, built from `run_env`, the
    /// run's environment, which also selects the bundle's roots and its `NO_PROXY` rewrite.
    ///
    /// # Errors
    ///
    /// [`ProxyError`] when the CA, the bundle, the token, the upstream client, or the listener
    /// cannot be made.
    pub async fn start(
        plan: ProxyPlan,
        upstream: &NetPolicy,
        run_env: &EnvVars,
        events: Arc<dyn ProxyEvents>,
    ) -> Result<RunningProxy, ProxyError> {
        let hosts = plan.hosts();
        let roots = pandra_http::bundle_roots(run_env).map_err(ProxyError::Trust)?;
        let token = ProxyToken::generate()?;
        let mut shared = Shared::new(plan, upstream, events)?;
        let bundle = build_bundle(&roots, run_env, &shared.ca.der)?;
        // Bound last, so that a refusal above leaves no port open.
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(ProxyError::Bind)?;
        let port = listener.local_addr().map_err(ProxyError::Bind)?.port();
        let token_url = token.url(port);
        shared.token = Some(token);
        let launch_vars = launch_vars(&token_url, run_env, &hosts);
        let shared = Arc::new(shared);
        let stop = CancelToken::new();
        let accept = tokio::spawn(accept_loop(listener, shared, stop.clone()));
        Ok(RunningProxy {
            token_url,
            bundle,
            launch_vars,
            stop,
            accept,
        })
    }

    /// The proxy URL with its token, as the harness's proxy variables carry it.
    pub fn url(&self) -> String {
        self.token_url.clone()
    }

    /// The certificate bundle the harness trusts, to write into the run's private directory.
    pub fn launch_files(&self) -> Vec<ProxyFile> {
        vec![ProxyFile {
            path: BUNDLE_FILE,
            contents: self.bundle.clone(),
            mode: BUNDLE_MODE,
        }]
    }

    /// The variables the harness gets.
    pub fn launch_env(&self) -> Vec<ProxyVar> {
        self.launch_vars.clone()
    }
}

/// Stops the proxy when its run lets go of it, on every path.
impl Drop for RunningProxy {
    fn drop(&mut self) {
        self.stop.cancel();
        self.accept.abort();
    }
}

async fn accept_loop(listener: TcpListener, shared: Arc<Shared>, stop: CancelToken) {
    loop {
        tokio::select! {
            () = stop.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    stream.set_nodelay(true).ok();
                    tokio::spawn(serve_client(Arc::clone(&shared), stream, stop.clone()));
                }
                Err(_) => tokio::time::sleep(ACCEPT_BACKOFF).await,
            },
        }
    }
}

async fn serve_client(shared: Arc<Shared>, stream: TcpStream, stop: CancelToken) {
    let service_stop = stop.clone();
    let service = hyper::service::service_fn(move |req| {
        let shared = Arc::clone(&shared);
        let stop = service_stop.clone();
        async move { Ok::<_, !>(handle(shared, req, stop).await) }
    });
    // The timer gives hyper's default header read deadline, so a peer without the token cannot
    // hold a connection open by never finishing its request head.
    let conn = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades();
    tokio::select! {
        _ = conn => {}
        () = stop.cancelled() => {}
    }
}

/// A response with a plain text body.
pub(crate) fn text_response(status: StatusCode, text: &'static str) -> Response<BoxBody> {
    let mut response = Response::new(
        Full::new(Bytes::from_static(text.as_bytes()))
            .map_err(|never| match never {})
            .boxed(),
    );
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("text/plain"),
    );
    response
}

async fn handle(
    shared: Arc<Shared>,
    req: Request<Incoming>,
    stop: CancelToken,
) -> Response<BoxBody> {
    if !shared
        .token
        .as_ref()
        .is_some_and(|token| token.authorizes(req.headers()))
    {
        let mut response = text_response(
            StatusCode::PROXY_AUTHENTICATION_REQUIRED,
            "proxy authentication required",
        );
        response.headers_mut().insert(
            hyper::header::PROXY_AUTHENTICATE,
            hyper::header::HeaderValue::from_static("Basic realm=\"pandra\""),
        );
        return response;
    }
    if req.method() != Method::CONNECT {
        // A plain `http://` request, which the harness sends through `HTTP_PROXY`.
        return forward_plain(shared, req).await;
    }
    let origin = req.uri().authority().and_then(|authority| {
        Origin::new(Scheme::Https, authority.host(), authority.port_u16()?).ok()
    });
    let Some(origin) = origin else {
        return text_response(StatusCode::BAD_REQUEST, "CONNECT needs host:port");
    };
    tokio::spawn(after_connect(
        Arc::clone(&shared),
        hyper::upgrade::on(req),
        origin,
        stop,
    ));
    Response::new(
        Empty::<Bytes>::new()
            .map_err(|never| match never {})
            .boxed(),
    )
}

async fn after_connect(
    shared: Arc<Shared>,
    on_upgrade: hyper::upgrade::OnUpgrade,
    origin: Origin,
    stop: CancelToken,
) {
    let Ok(upgraded) = on_upgrade.await else {
        return;
    };
    let mut io = TokioIo::new(upgraded);
    let intercepted = shared.intercepts(&origin);
    if intercepted {
        let upstream = shared.upstream.clone();
        serve_tls(shared, upstream, io, origin, stop).await;
        return;
    }
    let tunnel = async {
        match open_tunnel(&shared.policy, &origin, CONNECT_TIMEOUT).await {
            Ok(mut upstream) => {
                let _ = tokio::io::copy_bidirectional(&mut io, &mut upstream).await;
            }
            Err(reason) => shared.events.connection_failed(ConnectionFailure::Failed {
                origin: origin.clone(),
                reason,
            }),
        }
    };
    // A tunnel still opening or copying when the run lets go of the proxy ends with it.
    tokio::select! {
        () = tunnel => {}
        () = stop.cancelled() => {}
    }
}
