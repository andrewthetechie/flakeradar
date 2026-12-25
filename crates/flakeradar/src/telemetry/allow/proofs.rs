// Rust guideline compliant 2026-07-21

//! Kani proof harnesses for the telemetry export allow-list lookup.
//!
//! The four allow-lists are constants; their byte order is checked by the unit
//! test in `allow`, not here.

use super::listed;

/// Builds a symbolic ASCII string of at most `N` bytes.
fn with_ascii<const N: usize>(check: impl FnOnce(&str)) {
    let mut raw = [0_u8; N];
    for byte in &mut raw {
        *byte = kani::any();
        kani::assume(*byte < 128);
    }
    let len: usize = kani::any();
    kani::assume(len <= N);
    if let Ok(text) = std::str::from_utf8(&raw[..len]) {
        check(text);
    }
}

fn linear_contains(list: &[&str], key: &str) -> bool {
    list.iter().any(|entry| *entry == key)
}

#[kani::proof]
#[kani::unwind(12)]
fn listed_agrees_with_linear_membership_on_short_lists() {
    let list: [&str; 4] = ["alpha", "beta", "gamma", "omega"];
    with_ascii::<8>(|key| {
        assert_eq!(
            listed(&list, key),
            linear_contains(&list, key),
            "key {key:?}"
        );
    });
    kani::cover!(listed(&list, "gamma"));
    kani::cover!(!listed(&list, "delta"));
}
