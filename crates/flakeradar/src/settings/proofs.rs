// Rust guideline compliant 2026-07-21

//! Kani harnesses for the numeric ranges in `settings`.
//!
//! [`out_of_range`] is stubbed: it formats the symbolic `f64` through
//! [`std::fmt::Display`], which did not finish within the run cap. The stub
//! returns the same variant with empty strings, so each harness proves the
//! accept/refuse decision and the error variant, not the message text.

use std::time::Duration;

use super::{SettingsError, fraction, out_of_range, share, wait_of};

/// Stands in for [`out_of_range`] without formatting its arguments.
fn out_of_range_stub<D: std::fmt::Display>(
    _field: &str,
    _value: D,
    _expected: &str,
) -> SettingsError {
    SettingsError::OutOfRange {
        variable: String::new(),
        value: String::new(),
        expected: String::new(),
    }
}

/// The smallest value `wait_of` accepts: half a nanosecond, which rounds to
/// one nanosecond.
const HALF_NANOSECOND: f64 = 5e-10;

/// The first value above the largest `Duration`, `2^64` seconds. An `f64`
/// below it and equal to `2^64 - 2048` is the largest accepted value.
const TWO_POW_64: f64 = 18_446_744_073_709_551_616.0;

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(out_of_range, out_of_range_stub)]
fn fraction_accepts_exactly_the_unit_interval() {
    let value: f64 = kani::any();
    let accepted = value.is_finite() && (0.0..=1.0).contains(&value);
    let result = fraction("SCORE_DECAY", value);
    assert_eq!(result.is_ok(), accepted);
    if let Err(error) = result {
        assert!(matches!(error, SettingsError::OutOfRange { .. }));
    }
    kani::cover!(accepted && value == 0.0);
    kani::cover!(accepted && value == 1.0);
    kani::cover!(!accepted && value.is_nan());
    kani::cover!(!accepted && value > 1.0 && value.is_finite());
    kani::cover!(!accepted && value < 0.0);
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(out_of_range, out_of_range_stub)]
fn share_accepts_exactly_zero_exclusive_to_one() {
    let value: f64 = kani::any();
    let accepted = value.is_finite() && value > 0.0 && value <= 1.0;
    let result = share("INFRA_FAIL_SHARE", value);
    assert_eq!(result.is_ok(), accepted);
    if let Err(error) = result {
        assert!(matches!(error, SettingsError::OutOfRange { .. }));
    }
    kani::cover!(accepted && value == 1.0);
    kani::cover!(!accepted && value == 0.0);
    kani::cover!(!accepted && value.is_nan());
    kani::cover!(!accepted && value > 1.0 && value.is_finite());
    kani::cover!(!accepted && value < 0.0);
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(out_of_range, out_of_range_stub)]
fn wait_of_accepts_exactly_a_nonzero_representable_positive_wait() {
    let value: f64 = kani::any();
    let accepted =
        value.is_finite() && value > 0.0 && value >= HALF_NANOSECOND && value < TWO_POW_64;
    let result = wait_of("SYNC_BUDGET_SECONDS", value);
    assert_eq!(result.is_ok(), accepted);
    match result {
        Ok(wait) => {
            assert!(!wait.is_zero());
            assert!(wait <= Duration::MAX);
        }
        Err(error) => assert!(matches!(error, SettingsError::OutOfRange { .. })),
    }
    kani::cover!(accepted && value == HALF_NANOSECOND);
    kani::cover!(accepted && value == 18_446_744_073_709_549_568.0);
    kani::cover!(!accepted && value == 0.0);
    kani::cover!(!accepted && value > 0.0 && value < HALF_NANOSECOND);
    kani::cover!(!accepted && value.is_nan());
    kani::cover!(!accepted && value == f64::INFINITY);
    kani::cover!(!accepted && value < 0.0);
    kani::cover!(!accepted && value >= TWO_POW_64 && value.is_finite());
}
