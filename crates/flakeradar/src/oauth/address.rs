//! Which addresses a fetch of an outside URL may connect to.

// Rust guideline compliant 2026-07-21

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ipnet::{Ipv4Net, Ipv6Net};

/// IPv4 blocks that are not the public Internet (IANA special-purpose registry),
/// as base address and prefix length.
const V4_REFUSED: [([u8; 4], u8); 15] = [
    // "This network".
    ([0, 0, 0, 0], 8),
    // Private.
    ([10, 0, 0, 0], 8),
    // Carrier-grade NAT.
    ([100, 64, 0, 0], 10),
    // Loopback.
    ([127, 0, 0, 0], 8),
    // Link-local, which holds cloud metadata services.
    ([169, 254, 0, 0], 16),
    ([172, 16, 0, 0], 12),
    // IETF protocol assignments.
    ([192, 0, 0, 0], 24),
    // Documentation.
    ([192, 0, 2, 0], 24),
    // 6to4 relay anycast.
    ([192, 88, 99, 0], 24),
    ([192, 168, 0, 0], 16),
    // Benchmarking.
    ([198, 18, 0, 0], 15),
    // Documentation.
    ([198, 51, 100, 0], 24),
    ([203, 0, 113, 0], 24),
    // Multicast.
    ([224, 0, 0, 0], 4),
    // Reserved, with broadcast.
    ([240, 0, 0, 0], 4),
];

/// The only IPv6 block that holds public unicast addresses. Everything outside
/// it is refused: loopback, link-local, unique-local, multicast, IPv4-mapped,
/// NAT64 and whatever is not assigned yet.
const V6_GLOBAL_UNICAST: ([u16; 8], u8) = ([0x2000, 0, 0, 0, 0, 0, 0, 0], 3);

/// Blocks inside global unicast that are not a public host.
const V6_REFUSED: [([u16; 8], u8); 4] = [
    // IETF protocol assignments, which hold Teredo.
    ([0x2001, 0, 0, 0, 0, 0, 0, 0], 23),
    // Documentation.
    ([0x2001, 0x0db8, 0, 0, 0, 0, 0, 0], 32),
    // 6to4, which carries any IPv4 address inside it.
    ([0x2002, 0, 0, 0, 0, 0, 0, 0], 16),
    // Documentation.
    ([0x3fff, 0, 0, 0, 0, 0, 0, 0], 20),
];

/// Whether `address` is in the IPv4 block.
fn in_v4(address: Ipv4Addr, (base, prefix): ([u8; 4], u8)) -> bool {
    Ipv4Net::new(Ipv4Addr::from(base), prefix).is_ok_and(|net| net.contains(&address))
}

/// Whether `address` is in the IPv6 block.
fn in_v6(address: Ipv6Addr, (base, prefix): ([u16; 8], u8)) -> bool {
    Ipv6Net::new(Ipv6Addr::from(base), prefix).is_ok_and(|net| net.contains(&address))
}

/// Whether `address` is a public unicast address.
#[must_use]
pub fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => !V4_REFUSED.into_iter().any(|block| in_v4(v4, block)),
        IpAddr::V6(v6) => {
            in_v6(v6, V6_GLOBAL_UNICAST) && !V6_REFUSED.into_iter().any(|block| in_v6(v6, block))
        }
    }
}

#[cfg(kani)]
mod proofs;
