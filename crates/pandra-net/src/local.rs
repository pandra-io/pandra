//! Which IPv4 addresses are local: never reachable through a name, nor under the open scope.

use std::net::Ipv4Addr;

/// The ranges std's helpers leave out that are not public either, as Codex's network proxy
/// lists them (`is_non_public_ipv4`).
const LOCAL_RANGES: [(Ipv4Addr, u8); 8] = [
    (Ipv4Addr::UNSPECIFIED, 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
];

/// A cloud metadata address outside every range above (Azure's), from sandbox-runtime's list.
const METADATA: Ipv4Addr = Ipv4Addr::new(168, 63, 129, 16);

/// Whether `addr` is local: loopback, private, carrier-grade NAT, link-local, metadata,
/// multicast, reserved, documentation, or one of the host's own interface addresses.
pub fn is_local(addr: Ipv4Addr, host_addrs: &[Ipv4Addr]) -> bool {
    host_addrs.contains(&addr)
        || addr.is_loopback()
        || addr.is_private()
        || addr.is_link_local()
        || addr.is_unspecified()
        || addr.is_multicast()
        || addr.is_broadcast()
        || addr == METADATA
        || LOCAL_RANGES.iter().any(|&(network, prefix)| {
            let mask = u32::MAX << (32 - u32::from(prefix));
            u32::from(addr) & mask == u32::from(network)
        })
}
