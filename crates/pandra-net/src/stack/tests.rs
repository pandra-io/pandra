use std::net::{Ipv4Addr, SocketAddrV4};

use smoltcp::phy::ChecksumCapabilities;
use smoltcp::wire::{
    ArpOperation, ArpPacket, ArpRepr, EthernetFrame, EthernetProtocol, EthernetRepr, IpProtocol,
    Ipv4Packet, Ipv4Repr, TcpControl, TcpPacket, TcpRepr, TcpSeqNumber,
};

use super::*;
use crate::device::TX_FRAME_BUDGET;
use crate::{EgressFuture, Refusal, Scope};

const GUEST_MAC: EthernetAddress = EthernetAddress([0x02, 0, 0, 0, 0, 0x02]);
const GUEST: Ipv4Addr = Ipv4Addr::new(192, 168, 127, 2);
const REMOTE: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);

/// An egress whose dials never finish.
struct Waiting;

impl Egress for Waiting {
    fn resolve(&self, _: &str) -> EgressFuture<'_, io::Result<Vec<Ipv4Addr>>> {
        Box::pin(std::future::pending())
    }
    fn dial(&self, _: &Target) -> EgressFuture<'_, io::Result<BoxIo>> {
        Box::pin(std::future::pending())
    }
    fn intercept(&self, _: &Target) -> bool {
        false
    }
    fn decrypts_port(&self, _: u16) -> bool {
        false
    }
    fn serve(&self, _: TcpFlow, _: Target) -> EgressFuture<'_, ()> {
        unreachable!("nothing is intercepted")
    }
    fn refused(&self, _: &Refusal) {}
}

fn ethernet(ethertype: EthernetProtocol, payload_len: usize) -> (Vec<u8>, EthernetRepr) {
    let repr = EthernetRepr {
        src_addr: GUEST_MAC,
        dst_addr: EthernetAddress(GATEWAY_MAC),
        ethertype,
    };
    (vec![0; ETHERNET_HEADER_BYTES + payload_len], repr)
}

/// The guest's ARP request for the gateway, which tells the stack the guest's address.
fn arp_request() -> Vec<u8> {
    let arp = ArpRepr::EthernetIpv4 {
        operation: ArpOperation::Request,
        source_hardware_addr: GUEST_MAC,
        source_protocol_addr: GUEST,
        target_hardware_addr: EthernetAddress([0; 6]),
        target_protocol_addr: Ipv4Addr::new(192, 168, 127, 1),
    };
    let (mut frame, repr) = ethernet(EthernetProtocol::Arp, arp.buffer_len());
    let mut eth = EthernetFrame::new_unchecked(&mut frame[..]);
    repr.emit(&mut eth);
    arp.emit(&mut ArpPacket::new_unchecked(eth.payload_mut()));
    frame
}

/// A SYN from the guest's port 41001 to `REMOTE:80`.
fn syn() -> Vec<u8> {
    let tcp = TcpRepr {
        src_port: 41001,
        dst_port: 80,
        control: TcpControl::Syn,
        seq_number: TcpSeqNumber(1),
        ack_number: None,
        window_len: 64240,
        window_scale: None,
        max_seg_size: None,
        sack_permitted: false,
        sack_ranges: [None; 3],
        timestamp: None,
        payload: &[],
    };
    let ip = Ipv4Repr {
        src_addr: GUEST,
        dst_addr: REMOTE,
        next_header: IpProtocol::Tcp,
        payload_len: tcp.buffer_len(),
        hop_limit: 64,
    };
    let caps = ChecksumCapabilities::default();
    let (mut frame, repr) = ethernet(EthernetProtocol::Ipv4, ip.buffer_len() + tcp.buffer_len());
    let mut eth = EthernetFrame::new_unchecked(&mut frame[..]);
    repr.emit(&mut eth);
    let mut packet = Ipv4Packet::new_unchecked(eth.payload_mut());
    ip.emit(&mut packet, &caps);
    let mut segment = TcpPacket::new_unchecked(packet.payload_mut());
    tcp.emit(&mut segment, &GUEST.into(), &REMOTE.into(), &caps);
    frame
}

#[tokio::test]
async fn a_dropped_flows_reset_goes_out_past_a_spent_budget() {
    let (events_tx, _events) = mpsc::unbounded_channel();
    let rules = Arc::new(Rules::new(Scope::AllPublic, vec![]));
    let mut engine = Engine::new(
        NetConfig::default(),
        Limits::default(),
        rules,
        Arc::new(Waiting),
        Handle::current(),
        events_tx,
    );
    let now = Instant::now();
    engine.device.rx.push_back(arp_request());
    engine.iface.poll(
        engine.smoltcp_now(now),
        &mut engine.device,
        &mut engine.arp_set,
    );
    engine.device.tx.clear();
    let tuple = Tuple {
        guest: SocketAddrV4::new(GUEST, 41001),
        remote: SocketAddrV4::new(REMOTE, 80),
    };
    let mut conns = Connections::default();
    engine.on_syn(&mut conns, tuple, &syn(), now);
    let id = *conns.by_tuple.get(&tuple).expect("an entry for the SYN");

    // Other connections spent the turn's budget; then this one's flow was dropped mid-relay.
    engine
        .device
        .tx
        .extend((0..TX_FRAME_BUDGET).map(|_| vec![0; 60]));
    let entry = conns.entry(id).expect("the entry");
    entry.socket().abort();
    entry.phase = Phase::Relayed;
    entry.flow_dropped = true;
    engine.service(&mut conns, id, now);

    assert!(conns.entry(id).is_none(), "the entry is removed");
    assert_eq!(
        engine.device.tx.len(),
        TX_FRAME_BUDGET + 1,
        "one more frame: the reset"
    );
    let reset = engine.device.tx.back().expect("a frame");
    let ip = Ipv4Packet::new_checked(&reset[ETHERNET_HEADER_BYTES..]).expect("IPv4");
    let tcp = TcpPacket::new_checked(ip.payload()).expect("TCP");
    assert!(
        tcp.rst() && tcp.dst_port() == 41001,
        "a reset to the guest's port"
    );
}
