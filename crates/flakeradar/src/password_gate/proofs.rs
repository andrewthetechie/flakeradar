// Rust guideline compliant 2026-07-21

//! Kani proof harnesses for the forced-password-change path gate.

use super::allowed;

/// Bytes that can form segments of a path family.
const ALPHABET: [u8; 15] = *b"abc0123/.-_?%fg";

fn suffixed<const N: usize>(prefix: &[u8]) -> [u8; N] {
    let picks: [u8; N] = kani::any();
    let mut bytes = [0_u8; N];
    let start = prefix.len();
    let mut index = 0;
    while index < start {
        bytes[index] = prefix[index];
        index += 1;
    }
    index = 0;
    while start + index < N {
        bytes[start + index] = ALPHABET[usize::from(picks[index]) % ALPHABET.len()];
        index += 1;
    }
    bytes
}

#[kani::proof]
#[kani::unwind(24)]
fn an_unknown_api_path_is_not_allowed_while_a_password_change_is_forced() {
    let bytes = suffixed::<9>(b"/api/");
    let Ok(path) = std::str::from_utf8(&bytes) else {
        return;
    };
    assert!(
        !allowed(path),
        "a 9-byte /api/ path is neither auth, account/password nor health"
    );
    kani::cover!(path == "/api/abc0");
}

#[kani::proof]
#[kani::unwind(24)]
fn mcp_and_metrics_paths_are_not_allowed_while_a_password_change_is_forced() {
    let mcp = suffixed::<9>(b"/mcp/");
    let Ok(path) = std::str::from_utf8(&mcp) else {
        return;
    };
    assert!(
        !allowed(path),
        "an MCP path is not open before a password change"
    );
    assert!(
        !allowed("/metrics"),
        "the metrics endpoint needs the password changed"
    );
    let metrics = suffixed::<12>(b"/metrics/");
    let Ok(path) = std::str::from_utf8(&metrics) else {
        return;
    };
    assert!(
        !allowed(path),
        "a metrics path is not open before a password change"
    );
    kani::cover!(path == "/metrics/abc");
}

#[kani::proof]
#[kani::unwind(24)]
fn auth_paths_and_non_api_assets_stay_allowed() {
    let auth = suffixed::<12>(b"/api/auth/");
    let Ok(path) = std::str::from_utf8(&auth) else {
        return;
    };
    assert!(
        allowed(path),
        "sign-in stays reachable before a password change"
    );
    let assets = suffixed::<12>(b"/assets/");
    let Ok(path) = std::str::from_utf8(&assets) else {
        return;
    };
    assert!(allowed(path), "the login page's assets stay reachable");
    kani::cover!(auth[11] == b'f' || auth[11] == b'g');
}
