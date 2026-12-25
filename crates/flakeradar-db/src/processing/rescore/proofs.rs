// Rust guideline compliant 2026-07-21

//! Kani harnesses for pure rescore arithmetic.

use super::window_param;

/// The score window bind caps at `i32::MAX` and never goes negative.
#[kani::proof]
#[kani::unwind(1)]
fn window_param_caps_at_i32_max() {
    let window: usize = kani::any();
    let value = window_param(window);
    assert!(value >= 0);
    if window <= i32::MAX as usize {
        assert_eq!(value, window as i32);
    } else {
        assert_eq!(value, i32::MAX);
    }
    kani::cover!(value == i32::MAX);
    kani::cover!(value == 0);
}
