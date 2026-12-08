//! What lies past a VM run's network stack: the host's resolver for allowed names, the real
//! connections, the run's record of refused destinations, and the host's own addresses.

use std::collections::HashSet;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pandra_http::NetPolicy;
use pandra_net::{BoxIo, Egress, EgressFuture, Limits, NetConfig, Refusal, Target, TcpFlow};
use pandra_package::Untrusted;
use pandra_protocol::{CommandLine, ErrorCode, Event, Issue, IssueCode, RefusedDestination};
use pandra_proxy::{Origin, Scheme, StreamProxy};
use pandra_state::SessionRecord;
use serde_json::json;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;

use super::network::allow_command;
use crate::context::failpoint::{self, Failpoint};
use crate::problems::{Problems, issue};
use crate::remedy::pandra_command;
use crate::session::session_selector;
use crate::{Context, EventSink, OpError};

/// The refused destinations a run keeps, each `(host, port)` once; refusals of others are counted.
pub(crate) const MAX_REFUSED_DESTINATIONS: usize = 1000;

/// How long a connection upstream may take to open, as the secret proxy's.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// The descriptors kept for the rest of Pandra's process when the guest's connections are counted.
const DESCRIPTOR_RESERVE: u64 = 256;

/// The soft limit of open descriptors a VM run raises the process's to, within the hard limit.
const DESCRIPTOR_TARGET: u64 = 4096;

/// The record of a run's refusals: the destinations in the order refused, at most
/// [`MAX_REFUSED_DESTINATIONS`], and the refusals of every destination past them.
#[derive(Debug, Default)]
struct Record {
    refusals: Vec<Refusal>,
    seen: HashSet<(String, Option<u16>)>,
    beyond: u64,
}

/// A VM run's egress: one per run, holding its upstream policy, its secret proxy, and its record
/// of refusals.
pub(crate) struct RunEgress {
    /// Where the warning of each newly refused destination goes.
    events: Arc<dyn EventSink>,
    /// `pandra policy allow host SESSION`, which each allow command extends.
    allow_prefix: CommandLine,
    policy: NetPolicy,
    proxy: Arc<StreamProxy>,
    host_alias: Ipv4Addr,
    /// One permit per lookup on the host, held until the host's resolver returns, also after the
    /// stack gave up waiting for it.
    lookups: Arc<Semaphore>,
    record: Mutex<Record>,
    /// The plan the VM started with and what was approved since.
    approvals: Mutex<approvals::EgressPolicy>,
}

/// Shows no binding and no destination: the proxy holds credentials, and the record what the
/// guest chose.
impl fmt::Debug for RunEgress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunEgress").finish_non_exhaustive()
    }
}

impl RunEgress {
    pub(crate) fn new(
        cx: &Context,
        (policy, proxy): (NetPolicy, Arc<StreamProxy>),
        session: &SessionRecord,
    ) -> RunEgress {
        let allow_prefix = pandra_command(
            cx,
            [
                "policy".to_owned(),
                "allow".to_owned(),
                "host".to_owned(),
                session_selector(session),
            ],
        );
        RunEgress {
            events: cx.shared_events(),
            allow_prefix,
            policy,
            proxy,
            host_alias: NetConfig::default().host_alias,
            lookups: Arc::new(Semaphore::new(pandra_net::MAX_LOOKUPS)),
            record: Mutex::new(Record::default()),
            approvals: Mutex::default(),
        }
    }

    /// The refused destinations, each with the command that allows it, as the run's end lists
    /// them.
    pub(crate) fn refused_destinations(&self) -> Vec<RefusedDestination> {
        self.refusals()
            .iter()
            .map(|refusal| self.refused_destination(refusal))
            .collect()
    }

    fn refused_destination(&self, refusal: &Refusal) -> RefusedDestination {
        RefusedDestination {
            host: refusal.host.clone(),
            port: refusal.port,
            allow_command: allow_command(&self.allow_prefix, refusal)
                .map(|command| command.render()),
        }
    }

    /// The refused destinations, in the order refused, at most [`MAX_REFUSED_DESTINATIONS`].
    pub(crate) fn refusals(&self) -> Vec<Refusal> {
        self.record
            .lock()
            .expect("the record's lock is not poisoned")
            .refusals
            .clone()
    }

    /// The refusals of destinations past the record.
    pub(crate) fn refused_beyond_limit(&self) -> u64 {
        self.record
            .lock()
            .expect("the record's lock is not poisoned")
            .beyond
    }

    /// Records `refusal`; returns whether it is a destination new to the record.
    fn record(&self, refusal: &Refusal) -> bool {
        let mut record = self
            .record
            .lock()
            .expect("the record's lock is not poisoned");
        let key = (refusal.host.clone(), refusal.port);
        if record.seen.contains(&key) {
            return false;
        }
        if record.refusals.len() >= MAX_REFUSED_DESTINATIONS {
            record.beyond += 1;
            return false;
        }
        record.seen.insert(key);
        record.refusals.push(refusal.clone());
        true
    }
}

impl Egress for RunEgress {
    fn resolve(&self, name: &str) -> EgressFuture<'_, io::Result<Vec<Ipv4Addr>>> {
        let name = name.to_owned();
        let lookups = Arc::clone(&self.lookups);
        Box::pin(async move {
            let permit = lookups
                .acquire_owned()
                .await
                .map_err(|_| io::Error::other("the lookups ended"))?;
            // The permit goes with the blocking lookup, so a lookup the stack stopped waiting for
            // keeps its slot until the host's resolver returns.
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let mut addresses: Vec<Ipv4Addr> = Vec::new();
                for address in (name.as_str(), 0).to_socket_addrs()? {
                    if let IpAddr::V4(v4) = address.ip()
                        && !addresses.contains(&v4)
                    {
                        addresses.push(v4);
                    }
                }
                Ok(addresses)
            })
            .await
            .map_err(io::Error::other)?
        })
    }

    fn dial(&self, target: &Target) -> EgressFuture<'_, io::Result<BoxIo>> {
        let target = target.clone();
        Box::pin(async move {
            // The host's alias reaches only the host's loopback, never through the user's proxy.
            if target.addr == self.host_alias {
                let stream = tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    TcpStream::connect((Ipv4Addr::LOCALHOST, target.port)),
                )
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "the connection timed out")
                })??;
                let stream: BoxIo = Box::new(stream);
                return Ok(stream);
            }
            let stream = pandra_proxy::dial(
                &self.policy,
                SocketAddr::from((target.addr, target.port)),
                target.name.as_deref(),
                CONNECT_TIMEOUT,
            )
            .await?;
            let stream: BoxIo = Box::new(stream);
            Ok(stream)
        })
    }

    fn intercept(&self, target: &Target) -> bool {
        target.name.as_deref().is_some_and(|name| {
            Origin::new(Scheme::Https, name, target.port)
                .is_ok_and(|origin| self.proxy.intercepts(&origin))
        })
    }

    fn decrypts_port(&self, port: u16) -> bool {
        self.proxy.intercepts_port(port)
    }

    fn serve(&self, flow: TcpFlow, target: Target) -> EgressFuture<'_, ()> {
        let origin = target
            .name
            .as_deref()
            .and_then(|name| Origin::new(Scheme::Https, name, target.port).ok());
        let served = origin.map(|origin| self.proxy.serve(flow, origin, IpAddr::from(target.addr)));
        Box::pin(async move {
            if let Some(served) = served {
                served.await;
            }
        })
    }

    fn refused(&self, refusal: &Refusal) {
        // The warning goes out once the record's lock is released.
        if self.record(refusal) {
            self.events.emit(Event::Warning(refusal_warning(
                refusal,
                self.refused_destination(refusal),
            )));
            self.ask(refusal);
        }
    }
}

/// The `destination_refused` warning of `refusal`, the guest's host escaped.
fn refusal_warning(refusal: &Refusal, destination: RefusedDestination) -> Issue {
    let host = Untrusted(&refusal.host);
    let message = match refusal.port {
        Some(port) => format!(
            "refused a connection to {host}:{port}: {}",
            refusal.reason.as_str()
        ),
        None => format!("refused the lookup of {host}: {}", refusal.reason.as_str()),
    };
    Issue {
        code: IssueCode::DestinationRefused,
        message,
        details: serde_json::to_value(destination).ok(),
    }
}

/// Every IPv4 address of the host's interfaces, which the stack refuses as local.
///
/// # Errors
///
/// `vm_start_failed` when they cannot be read, since the stack would then reach them.
pub(crate) fn host_addrs(cx: &Context) -> Result<Vec<Ipv4Addr>, OpError> {
    let addresses = if failpoint::fails(cx, Failpoint::HostAddressesUnreadable) {
        Err(nix::errno::Errno::EIO)
    } else {
        nix::ifaddrs::getifaddrs()
    };
    let addresses = addresses.map_err(|error| {
        OpError::new(
            ErrorCode::VmStartFailed,
            format!("the host's addresses cannot be read: {error}"),
        )
    })?;
    let mut found: Vec<Ipv4Addr> = Vec::new();
    for interface in addresses {
        if let Some(address) = interface
            .address
            .as_ref()
            .and_then(|address| address.as_sockaddr_in())
        {
            let ip = address.ip();
            if !found.contains(&ip) {
                found.push(ip);
            }
        }
    }
    Ok(found)
}

/// The host's addresses as [`host_addrs`] reads them, for a plan the launch checks again: a
/// failure to read them is a problem of the plan, as the launch would refuse the run.
pub(crate) fn planned_host_addrs(cx: &Context, problems: &mut Problems) -> Vec<Ipv4Addr> {
    host_addrs(cx).unwrap_or_else(|error| {
        problems.add(
            issue(IssueCode::IoError, error.message().to_owned(), json!({})),
            [],
        );
        Vec::new()
    })
}

/// Raises the process's soft limit of open descriptors to [`DESCRIPTOR_TARGET`] within the hard
/// limit, before a VM run binds its published ports, and returns the soft limit then in force;
/// `None` is no limit.
pub(crate) fn raise_descriptor_limit() -> Option<u64> {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let limit = getrlimit(Resource::Nofile);
    let target = limit
        .maximum
        .map_or(DESCRIPTOR_TARGET, |hard| hard.min(DESCRIPTOR_TARGET));
    match limit.current {
        Some(soft) if soft < target => {
            let raised = Rlimit {
                current: Some(target),
                maximum: limit.maximum,
            };
            setrlimit(Resource::Nofile, raised).map_or(Some(soft), |()| Some(target))
        }
        other => other,
    }
}

/// The stack's limits of a run, from the descriptors the soft limit `soft` leaves past
/// [`DESCRIPTOR_RESERVE`] and the run's `listeners`, each guest or published connection holding
/// one: with a listener, half of them, at most [`pandra_net::MAX_PUBLISHED_CONNECTIONS`], for
/// published connections, and the rest, at most [`pandra_net::MAX_CONNECTIONS`], for guest
/// connections; `None` is no limit.
pub(crate) fn limits_for(soft: Option<u64>, listeners: usize) -> Limits {
    let available = soft.map_or(usize::MAX, |soft| {
        let left = soft
            .saturating_sub(DESCRIPTOR_RESERVE)
            .saturating_sub(u64::try_from(listeners).unwrap_or(u64::MAX));
        usize::try_from(left).unwrap_or(usize::MAX)
    });
    let published = if listeners == 0 {
        0
    } else {
        (available / 2).min(pandra_net::MAX_PUBLISHED_CONNECTIONS)
    };
    Limits {
        connections: (available - published).min(pandra_net::MAX_CONNECTIONS),
        published,
        ..Limits::default()
    }
}

mod approvals;
#[cfg(test)]
mod tests;
