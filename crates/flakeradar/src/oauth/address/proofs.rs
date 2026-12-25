// Rust guideline compliant 2026-07-21

//! Kani proof harnesses for the public-address rule.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::is_public;

/// The IANA special-purpose blocks the rule must refuse, written as numeric
/// prefixes so the expected answer does not reuse the module's constants.
const REFUSED_V4: [(u32, u8); 15] = [
    (0x0000_0000, 8),
    (0x0a00_0000, 8),
    (0x6440_0000, 10),
    (0x7f00_0000, 8),
    (0xa9fe_0000, 16),
    (0xac10_0000, 12),
    (0xc000_0000, 24),
    (0xc000_0200, 24),
    (0xc058_6300, 24),
    (0xc0a8_0000, 16),
    (0xc612_0000, 15),
    (0xc633_6400, 24),
    (0xcb00_7100, 24),
    (0xe000_0000, 4),
    (0xf000_0000, 4),
];

const REFUSED_V6: [(u128, u8); 4] = [
    (0x2001_0000_0000_0000_0000_0000_0000_0000, 23),
    (0x2001_0db8_0000_0000_0000_0000_0000_0000, 32),
    (0x2002_0000_0000_0000_0000_0000_0000_0000, 16),
    (0x3fff_0000_0000_0000_0000_0000_0000_0000, 20),
];

/// Whether `address` starts with the `prefix`-bit prefix `base`.
fn v4_prefix(address: u32, base: u32, prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    address & mask == base & mask
}

fn v6_prefix(address: u128, base: u128, prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - prefix)
    };
    address & mask == base & mask
}

fn expected_v4(address: u32) -> bool {
    !REFUSED_V4
        .into_iter()
        .any(|(base, prefix)| v4_prefix(address, base, prefix))
}

fn expected_v6(address: u128) -> bool {
    // Global unicast is 2000::/3: the top three bits are 001.
    let global = address >> 125 == 0b001;
    global
        && !REFUSED_V6
            .into_iter()
            .any(|(base, prefix)| v6_prefix(address, base, prefix))
}

#[kani::proof]
#[kani::unwind(20)]
fn ipv4_is_public_exactly_outside_the_refused_blocks() {
    let raw: u32 = kani::any();
    let address = IpAddr::V4(Ipv4Addr::from(raw));
    let expected = expected_v4(raw);
    assert_eq!(is_public(address), expected);
    kani::cover!(expected);
    kani::cover!(!expected);
}

#[kani::proof]
#[kani::unwind(20)]
fn ipv6_is_public_only_in_global_unicast_and_not_refused() {
    let raw: u128 = kani::any();
    let address = IpAddr::V6(Ipv6Addr::from(raw));
    let expected = expected_v6(raw);
    assert_eq!(is_public(address), expected);
    kani::cover!(expected);
    kani::cover!(!expected);
}
