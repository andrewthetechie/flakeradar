// Rust guideline compliant 2026-07-21

//! Kani proof harnesses for the score rules in `scoring`.
//!
//! [`flip_score`] runs for real over three symbolic statuses, with a contract
//! on `f64::powf` in place of CBMC's model of it, for a decay in 0 to 1: the
//! range `Settings::validate` guarantees. [`round4`] (format and parse) and
//! [`count_proven_flakes`] (`BTreeMap`) do not finish within the run cap even
//! on fixed inputs, so they are stubbed by the models below; each model states
//! what it assumes, and `docs/formal-verification.md` says what stays unproven.
//! Two harnesses stub [`flip_score`] with a NaN rate and with any rate from 0
//! up, to prove what `combined_score` does with a rate outside that contract.

use super::{PROVEN_FLAKE_FLOOR, combined_score, flip_score};
use crate::model::ExecutionStatus;

/// The statuses each harness scores: three symbolic Executions.
fn any_statuses() -> [ExecutionStatus; 3] {
    [any_status(), any_status(), any_status()]
}

/// Any Execution status.
fn any_status() -> ExecutionStatus {
    match kani::any::<u8>() % 4 {
        0 => ExecutionStatus::Passed,
        1 => ExecutionStatus::Failed,
        2 => ExecutionStatus::Error,
        _ => ExecutionStatus::Skipped,
    }
}

/// One of two symbolic commit SHAs.
fn any_sha() -> &'static str {
    if kani::any::<u8>() % 2 == 0 { "a" } else { "b" }
}

/// Two symbolic `(commit_sha, status)` rows: the bounded Proven flake history.
fn any_executions() -> [(&'static str, ExecutionStatus); 2] {
    [(any_sha(), any_status()), (any_sha(), any_status())]
}

/// Contract on `f64::powf` for a decay in 0 to 1: the newest weight is 1
/// (any value to the power 0) and every other weight is finite in 0 to 1.
///
/// This replaces CBMC's model of `powf`, which Kani does not check against
/// Rust for symbolic inputs. The exponent is the transition offset, 0, 1 or
/// 2 for three statuses, so the real `powf` of a base in 0 to 1 satisfies the
/// contract. The harnesses assume it; Kani does not prove it.
fn powf_in_unit_interval(_base: f64, exponent: f64) -> f64 {
    if exponent == 0.0 {
        1.0
    } else {
        let weight: f64 = kani::any();
        kani::assume(weight.is_finite() && (0.0..=1.0).contains(&weight));
        weight
    }
}

/// Over-approximation of `flip_score`: any rate that is finite and at least
/// zero, above 1 included, which the real function cannot produce. Serves the
/// cap harness, so the cap and the floor are pinned, not the range.
fn flip_score_nonnegative(_statuses: &[ExecutionStatus], _decay: f64, _window: usize) -> f64 {
    let value: f64 = kani::any();
    kani::assume(value.is_finite() && value >= 0.0);
    value
}

/// Model of `flip_score` for a decay that makes a weight NaN or `+inf` (a NaN
/// decay, or one large enough that `decay.powi` overflows): the rate is NaN.
fn flip_score_nan(_statuses: &[ExecutionStatus], _decay: f64, _window: usize) -> f64 {
    f64::NAN
}

/// Over-approximation of `round4` on a value in 0 to 1: every value it returns
/// is finite and in 0 to 1. Leaves the exact rounding of the real function
/// unproven.
fn round4_range_model(value: f64) -> f64 {
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        let rounded: f64 = kani::any();
        kani::assume(rounded.is_finite() && (0.0..=1.0).contains(&rounded));
        rounded
    } else {
        value
    }
}

/// Over-approximation of `round4` on a score that is at least the Proven
/// flake floor: every value it returns is finite, at least the floor and at
/// most 1.
fn round4_floor_model(value: f64) -> f64 {
    if value.is_finite() && value >= PROVEN_FLAKE_FLOOR {
        let rounded: f64 = kani::any();
        kani::assume(rounded.is_finite() && (PROVEN_FLAKE_FLOOR..=1.0).contains(&rounded));
        rounded
    } else {
        value
    }
}

/// Over-approximation of `count_proven_flakes`: a count from 0 through the
/// number of input rows.
fn count_proven_flakes_at_most_rows(executions: &[(&str, ExecutionStatus)]) -> usize {
    let count: u8 = kani::any();
    kani::assume(usize::from(count) <= executions.len());
    usize::from(count)
}

/// Model of `count_proven_flakes` on the concrete two-row history `[("a",
/// Passed), ("a", Failed)]`: one SHA passed and failed, so the count is 1.
fn count_proven_flakes_one(_executions: &[(&str, ExecutionStatus)]) -> usize {
    1
}

/// Model of `round4` for a value in 0 to 1 that keeps an exact zero: the
/// real function formats `0.0` as `0.0000` and parses it back as `0.0`.
fn round4_keeps_zero_model(value: f64) -> f64 {
    if value == 0.0 {
        0.0
    } else {
        round4_range_model(value)
    }
}

/// Over-approximation of a positive `count_proven_flakes`: any count from 1
/// through 8, more than two rows can hold, so the cap at 1 is exercised.
fn count_proven_flakes_one_to_eight(_executions: &[(&str, ExecutionStatus)]) -> usize {
    let count: u8 = kani::any();
    kani::assume((1..=8).contains(&count));
    usize::from(count)
}

/// The score window of every harness: wider than the history, so `take` keeps
/// every status.
const WINDOW: usize = 4;

/// Any decay in the range `Settings::validate` guarantees: finite, 0 to 1.
fn any_valid_decay() -> f64 {
    let decay: f64 = kani::any();
    kani::assume(decay.is_finite() && (0.0..=1.0).contains(&decay));
    decay
}

#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(f64::powf, powf_in_unit_interval)]
fn flip_score_is_finite_between_zero_and_one() {
    let statuses = any_statuses();
    let decay = any_valid_decay();
    let rate = flip_score(&statuses, decay, WINDOW);
    assert!(
        rate.is_finite() && (0.0..=1.0).contains(&rate),
        "a flip rate is finite and in 0 to 1: the newest weight is 1, every weight is non-negative, and a numerator never exceeds its denominator"
    );
    // Fewer than two non-skipped Executions cannot flip.
    let non_skipped = statuses
        .iter()
        .filter(|status| **status != ExecutionStatus::Skipped)
        .count();
    if non_skipped < 2 {
        assert_eq!(
            rate, 0.0,
            "fewer than two non-skipped Executions score zero"
        );
    }
    kani::cover!(non_skipped < 2);
    kani::cover!(rate == 0.0 && non_skipped == 2);
    kani::cover!(rate == 1.0 / 6.0);
    kani::cover!(rate == 1.0 / 3.0);
}

#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(f64::powf, powf_in_unit_interval)]
#[kani::stub(crate::scoring::round4, round4_range_model)]
#[kani::stub(crate::scoring::count_proven_flakes, count_proven_flakes_at_most_rows)]
fn combined_score_is_in_range_for_decay_in_unit_interval() {
    let statuses = any_statuses();
    let executions = any_executions();
    let decay = any_valid_decay();
    let (score, proven) = combined_score(&statuses, &executions, decay, WINDOW);
    let value = score.as_f64();
    assert!(
        (0.0..=1.0).contains(&value),
        "a score is finite and in 0 to 1"
    );
    kani::cover!(proven == 0 && value > 0.0);
    kani::cover!(proven == 1 && value == PROVEN_FLAKE_FLOOR);
    kani::cover!(proven == 2 && value == 1.0_f64.min(PROVEN_FLAKE_FLOOR + 0.1));
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(crate::scoring::flip_score, flip_score_nan)]
#[kani::stub(crate::scoring::round4, round4_keeps_zero_model)]
#[kani::stub(crate::scoring::count_proven_flakes, count_proven_flakes_at_most_rows)]
fn an_undefined_flip_rate_scores_zero() {
    let statuses = any_statuses();
    let executions = any_executions();
    let (score, proven) = combined_score(&statuses, &executions, kani::any(), WINDOW);
    let value = score.as_f64();
    assert!(
        (0.0..=1.0).contains(&value),
        "a score is finite and in 0 to 1 for an undefined flip rate"
    );
    if proven == 0 {
        assert_eq!(value, 0.0, "an undefined flip rate scores zero");
    }
    kani::cover!(proven == 0);
    kani::cover!(proven == 2);
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(crate::scoring::flip_score, flip_score_nonnegative)]
#[kani::stub(crate::scoring::round4, round4_range_model)]
#[kani::stub(crate::scoring::count_proven_flakes, count_proven_flakes_at_most_rows)]
fn a_flip_rate_above_one_is_capped() {
    let statuses = any_statuses();
    let executions = any_executions();
    // Any decay that is not negative. The stubbed rate is finite and at least
    // zero, above 1 included, which the real function cannot produce; so this
    // pins the cap and the floor, not the range of `flip_score`.
    let decay: f64 = kani::any();
    kani::assume(!(decay < 0.0));
    let (score, proven) = combined_score(&statuses, &executions, decay, WINDOW);
    let value = score.as_f64();
    assert!(
        (0.0..=1.0).contains(&value),
        "a score is finite and in 0 to 1 whatever the flip rate"
    );
    kani::cover!(proven == 0 && value == 1.0);
    kani::cover!(proven == 1 && value == PROVEN_FLAKE_FLOOR);
    kani::cover!(proven == 2 && value == 1.0);
}

#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(f64::powf, powf_in_unit_interval)]
#[kani::stub(crate::scoring::round4, round4_floor_model)]
#[kani::stub(crate::scoring::count_proven_flakes, count_proven_flakes_one)]
fn one_proven_flake_gives_at_least_the_floor() {
    let statuses = any_statuses();
    let executions = [
        ("a", ExecutionStatus::Passed),
        ("a", ExecutionStatus::Failed),
    ];
    let (score, proven) = combined_score(&statuses, &executions, any_valid_decay(), WINDOW);
    assert_eq!(proven, 1, "one SHA passed and failed is one Proven flake");
    assert!(
        score.as_f64() >= PROVEN_FLAKE_FLOOR,
        "one Proven flake scores at least the floor"
    );
    kani::cover!(score.as_f64() == PROVEN_FLAKE_FLOOR);
    kani::cover!(score.as_f64() > PROVEN_FLAKE_FLOOR);
}

#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(f64::powf, powf_in_unit_interval)]
#[kani::stub(crate::scoring::round4, round4_floor_model)]
#[kani::stub(crate::scoring::count_proven_flakes, count_proven_flakes_one_to_eight)]
fn any_proven_count_keeps_the_score_between_floor_and_one() {
    let statuses = any_statuses();
    let executions = any_executions();
    let (score, proven) = combined_score(&statuses, &executions, any_valid_decay(), WINDOW);
    assert!(proven >= 1, "the history holds at least one Proven flake");
    assert!(
        score.as_f64() >= PROVEN_FLAKE_FLOOR,
        "any number of Proven flakes scores at least the floor"
    );
    assert!(
        score.as_f64() <= 1.0,
        "the Proven flake floor never pushes a score past 1"
    );
    kani::cover!(proven >= 5);
}

#[kani::proof]
#[kani::unwind(2)]
fn flip_score_of_the_doc_example() {
    // A constants check with CBMC's own `powf`: it pins the flip rule and the
    // confidence scaling to the documented value, and nothing more.
    let alternating = [ExecutionStatus::Passed, ExecutionStatus::Failed];
    assert_eq!(flip_score(&alternating, 0.85, 50), 1.0 / 6.0);
}
