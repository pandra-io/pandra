//! The guest's network through one `NETLINK_ROUTE` socket: the loopback and `eth0` up, the
//! address, and the default route, with messages built from `linux/rtnetlink.h`, since the image
//! has no `ip` and `rustix` has no route call.

use std::io;
use std::os::fd::{AsFd, OwnedFd};

use rustix::net::netlink::SocketAddrNetlink;
use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketType, bind, recv, send, socket};

use crate::boot::GuestNetwork;

const RTM_NEWLINK: u16 = 16;
const RTM_NEWADDR: u16 = 20;
const RTM_NEWROUTE: u16 = 24;
const NLMSG_ERROR: u16 = 2;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_ACK: u16 = 0x4;
const NLM_F_REPLACE: u16 = 0x100;
const NLM_F_CREATE: u16 = 0x400;
const AF_UNSPEC: u8 = 0;
const AF_INET: u8 = 2;
const IFF_UP: u32 = 0x1;
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const RTA_OIF: u16 = 4;
const RTA_GATEWAY: u16 = 5;
const RT_TABLE_MAIN: u8 = 254;
const RTPROT_BOOT: u8 = 3;
const RT_SCOPE_UNIVERSE: u8 = 0;
const RTN_UNICAST: u8 = 1;
/// The length of `struct nlmsghdr`.
const HEADER_LEN: usize = 16;

/// Brings `lo` and `eth0` up, gives `eth0` the address, and adds the default route.
pub(crate) fn configure_network(network: &GuestNetwork) -> io::Result<()> {
    let socket = socket(AddressFamily::NETLINK, SocketType::RAW, None)?;
    bind(&socket, &SocketAddrNetlink::new(0, 0))?;
    let mut route = Route { socket, seq: 0 };
    let lo = rustix::net::netdevice::name_to_index(&route.socket, "lo")?;
    let eth0 = rustix::net::netdevice::name_to_index(&route.socket, "eth0")?;
    for index in [lo, eth0] {
        route.request(RTM_NEWLINK, 0, &link_up(index)?)?;
    }
    let address = network.address.octets();
    let mut body = vec![AF_INET, network.prefix_len, 0, RT_SCOPE_UNIVERSE];
    body.extend_from_slice(&eth0.to_ne_bytes());
    attribute(&mut body, IFA_LOCAL, &address);
    attribute(&mut body, IFA_ADDRESS, &address);
    route.request(RTM_NEWADDR, NLM_F_CREATE | NLM_F_REPLACE, &body)?;
    let mut body = vec![
        AF_INET,
        0,
        0,
        0,
        RT_TABLE_MAIN,
        RTPROT_BOOT,
        RT_SCOPE_UNIVERSE,
        RTN_UNICAST,
    ];
    body.extend_from_slice(&0u32.to_ne_bytes());
    attribute(&mut body, RTA_GATEWAY, &network.gateway.octets());
    attribute(&mut body, RTA_OIF, &eth0.to_ne_bytes());
    route.request(RTM_NEWROUTE, NLM_F_CREATE | NLM_F_REPLACE, &body)
}

/// `struct ifinfomsg` that sets `IFF_UP` on the interface `index`.
fn link_up(index: u32) -> io::Result<Vec<u8>> {
    let index = i32::try_from(index).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut body = vec![AF_UNSPEC, 0, 0, 0];
    body.extend_from_slice(&index.to_ne_bytes());
    body.extend_from_slice(&IFF_UP.to_ne_bytes());
    body.extend_from_slice(&IFF_UP.to_ne_bytes());
    Ok(body)
}

/// Appends a `struct rtattr` with `data`, padded to 4 bytes.
fn attribute(body: &mut Vec<u8>, kind: u16, data: &[u8]) {
    let len = u16::try_from(4 + data.len()).expect("an attribute of a few bytes");
    body.extend_from_slice(&len.to_ne_bytes());
    body.extend_from_slice(&kind.to_ne_bytes());
    body.extend_from_slice(data);
    body.resize(body.len().next_multiple_of(4), 0);
}

struct Route {
    socket: OwnedFd,
    seq: u32,
}

impl Route {
    /// Sends one request and waits for its acknowledgment.
    fn request(&mut self, kind: u16, flags: u16, body: &[u8]) -> io::Result<()> {
        self.seq += 1;
        let len = u32::try_from(HEADER_LEN + body.len())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut message = Vec::with_capacity(HEADER_LEN + body.len());
        message.extend_from_slice(&len.to_ne_bytes());
        message.extend_from_slice(&kind.to_ne_bytes());
        message.extend_from_slice(&(NLM_F_REQUEST | NLM_F_ACK | flags).to_ne_bytes());
        message.extend_from_slice(&self.seq.to_ne_bytes());
        message.extend_from_slice(&0u32.to_ne_bytes());
        message.extend_from_slice(body);
        send(self.socket.as_fd(), &message, SendFlags::empty())?;
        let mut buffer = [0u8; 8192];
        loop {
            let (received, _) = recv(self.socket.as_fd(), &mut buffer[..], RecvFlags::empty())?;
            if let Some(result) = acknowledgment(&buffer[..received], self.seq) {
                return result;
            }
        }
    }
}

/// The result of the acknowledgment of request `seq` among the messages in `bytes`, if any.
fn acknowledgment(mut bytes: &[u8], seq: u32) -> Option<io::Result<()>> {
    while bytes.len() >= HEADER_LEN {
        let word = |at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
        let len = usize::try_from(word(0)).ok()?;
        let kind = u16::from_ne_bytes([bytes[4], bytes[5]]);
        if len < HEADER_LEN || len > bytes.len() {
            return Some(Err(io::Error::from(io::ErrorKind::InvalidData)));
        }
        if kind == NLMSG_ERROR && word(8) == seq && len >= HEADER_LEN + 4 {
            let error = i32::from_ne_bytes(word(HEADER_LEN).to_ne_bytes());
            return Some(match error {
                0 => Ok(()),
                error => Err(io::Error::from_raw_os_error(error.saturating_neg())),
            });
        }
        bytes = &bytes[len.next_multiple_of(4).min(bytes.len())..];
    }
    None
}
