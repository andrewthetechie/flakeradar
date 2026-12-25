// Rust guideline compliant 2026-07-21

//! Kani harnesses for the decision rules that depend only on a count.

use super::window_count;

/// A count of Executions caps at i32::MAX and never goes negative.
#[kani::proof]
#[kani::unwind(5)]
fn window_count_caps_at_i32_max() {
    let count: usize = kani::any();
    let converted = window_count(count);
    assert!(converted >= 0);
    if count <= i32::MAX as usize {
        assert_eq!(converted, count as i32);
    } else {
        assert_eq!(converted, i32::MAX);
    }
    kani::cover!(converted == i32::MAX);
    kani::cover!(converted == 0);
}
