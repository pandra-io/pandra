//! The rules of a run: which names, addresses, and host ports a guest may connect to.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::RwLock;
use std::time::Instant;

use crate::destination::{Destination, HostPattern};
use crate::dns::{HOST_ALIAS_NAME, Names, Standing};
use crate::{NetConfig, Refusal, RefusalReason, Target, is_local};

/// What the rules allow besides their listed destinations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Only the listed destinations.
    Listed,
    /// Every name on every port, besides the listed destinations; a local address or the
    /// host's loopback still needs a destination of its own.
    AllPublic,
}

/// A run's rules, shared between the network stack and whatever adds to them while the run
/// goes on. The lock is never held across an await.
#[derive(Debug)]
pub struct Rules {
    inner: RwLock<Inner>,
}

/// The destinations, indexed so that a question never scans them: it costs one hash of the name
/// and one hash of each suffix of it that starts after a dot and has the length of a wildcard's
/// suffix, so at most the 127 suffixes of a 253-byte name, whatever the number of destinations.
/// The stack asks once per name an address was resolved for.
#[derive(Debug)]
struct Inner {
    scope: Scope,
    /// The ports of each name.
    names: HashMap<String, BTreeSet<u16>>,
    /// The ports of each wildcard, by the suffix after `*.`.
    wildcards: HashMap<String, BTreeSet<u16>>,
    /// The lengths of the wildcards' suffixes: a name is looked up only where its rest has one.
    suffix_lens: BTreeSet<usize>,
    addrs: HashSet<(Ipv4Addr, u16)>,
    host_ports: BTreeSet<u16>,
}

impl Inner {
    /// The index of `scope` and `destinations`.
    fn with(scope: Scope, destinations: Vec<Destination>) -> Inner {
        let mut inner = Inner {
            scope,
            names: HashMap::new(),
            wildcards: HashMap::new(),
            suffix_lens: BTreeSet::new(),
            addrs: HashSet::new(),
            host_ports: BTreeSet::new(),
        };
        for destination in destinations {
            inner.insert(destination);
        }
        inner
    }

    fn insert(&mut self, destination: Destination) {
        let (host, port) = destination.into_parts();
        match host {
            HostPattern::Name(name) => {
                self.names.entry(name).or_default().insert(port);
            }
            HostPattern::Wildcard(suffix) => {
                self.suffix_lens.insert(suffix.len());
                self.wildcards.entry(suffix).or_default().insert(port);
            }
            HostPattern::Ip(addr) => {
                self.addrs.insert((addr, port));
            }
            HostPattern::Localhost => {
                self.host_ports.insert(port);
            }
        }
    }

    /// The port sets of every rule that matches `name`: its own, and each wildcard whose
    /// suffix follows a label of it (so `*.example.com` matches `a.b.example.com`, not
    /// `example.com` or `notexample.com`).
    fn ports_of<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a BTreeSet<u16>> {
        let wildcards = name
            .match_indices('.')
            .filter(|&(dot, _)| dot > 0 && self.suffix_lens.contains(&(name.len() - dot - 1)))
            .filter_map(|(dot, _)| self.wildcards.get(&name[dot + 1..]));
        self.names.get(name).into_iter().chain(wildcards)
    }
}

impl Rules {
    /// Rules of a scope and a list of destinations.
    pub fn new(scope: Scope, destinations: Vec<Destination>) -> Rules {
        Rules {
            inner: RwLock::new(Inner::with(scope, destinations)),
        }
    }

    /// Replaces the scope and every destination in one step, so a question asked meanwhile is
    /// answered by the old rules or the new ones, never a mix.
    pub fn replace(&self, scope: Scope, destinations: Vec<Destination>) {
        let inner = Inner::with(scope, destinations);
        *self.write() = inner;
    }

    /// Adds a destination; one already there changes nothing.
    pub fn allow(&self, destination: Destination) {
        self.write().insert(destination);
    }

    /// Whether some rule allows `name` on some port: the question a lookup asks. `name` is
    /// lower case without a trailing dot.
    pub fn knows_name(&self, name: &str) -> bool {
        let inner = self.read();
        inner.scope == Scope::AllPublic || inner.ports_of(name).next().is_some()
    }

    /// Whether some rule allows `name` on `port`. `name` is lower case without a trailing dot.
    pub fn allows_name(&self, name: &str, port: u16) -> bool {
        let inner = self.read();
        inner.scope == Scope::AllPublic || inner.ports_of(name).any(|ports| ports.contains(&port))
    }

    /// Whether an address rule allows `addr` on `port`; the scope plays no part.
    pub fn allows_ip(&self, addr: Ipv4Addr, port: u16) -> bool {
        self.read().addrs.contains(&(addr, port))
    }

    /// Whether a `localhost:PORT` rule allows the host's loopback on `port`.
    pub fn allows_host_port(&self, port: u16) -> bool {
        self.read().host_ports.contains(&port)
    }

    /// Whether any `localhost` rule exists: whether `host.pandra.internal` resolves.
    pub fn allows_any_host_port(&self) -> bool {
        !self.read().host_ports.is_empty()
    }

    /// The scope.
    pub fn scope(&self) -> Scope {
        self.read().scope
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Inner> {
        self.inner.read().expect("the rules' lock is not poisoned")
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Inner> {
        self.inner.write().expect("the rules' lock is not poisoned")
    }
}

/// The decision for a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Admission {
    Allow(Target),
    Refuse(Refusal),
}

/// Decides a connection to `remote` by its address and port: no I/O, no await.
pub(crate) fn admit(
    rules: &Rules,
    names: &Names,
    config: &NetConfig,
    remote: SocketAddrV4,
    now: Instant,
) -> Admission {
    let (addr, port) = (*remote.ip(), remote.port());
    let allow = |name: Option<String>| Admission::Allow(Target { name, addr, port });
    let refuse = |host: String, reason| {
        Admission::Refuse(Refusal {
            host,
            port: Some(port),
            reason,
        })
    };
    if addr == config.host_alias {
        return if rules.allows_host_port(port) {
            allow(Some(HOST_ALIAS_NAME.to_owned()))
        } else {
            refuse("localhost".to_owned(), RefusalReason::NotAllowed)
        };
    }
    if addr == config.gateway || addr == config.guest {
        return refuse(addr.to_string(), RefusalReason::LocalAddress);
    }
    if rules.allows_ip(addr, port) {
        return allow(None);
    }
    let names = names.names_of(addr, now);
    if let Some((name, _)) = names
        .iter()
        .find(|&&(name, standing)| standing == Standing::Reachable && rules.allows_name(name, port))
    {
        return allow(Some((*name).to_owned()));
    }
    if let Some((name, _)) = names
        .iter()
        .find(|(name, standing)| *standing == Standing::Local && rules.knows_name(name))
    {
        return refuse((*name).to_owned(), RefusalReason::ResolvesToLocal(addr));
    }
    if let Some((name, _)) = names
        .iter()
        .find(|(_, standing)| *standing == Standing::Reachable)
    {
        return refuse((*name).to_owned(), RefusalReason::NotAllowed);
    }
    if is_local(addr, &config.host_addrs) {
        return refuse(addr.to_string(), RefusalReason::LocalAddress);
    }
    if rules.scope() == Scope::AllPublic {
        return allow(None);
    }
    refuse(addr.to_string(), RefusalReason::NotResolved)
}

#[cfg(test)]
mod tests;
