//! Name resolution at the gateway: queries from the guest, answers Pandra writes itself, and the
//! memory of which addresses each allowed name resolved to.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use smoltcp::phy::ChecksumCapabilities;
use smoltcp::wire::{
    EthernetAddress, EthernetFrame, EthernetProtocol, EthernetRepr, IpProtocol, Ipv4Packet,
    Ipv4Repr, UdpPacket, UdpRepr,
};

use crate::frame::ETHERNET_HEADER_BYTES;
use crate::stack::GATEWAY_MAC;
use crate::{Egress, NetConfig, Refusal, RefusalReason, Rules, is_local};

pub(crate) const MAX_DNS_MESSAGE_BYTES: usize = 512;
/// The TTL written into an answer; nothing is cached for it.
pub(crate) const ANSWER_TTL: Duration = Duration::from_secs(60);
/// How long an answered address stays reachable after its last answer.
pub(crate) const REMEMBER_FOR: Duration = Duration::from_secs(600);
pub(crate) const MAX_NAMES: usize = 4096;
/// More than one answer holds; the oldest unpinned address of the name goes first.
pub(crate) const MAX_ADDRS_PER_NAME: usize = 32;
/// Names being resolved at once; a query past it is dropped.
pub const MAX_LOOKUPS: usize = 256;
/// Queries joined to one running lookup; more are dropped.
pub(crate) const MAX_WAITING_QUERIES: usize = 8;
/// Then the answer is a server failure.
pub(crate) const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const HOST_ALIAS_NAME: &str = "host.pandra.internal";

const HEADER_BYTES: usize = 12;
const ANSWER_BYTES: usize = 16;
const MAX_NAME_BYTES: usize = 253;
const MAX_LABEL_BYTES: u8 = 63;
const TYPE_A: u16 = 1;
const CLASS_IN: u16 = 1;
const DNS_PORT: u16 = 53;

/// One question from the guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Query {
    pub(crate) id: u16,
    pub(crate) recursion_desired: bool,
    /// Lower case, without a trailing dot.
    pub(crate) name: String,
    pub(crate) qtype: u16,
    pub(crate) qclass: u16,
    /// The question section's bytes as sent.
    pub(crate) question: Vec<u8>,
}

/// Reads a query; `None` drops the datagram without an answer.
pub(crate) fn parse_query(message: &[u8]) -> Option<Query> {
    if !(HEADER_BYTES..=MAX_DNS_MESSAGE_BYTES).contains(&message.len()) {
        return None;
    }
    let word = |at: usize| u16::from_be_bytes([message[at], message[at + 1]]);
    let flags = word(2);
    if flags & 0x8000 != 0 || (flags >> 11) & 0x0f != 0 {
        return None;
    }
    // One question, no answer or authority, and at most an EDNS record, which is not read.
    let (questions, answers, authorities, additional) = (word(4), word(6), word(8), word(10));
    if questions != 1 || answers != 0 || authorities != 0 || additional > 1 {
        return None;
    }
    let mut at = HEADER_BYTES;
    let mut name = String::new();
    loop {
        let len = *message.get(at)?;
        at += 1;
        if len == 0 {
            break;
        }
        if len > MAX_LABEL_BYTES {
            return None;
        }
        let label = message.get(at..at + usize::from(len))?;
        if !label
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
        {
            return None;
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.extend(label.iter().map(|b| char::from(b.to_ascii_lowercase())));
        if name.len() > MAX_NAME_BYTES {
            return None;
        }
        at += usize::from(len);
    }
    if name.is_empty() {
        return None;
    }
    let tail = message.get(at..at + 4)?;
    Some(Query {
        id: word(0),
        recursion_desired: flags & 0x0100 != 0,
        name,
        qtype: u16::from_be_bytes([tail[0], tail[1]]),
        qclass: u16::from_be_bytes([tail[2], tail[3]]),
        question: message[HEADER_BYTES..at + 4].to_vec(),
    })
}

/// What the gateway answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reply {
    Addresses(Vec<Ipv4Addr>),
    Empty,
    NoSuchName,
    ServerFailure,
}

/// Writes the answer to `query`, never longer than [`MAX_DNS_MESSAGE_BYTES`]: as many addresses
/// as fit, the rest left out.
pub(crate) fn write_reply(query: &Query, reply: &Reply) -> Vec<u8> {
    let (rcode, addrs): (u16, &[Ipv4Addr]) = match reply {
        Reply::Addresses(addrs) => (0, addrs),
        Reply::Empty => (0, &[]),
        Reply::ServerFailure => (2, &[]),
        Reply::NoSuchName => (3, &[]),
    };
    let room =
        MAX_DNS_MESSAGE_BYTES.saturating_sub(HEADER_BYTES + query.question.len()) / ANSWER_BYTES;
    let addrs = &addrs[..addrs.len().min(room)];
    let flags = 0x8000 | u16::from(query.recursion_desired) << 8 | 0x0080 | rcode;
    let count = u16::try_from(addrs.len()).expect("at most 31 answers fit");
    let mut message = Vec::with_capacity(MAX_DNS_MESSAGE_BYTES);
    for word in [query.id, flags, 1, count, 0, 0] {
        message.extend_from_slice(&word.to_be_bytes());
    }
    message.extend_from_slice(&query.question);
    let ttl = u32::try_from(ANSWER_TTL.as_secs()).expect("a TTL of a minute");
    for addr in addrs {
        message.extend_from_slice(&[0xc0, 0x0c]);
        message.extend_from_slice(&TYPE_A.to_be_bytes());
        message.extend_from_slice(&CLASS_IN.to_be_bytes());
        message.extend_from_slice(&ttl.to_be_bytes());
        message.extend_from_slice(&4u16.to_be_bytes());
        message.extend_from_slice(&addr.octets());
    }
    message
}

/// Whether a remembered address may be reached through its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Standing {
    Reachable,
    /// The name resolved to a local address, kept only to explain the refusal.
    Local,
}

#[derive(Debug)]
struct Remembered {
    addr: Ipv4Addr,
    standing: Standing,
    answered: Instant,
    pins: u32,
}

impl Remembered {
    fn live(&self, now: Instant) -> bool {
        self.pins > 0 || now.saturating_duration_since(self.answered) < REMEMBER_FOR
    }
}

#[derive(Debug)]
struct NameEntry {
    last_answer: Instant,
    addrs: Vec<Remembered>,
}

/// The addresses each allowed name resolved to, in a bounded memory: at most [`MAX_NAMES`]
/// names with at most [`MAX_ADDRS_PER_NAME`] addresses each, and the reverse map of the same
/// pairs.
#[derive(Debug, Default)]
pub(crate) struct Names {
    by_name: HashMap<String, NameEntry>,
    by_addr: HashMap<Ipv4Addr, BTreeSet<String>>,
}

impl Names {
    /// Remembers an answer for `name`.
    pub(crate) fn remember(&mut self, name: &str, addrs: &[(Ipv4Addr, Standing)], now: Instant) {
        if !self.by_name.contains_key(name) && self.by_name.len() >= MAX_NAMES && !self.evict_one()
        {
            return;
        }
        let entry = self.by_name.entry(name.to_owned()).or_insert(NameEntry {
            last_answer: now,
            addrs: Vec::new(),
        });
        entry.last_answer = now;
        for &(addr, standing) in addrs {
            if let Some(known) = entry.addrs.iter_mut().find(|known| known.addr == addr) {
                known.standing = standing;
                known.answered = now;
            } else {
                entry.addrs.push(Remembered {
                    addr,
                    standing,
                    answered: now,
                    pins: 0,
                });
                self.by_addr
                    .entry(addr)
                    .or_default()
                    .insert(name.to_owned());
            }
        }
        let mut dropped = Vec::new();
        entry.addrs.retain(|known| {
            let keep = known.live(now);
            if !keep {
                dropped.push(known.addr);
            }
            keep
        });
        while entry.addrs.len() > MAX_ADDRS_PER_NAME {
            // The first of the oldest unpinned addresses, in the order they were added.
            let oldest = entry
                .addrs
                .iter()
                .enumerate()
                .filter(|(_, known)| known.pins == 0)
                .min_by_key(|(index, known)| (known.answered, *index));
            let Some((index, _)) = oldest else { break };
            dropped.push(entry.addrs.remove(index).addr);
        }
        for addr in dropped {
            self.forget_pair(name, addr);
        }
    }

    /// Evicts the name with the oldest last answer among those with no pinned address; false
    /// when every name has one.
    fn evict_one(&mut self) -> bool {
        let oldest = self
            .by_name
            .iter()
            .filter(|(_, entry)| entry.addrs.iter().all(|known| known.pins == 0))
            .min_by_key(|(_, entry)| entry.last_answer)
            .map(|(name, _)| name.clone());
        let Some(name) = oldest else { return false };
        if let Some(entry) = self.by_name.remove(&name) {
            for known in entry.addrs {
                self.forget_pair(&name, known.addr);
            }
        }
        true
    }

    fn forget_pair(&mut self, name: &str, addr: Ipv4Addr) {
        if let Some(names) = self.by_addr.get_mut(&addr) {
            names.remove(name);
            if names.is_empty() {
                self.by_addr.remove(&addr);
            }
        }
    }

    /// The names whose memory of `addr` is younger than [`REMEMBER_FOR`] or pinned, sorted by
    /// name.
    pub(crate) fn names_of(&self, addr: Ipv4Addr, now: Instant) -> Vec<(&str, Standing)> {
        let Some(names) = self.by_addr.get(&addr) else {
            return Vec::new();
        };
        names
            .iter()
            .filter_map(|name| {
                let known = self
                    .by_name
                    .get(name)?
                    .addrs
                    .iter()
                    .find(|k| k.addr == addr)?;
                known.live(now).then_some((name.as_str(), known.standing))
            })
            .collect()
    }

    /// Holds `addr` for `name` while a connection to it is open; counted, so two connections
    /// need two unpins.
    pub(crate) fn pin(&mut self, name: &str, addr: Ipv4Addr) {
        if let Some(known) = self.known_mut(name, addr) {
            known.pins += 1;
        }
    }

    pub(crate) fn unpin(&mut self, name: &str, addr: Ipv4Addr) {
        if let Some(known) = self.known_mut(name, addr) {
            known.pins = known.pins.saturating_sub(1);
        }
    }

    fn known_mut(&mut self, name: &str, addr: Ipv4Addr) -> Option<&mut Remembered> {
        self.by_name
            .get_mut(name)?
            .addrs
            .iter_mut()
            .find(|known| known.addr == addr)
    }
}

/// The host's lookup of an allowed name, under [`LOOKUP_TIMEOUT`].
pub(crate) async fn lookup(egress: &dyn Egress, name: &str) -> io::Result<Vec<Ipv4Addr>> {
    tokio::time::timeout(LOOKUP_TIMEOUT, egress.resolve(name))
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

/// A query waiting for its lookup, with where its answer goes.
#[derive(Debug)]
struct Waiting {
    query: Query,
    mac: EthernetAddress,
    port: u16,
}

/// What the gateway does with a query.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum QueryAction {
    /// Nothing: dropped, or joined to a running lookup.
    Nothing,
    /// One frame to send.
    Reply(Vec<u8>),
    /// A lookup of this name to start.
    Lookup(String),
}

/// The gateway's name service: the lookups running and the memory of names.
#[derive(Debug, Default)]
pub(crate) struct NameService {
    pub(crate) names: Names,
    lookups: HashMap<String, Vec<Waiting>>,
}

impl NameService {
    /// Serves one `Dns` frame.
    pub(crate) fn on_query(
        &mut self,
        frame: &[u8],
        config: &NetConfig,
        rules: &Rules,
        egress: &dyn Egress,
    ) -> QueryAction {
        let Some((mac, port, payload)) = datagram(frame) else {
            return QueryAction::Nothing;
        };
        let Some(query) = parse_query(payload) else {
            return QueryAction::Nothing;
        };
        let reply = |reply: &Reply| {
            QueryAction::Reply(reply_frame(config, mac, port, &write_reply(&query, reply)))
        };
        let is_a = query.qtype == TYPE_A && query.qclass == CLASS_IN;
        let known = if query.name == HOST_ALIAS_NAME {
            rules.allows_any_host_port()
        } else {
            rules.knows_name(&query.name)
        };
        if !known {
            egress.refused(&Refusal {
                host: query.name.clone(),
                port: None,
                reason: RefusalReason::NameNotAllowed,
            });
            return reply(&Reply::NoSuchName);
        }
        if !is_a {
            return reply(&Reply::Empty);
        }
        if query.name == HOST_ALIAS_NAME {
            return reply(&Reply::Addresses(vec![config.host_alias]));
        }
        if let Some(waiting) = self.lookups.get_mut(&query.name) {
            if waiting.len() < MAX_WAITING_QUERIES {
                waiting.push(Waiting { query, mac, port });
            }
            return QueryAction::Nothing;
        }
        if self.lookups.len() >= MAX_LOOKUPS {
            return QueryAction::Nothing;
        }
        let name = query.name.clone();
        self.lookups
            .insert(name.clone(), vec![Waiting { query, mac, port }]);
        QueryAction::Lookup(name)
    }

    /// Answers every query waiting for `name`, and remembers what the lookup gave. Returns the
    /// frames to send.
    pub(crate) fn on_resolved(
        &mut self,
        name: &str,
        result: io::Result<Vec<Ipv4Addr>>,
        config: &NetConfig,
        now: Instant,
    ) -> Vec<Vec<u8>> {
        let Some(waiting) = self.lookups.remove(name) else {
            return Vec::new();
        };
        let reply = match result {
            Ok(found) => {
                let mut addrs: Vec<Ipv4Addr> = Vec::new();
                for addr in found {
                    if !addrs.contains(&addr) && addrs.len() < MAX_ADDRS_PER_NAME {
                        addrs.push(addr);
                    }
                }
                let standings: Vec<(Ipv4Addr, Standing)> = addrs
                    .iter()
                    .map(|&addr| {
                        let standing = if is_local(addr, &config.host_addrs) {
                            Standing::Local
                        } else {
                            Standing::Reachable
                        };
                        (addr, standing)
                    })
                    .collect();
                self.names.remember(name, &standings, now);
                if addrs.is_empty() {
                    Reply::Empty
                } else {
                    Reply::Addresses(addrs)
                }
            }
            Err(_) => Reply::ServerFailure,
        };
        waiting
            .iter()
            .map(|w| reply_frame(config, w.mac, w.port, &write_reply(&w.query, &reply)))
            .collect()
    }
}

/// The source MAC, the source port, and the payload of a UDP datagram that `classify` called
/// `Dns`, when its IPv4 and UDP checksums hold.
fn datagram(frame: &[u8]) -> Option<(EthernetAddress, u16, &[u8])> {
    let ethernet = EthernetFrame::new_checked(frame).ok()?;
    let ip = Ipv4Packet::new_checked(ethernet.payload()).ok()?;
    let udp = UdpPacket::new_checked(ip.payload()).ok()?;
    // smoltcp checks the checksums of what it reads itself; this datagram never reaches it. A
    // UDP checksum of 0 means none was sent, which the verifier accepts.
    let checksums_hold =
        ip.verify_checksum() && udp.verify_checksum(&ip.src_addr().into(), &ip.dst_addr().into());
    checksums_hold.then(|| (ethernet.src_addr(), udp.src_port(), udp.payload()))
}

/// One frame from the gateway's port 53 to the guest's `port`.
fn reply_frame(config: &NetConfig, mac: EthernetAddress, port: u16, payload: &[u8]) -> Vec<u8> {
    let udp = UdpRepr {
        src_port: DNS_PORT,
        dst_port: port,
    };
    let ip = Ipv4Repr {
        src_addr: config.gateway,
        dst_addr: config.guest,
        next_header: IpProtocol::Udp,
        payload_len: udp.header_len() + payload.len(),
        hop_limit: 64,
    };
    let ethernet = EthernetRepr {
        src_addr: EthernetAddress(GATEWAY_MAC),
        dst_addr: mac,
        ethertype: EthernetProtocol::Ipv4,
    };
    let checksums = ChecksumCapabilities::default();
    let mut frame =
        vec![0; ETHERNET_HEADER_BYTES + ip.buffer_len() + udp.header_len() + payload.len()];
    let mut eth_frame = EthernetFrame::new_unchecked(&mut frame[..]);
    ethernet.emit(&mut eth_frame);
    let mut ip_packet = Ipv4Packet::new_unchecked(eth_frame.payload_mut());
    ip.emit(&mut ip_packet, &checksums);
    let mut udp_packet = UdpPacket::new_unchecked(ip_packet.payload_mut());
    udp.emit(
        &mut udp_packet,
        &config.gateway.into(),
        &config.guest.into(),
        payload.len(),
        |buf| buf.copy_from_slice(payload),
        &checksums,
    );
    frame
}

#[cfg(test)]
mod tests;
