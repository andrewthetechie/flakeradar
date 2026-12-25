// Rust guideline compliant 2026-07-21

//! Kani harnesses for the TOTP time conversion.

use super::matching_step;

/// The secret the harness uses, the RFC 4226 length.
const SECRET: [u8; 20] = [7; 20];

/// A time before the Unix epoch has no unsigned step and is refused before any
/// code is checked.
#[kani::proof]
#[kani::unwind(2)]
fn matching_step_refuses_times_before_the_epoch() {
    let unix_seconds: i64 = kani::any();
    kani::assume(unix_seconds < 0);
    assert_eq!(matching_step(&SECRET, "582840", unix_seconds), None);
    kani::cover!(unix_seconds == -1);
    kani::cover!(unix_seconds == i64::MIN);
}
