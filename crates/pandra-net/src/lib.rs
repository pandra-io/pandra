//! The user-space network of a microVM run: Ethernet frames in and out, TCP flows handed out as
//! streams, name resolution at the gateway, the server name of a TLS handshake, and the rules that
//! allow or refuse a destination.
//!
//! The crate has no TLS and no HTTP, and knows nothing of sessions, credentials, presets, or
//! harnesses: what is allowed comes in as [`Rules`].

use std::future::Future;
use std::io;
use std::net::Ipv4Addr;
use std::pin::Pin;

use tokio::io::{AsyncRead, AsyncWrite};

mod balanced;
mod destination;
mod device;
mod dns;
mod flow;
mod frame;
mod local;
mod publish;
mod rules;
mod sni;
mod stack;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    balanced::balanced,
    destination::{Destination, HostPattern, ParseDestinationError},
    dns::MAX_LOOKUPS,
    flow::TcpFlow,
    local::is_local,
    publish::MAX_PUBLISHED_CONNECTIONS,
    rules::{Rules, Scope},
    stack::{GUEST_HANDSHAKE_TIMEOUT, Limits, MAX_CONNECTIONS, MAX_PENDING, Stack},
};

/// The guest's side of the network, as the host writes it into the boot file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetConfig {
    /// The guest's address in its /24.
    pub guest: Ipv4Addr,
    /// The gateway and resolver address.
    pub gateway: Ipv4Addr,
    /// The address under which the guest reaches the host's loopback.
    pub host_alias: Ipv4Addr,
    /// The IP MTU; the largest frame is this plus the Ethernet header.
    pub mtu: usize,
    /// The host's own interface addresses, which are local like loopback.
    pub host_addrs: Vec<Ipv4Addr>,
}

impl Default for NetConfig {
    fn default() -> NetConfig {
        NetConfig {
            guest: Ipv4Addr::new(192, 168, 127, 2),
            gateway: Ipv4Addr::new(192, 168, 127, 1),
            host_alias: Ipv4Addr::new(192, 168, 127, 254),
            mtu: 1500,
            host_addrs: Vec::new(),
        }
    }
}

/// A boxed future an [`Egress`] returns; written out, so the crate needs no futures crate.
pub type EgressFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A connection [`Egress::dial`] opened.
pub type BoxIo = Box<dyn Io>;

/// A byte stream both ways, as a connection upstream is.
pub trait Io: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

/// Where an allowed connection goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The allowed name the address was resolved for, or the server name the client's TLS
    /// handshake sent; `None` under an address rule or the open scope.
    pub name: Option<String>,
    /// The address the guest connected to.
    pub addr: Ipv4Addr,
    /// The port the guest connected to.
    pub port: u16,
}

/// What lies past the stack: the host's resolver, the real connections, and the record of
/// refusals. Implemented by the run that owns the stack.
pub trait Egress: Send + Sync {
    /// Looks up an allowed name on the host. The name is absolute, with its trailing dot, and
    /// is looked up as it is, never with the host's search domains.
    fn resolve(&self, name: &str) -> EgressFuture<'_, io::Result<Vec<Ipv4Addr>>>;
    /// Opens the real connection, through the user's proxy when one applies.
    fn dial(&self, target: &Target) -> EgressFuture<'_, io::Result<BoxIo>>;
    /// Whether the connection goes to an origin Pandra decrypts, which [`Egress::serve`] then
    /// serves instead of a dial.
    fn intercept(&self, target: &Target) -> bool;
    /// Whether any origin Pandra decrypts has this port: the server name is then read first on
    /// every connection to the port.
    fn decrypts_port(&self, port: u16) -> bool;
    /// Serves a flow to an origin Pandra decrypts.
    fn serve(&self, flow: TcpFlow, target: Target) -> EgressFuture<'_, ()>;
    /// Hears of every refusal, on the stack's thread; it must not block.
    fn refused(&self, refusal: &Refusal);
}

/// A destination the stack refused.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Refusal {
    /// A name, or an address in dotted form.
    pub host: String,
    /// The port; `None` only for a name refused at lookup.
    pub port: Option<u16>,
    /// Why it was refused.
    pub reason: RefusalReason,
}

/// Why a destination was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefusalReason {
    /// No rule allows the name, so it was not looked up.
    NameNotAllowed,
    /// The name or the host's port is not allowed on this port.
    NotAllowed,
    /// The address was not resolved for an allowed name.
    NotResolved,
    /// The address is local and no address rule names it.
    LocalAddress,
    /// The allowed name resolved to this local address.
    ResolvesToLocal(Ipv4Addr),
    /// The TLS server name is not allowed.
    ServerNameNotAllowed,
    /// The TLS handshake sent no server name.
    NoServerName,
    /// The connection did not start with a TLS handshake.
    NotTls,
}

impl RefusalReason {
    /// The reason as a warning's message gives it, after the destination.
    pub fn as_str(self) -> &'static str {
        match self {
            RefusalReason::NameNotAllowed => "the name is not allowed",
            RefusalReason::NotAllowed => "the destination is not allowed",
            RefusalReason::NotResolved => "the address was not resolved for an allowed name",
            RefusalReason::LocalAddress => "a local address",
            RefusalReason::ResolvesToLocal(_) => "resolves to a local address",
            RefusalReason::ServerNameNotAllowed => "the TLS server name is not allowed",
            RefusalReason::NoServerName => "the TLS handshake names no server",
            RefusalReason::NotTls => "not a TLS handshake",
        }
    }
}
