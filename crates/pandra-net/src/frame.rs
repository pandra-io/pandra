//! What a frame from the guest is, judged before smoltcp sees it.

use std::net::{Ipv4Addr, SocketAddrV4};

use smoltcp::wire::{
    EthernetFrame, EthernetProtocol, IpProtocol, Ipv4Packet, TcpPacket, UdpPacket,
};

use crate::NetConfig;

/// The bytes of an Ethernet header without a VLAN tag.
pub(crate) const ETHERNET_HEADER_BYTES: usize = 14;
/// The bytes of an ARP request or reply for IPv4 over Ethernet, after the Ethernet header.
const ARP_BYTES: usize = 28;
/// The DNS port at the gateway.
const DNS_PORT: u16 = 53;

/// A TCP connection as the guest named it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Tuple {
    /// The guest's source address and port.
    pub(crate) guest: SocketAddrV4,
    /// The destination the guest connected to.
    pub(crate) remote: SocketAddrV4,
}

/// What the stack does with a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameAction {
    /// A SYN that may open a connection.
    TcpSyn(Tuple),
    /// Any other TCP segment.
    Tcp(Tuple),
    /// A UDP datagram to the gateway's name service.
    Dns,
    /// An ARP packet, for the interface.
    Arp,
    /// Nothing: the frame is dropped.
    Drop,
}

/// Classifies one frame from the guest. Never panics, and reads nothing past `frame`.
pub(crate) fn classify(frame: &[u8], config: &NetConfig) -> FrameAction {
    if frame.len() < ETHERNET_HEADER_BYTES || frame.len() > config.mtu + ETHERNET_HEADER_BYTES {
        return FrameAction::Drop;
    }
    let Ok(ethernet) = EthernetFrame::new_checked(frame) else {
        return FrameAction::Drop;
    };
    match ethernet.ethertype() {
        EthernetProtocol::Arp if frame.len() >= ETHERNET_HEADER_BYTES + ARP_BYTES => {
            FrameAction::Arp
        }
        EthernetProtocol::Ipv4 => {
            classify_ipv4(ethernet.payload(), config).unwrap_or(FrameAction::Drop)
        }
        _ => FrameAction::Drop,
    }
}

fn classify_ipv4(packet: &[u8], config: &NetConfig) -> Option<FrameAction> {
    let ip = Ipv4Packet::new_checked(packet).ok()?;
    let dst = ip.dst_addr();
    if ip.version() != 4
        || ip.src_addr() != config.guest
        || dst.is_broadcast()
        || dst.is_multicast()
        || dst == subnet_broadcast(config.guest)
        || ip.more_frags()
        || ip.frag_offset() != 0
    {
        return None;
    }
    let payload = ip.payload();
    match ip.next_header() {
        IpProtocol::Tcp => {
            let tcp = TcpPacket::new_checked(payload).ok()?;
            if tcp.dst_port() == 0 {
                return None;
            }
            let tuple = Tuple {
                guest: SocketAddrV4::new(ip.src_addr(), tcp.src_port()),
                remote: SocketAddrV4::new(dst, tcp.dst_port()),
            };
            Some(if tcp.syn() && !tcp.ack() && !tcp.rst() {
                FrameAction::TcpSyn(tuple)
            } else {
                FrameAction::Tcp(tuple)
            })
        }
        IpProtocol::Udp => {
            let udp = UdpPacket::new_checked(payload).ok()?;
            (dst == config.gateway && udp.dst_port() == DNS_PORT).then_some(FrameAction::Dns)
        }
        _ => None,
    }
}

/// The broadcast address of the guest's /24.
pub(crate) fn subnet_broadcast(guest: Ipv4Addr) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(guest) | 0xff)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUEST_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 0x02];
    const GATEWAY_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];

    fn ethernet(ethertype: [u8; 2], payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::new();
        frame.extend_from_slice(&GATEWAY_MAC);
        frame.extend_from_slice(&GUEST_MAC);
        frame.extend_from_slice(&ethertype);
        frame.extend_from_slice(payload);
        frame
    }

    /// An IPv4 packet with a 20-byte header; the checksum is left 0, which nothing here reads.
    fn ipv4(
        protocol: u8,
        src: [u8; 4],
        dst: [u8; 4],
        fragment: [u8; 2],
        payload: &[u8],
    ) -> Vec<u8> {
        let total = u16::try_from(20 + payload.len()).expect("a small packet");
        let mut packet = vec![0x45, 0];
        packet.extend_from_slice(&total.to_be_bytes());
        packet.extend_from_slice(&[0, 1]);
        packet.extend_from_slice(&fragment);
        packet.extend_from_slice(&[64, protocol, 0, 0]);
        packet.extend_from_slice(&src);
        packet.extend_from_slice(&dst);
        packet.extend_from_slice(payload);
        packet
    }

    /// A 20-byte TCP header from port 40000 with the given flags byte.
    fn tcp(dst_port: u16, flags: u8) -> Vec<u8> {
        let mut segment = vec![0x9c, 0x40];
        segment.extend_from_slice(&dst_port.to_be_bytes());
        segment.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0, 0x50, flags, 0xff, 0xff, 0, 0, 0, 0]);
        segment
    }

    fn udp(dst_port: u16, length: u16) -> Vec<u8> {
        let mut datagram = vec![0x9c, 0x40];
        datagram.extend_from_slice(&dst_port.to_be_bytes());
        datagram.extend_from_slice(&length.to_be_bytes());
        datagram.extend_from_slice(&[0, 0]);
        datagram.extend_from_slice(&[0; 4]);
        datagram
    }

    const GUEST: [u8; 4] = [192, 168, 127, 2];
    const GATEWAY: [u8; 4] = [192, 168, 127, 1];
    const REMOTE: [u8; 4] = [93, 184, 216, 34];
    const SYN: u8 = 0x02;
    const ACK: u8 = 0x10;
    const RST: u8 = 0x04;
    const IPV4: [u8; 2] = [0x08, 0x00];
    const NO_FRAGMENT: [u8; 2] = [0x40, 0];

    fn tcp_frame(dst: [u8; 4], port: u16, flags: u8) -> Vec<u8> {
        ip_frame(6, GUEST, dst, &tcp(port, flags))
    }

    fn syn_tuple() -> Tuple {
        Tuple {
            guest: SocketAddrV4::new(Ipv4Addr::from(GUEST), 40000),
            remote: SocketAddrV4::new(Ipv4Addr::from(REMOTE), 443),
        }
    }

    fn ip_frame(protocol: u8, src: [u8; 4], dst: [u8; 4], payload: &[u8]) -> Vec<u8> {
        ethernet(IPV4, &ipv4(protocol, src, dst, NO_FRAGMENT, payload))
    }

    #[test]
    fn frames_are_classified_by_kind() {
        use FrameAction::{Arp, Dns, Drop, Tcp, TcpSyn};
        let config = NetConfig::default();
        let arp_42 = ethernet([0x08, 0x06], &[0; 28]);
        let echo = [8, 0, 0, 0, 0, 0, 0, 0];
        let rows = [
            ("syn", tcp_frame(REMOTE, 443, SYN), TcpSyn(syn_tuple())),
            (
                "syn-ack",
                tcp_frame(REMOTE, 443, SYN | ACK),
                Tcp(syn_tuple()),
            ),
            (
                "syn with rst",
                tcp_frame(REMOTE, 443, SYN | RST),
                Tcp(syn_tuple()),
            ),
            ("ack", tcp_frame(REMOTE, 443, ACK), Tcp(syn_tuple())),
            ("tcp to port 0", tcp_frame(REMOTE, 0, SYN), Drop),
            ("dns", ip_frame(17, GUEST, GATEWAY, &udp(53, 12)), Dns),
            (
                "udp 123 at the gateway",
                ip_frame(17, GUEST, GATEWAY, &udp(123, 12)),
                Drop,
            ),
            (
                "dns elsewhere",
                ip_frame(17, GUEST, [8, 8, 8, 8], &udp(53, 12)),
                Drop,
            ),
            (
                "udp length 7",
                ip_frame(17, GUEST, GATEWAY, &udp(53, 7)),
                Drop,
            ),
            ("echo request", ip_frame(1, GUEST, GATEWAY, &echo), Drop),
            ("arp of 42 bytes", arp_42.clone(), Arp),
            ("arp of 41 bytes", arp_42[..41].to_vec(), Drop),
            ("ipv6", ethernet([0x86, 0xdd], &[0x60; 40]), Drop),
            ("13 bytes", vec![0; 13], Drop),
            (
                "spoofed source",
                ip_frame(6, [192, 168, 127, 3], REMOTE, &tcp(443, SYN)),
                Drop,
            ),
            (
                "to the broadcast",
                tcp_frame([255, 255, 255, 255], 443, SYN),
                Drop,
            ),
            (
                "to the subnet broadcast",
                tcp_frame([192, 168, 127, 255], 443, SYN),
                Drop,
            ),
            ("to multicast", tcp_frame([224, 0, 0, 1], 443, SYN), Drop),
            (
                "fragment offset 1",
                ethernet(IPV4, &ipv4(6, GUEST, REMOTE, [0, 1], &tcp(443, SYN))),
                Drop,
            ),
            (
                "more fragments",
                ethernet(IPV4, &ipv4(6, GUEST, REMOTE, [0x20, 0], &tcp(443, SYN))),
                Drop,
            ),
        ];
        for (row, frame, expected) in rows {
            assert_eq!(classify(&frame, &config), expected, "{row}");
        }
    }

    #[test]
    fn malformed_frames_are_dropped() {
        let config = NetConfig::default();
        let syn = tcp_frame(REMOTE, 443, SYN);
        let with_ip_byte = |at: usize, byte: u8| {
            let mut frame = syn.clone();
            frame[ETHERNET_HEADER_BYTES + at] = byte;
            frame
        };
        let mut cut_tcp = ipv4(6, GUEST, REMOTE, NO_FRAGMENT, &tcp(443, SYN)[..19]);
        cut_tcp.truncate(20 + 19);
        let rows = [
            ("header of 4 words", with_ip_byte(0, 0x44)),
            ("version 6 in an ipv4 frame", with_ip_byte(0, 0x65)),
            ("header longer than the frame", with_ip_byte(0, 0x4f)),
            ("total length past the frame", with_ip_byte(3, 41)),
            ("total length below the header", with_ip_byte(3, 19)),
            ("tcp header cut after 19 bytes", ethernet(IPV4, &cut_tcp)),
            ("tcp data offset below 5 words", {
                let mut frame = syn.clone();
                frame[ETHERNET_HEADER_BYTES + 20 + 12] = 0x40;
                frame
            }),
        ];
        for (row, frame) in rows {
            assert_eq!(classify(&frame, &config), FrameAction::Drop, "{row}");
        }
        for len in 0..syn.len() {
            assert_eq!(
                classify(&syn[..len], &config),
                FrameAction::Drop,
                "prefix of {len} bytes"
            );
        }
        assert_eq!(
            classify(&syn, &config),
            FrameAction::TcpSyn(syn_tuple()),
            "the whole frame"
        );
    }

    #[test]
    fn padding_after_the_packet_is_ignored_up_to_the_largest_frame() {
        let config = NetConfig::default();
        let mut largest = tcp_frame(REMOTE, 443, SYN);
        largest.resize(1514, 0);
        assert_eq!(
            classify(&largest, &config),
            FrameAction::TcpSyn(syn_tuple()),
            "1514 bytes"
        );
        largest.push(0);
        assert_eq!(classify(&largest, &config), FrameAction::Drop, "1515 bytes");
    }
}
