// Rust guideline compliant 2026-07-21

//! Kani proof harnesses for the tier rules in `helpers`.

use super::{is_broken, next_flaky_since, tier_for};
use crate::model::Tier;
use crate::types::Score;

/// Any score a caller may hold: finite and inside 0 to 1.
fn any_score() -> Score {
    let value: f64 = kani::any();
    kani::assume(value.is_finite() && (0.0..=1.0).contains(&value));
    match Score::new(value) {
        Ok(score) => score,
        Err(_) => {
            kani::assume(false);
            Score::ZERO
        }
    }
}

/// Any stored flaky state and a fresh `now` value for `next_flaky_since`.
fn any_flaky_state() -> (Option<u32>, u32) {
    let has_stored: bool = kani::any();
    let stored: u32 = kani::any();
    let now: u32 = kani::any();
    (has_stored.then_some(stored), now)
}

#[kani::proof]
#[kani::unwind(2)]
fn tier_for_a_flaky_row_is_never_stable_or_suspect() {
    let score = any_score();
    let tier = tier_for(score, true);
    assert!(matches!(tier, Tier::Flaky), "flaky state must yield Flaky");
    kani::cover!(score.as_f64() == 0.0);
}

#[kani::proof]
#[kani::unwind(2)]
fn tier_for_zero_without_state_is_stable() {
    let tier = tier_for(Score::ZERO, false);
    assert!(matches!(tier, Tier::Stable), "zero score must yield Stable");
}

#[kani::proof]
#[kani::unwind(2)]
fn tier_for_positive_without_state_is_suspect() {
    let score = any_score();
    kani::assume(score.as_f64() > 0.0);
    let tier = tier_for(score, false);
    assert!(
        matches!(tier, Tier::Suspect),
        "positive score without state must yield Suspect"
    );
    kani::cover!(score.as_f64() <= 0.30);
}

#[kani::proof]
#[kani::unwind(2)]
fn next_flaky_since_no_state_starts_exactly_at_flake_threshold() {
    let (stored, now) = any_flaky_state();
    kani::assume(stored.is_none());
    let score = any_score();
    let flake_threshold: f64 = kani::any();
    let recover_threshold: f64 = kani::any();
    let result = next_flaky_since(stored, score, flake_threshold, recover_threshold, now);
    let starts = score.as_f64() >= flake_threshold;
    assert_eq!(
        result.is_some(),
        starts,
        "no stored state starts only at or above the flake threshold"
    );
    if let Some(instant) = result {
        assert_eq!(instant, now, "a new flaky state starts at now");
    }
    kani::cover!(result.is_some());
    kani::cover!(result.is_none());
}

#[kani::proof]
#[kani::unwind(2)]
fn next_flaky_since_stored_state_never_replaced() {
    let (stored, now) = any_flaky_state();
    kani::assume(stored.is_some());
    let score = any_score();
    let flake_threshold: f64 = kani::any();
    let recover_threshold: f64 = kani::any();
    let result = next_flaky_since(stored, score, flake_threshold, recover_threshold, now);
    match result {
        None => {}
        Some(instant) => assert_eq!(
            Some(instant),
            stored,
            "a stored flaky instant is kept or cleared, never replaced"
        ),
    }
    kani::cover!(result.is_some());
    kani::cover!(result.is_none());
}

#[kani::proof]
#[kani::unwind(2)]
fn next_flaky_since_above_both_thresholds_keeps_state() {
    let (stored, now) = any_flaky_state();
    kani::assume(stored.is_some());
    let score = any_score();
    let flake_threshold: f64 = kani::any();
    let recover_threshold: f64 = kani::any();
    kani::assume(score.as_f64() >= flake_threshold && score.as_f64() >= recover_threshold);
    let result = next_flaky_since(stored, score, flake_threshold, recover_threshold, now);
    assert_eq!(
        result, stored,
        "a stored flaky state survives at or above both thresholds"
    );
    kani::cover!(score.as_f64() == flake_threshold && score.as_f64() == recover_threshold);
}

#[kani::proof]
#[kani::unwind(2)]
fn next_flaky_since_below_both_thresholds_clears_state() {
    let (stored, now) = any_flaky_state();
    kani::assume(stored.is_some());
    let score = any_score();
    let flake_threshold: f64 = kani::any();
    let recover_threshold: f64 = kani::any();
    kani::assume(score.as_f64() < flake_threshold && score.as_f64() < recover_threshold);
    let result = next_flaky_since(stored, score, flake_threshold, recover_threshold, now);
    assert_eq!(
        result, None,
        "a stored flaky state clears below both thresholds"
    );
    kani::cover!(score.as_f64() == 0.0 && flake_threshold == 1.0 && recover_threshold == 1.0);
}

#[kani::proof]
#[kani::unwind(2)]
fn next_flaky_since_band_keeps_stored_state() {
    let (stored, now) = any_flaky_state();
    kani::assume(stored.is_some());
    let score = any_score();
    let flake_threshold: f64 = kani::any();
    let recover_threshold: f64 = kani::any();
    kani::assume(recover_threshold <= flake_threshold);
    kani::assume(score.as_f64() >= recover_threshold && score.as_f64() < flake_threshold);
    let result = next_flaky_since(stored, score, flake_threshold, recover_threshold, now);
    assert_eq!(
        result, stored,
        "between the recover and flake thresholds the stored state stays"
    );
    kani::cover!(recover_threshold < score.as_f64());
}

#[kani::proof]
#[kani::unwind(2)]
fn next_flaky_since_inverted_thresholds_stay_recoverable() {
    let (stored, now) = any_flaky_state();
    kani::assume(stored.is_some());
    let score = any_score();
    let flake_threshold: f64 = kani::any();
    let recover_threshold: f64 = kani::any();
    kani::assume(recover_threshold > flake_threshold);
    let result = next_flaky_since(stored, score, flake_threshold, recover_threshold, now);
    if score.as_f64() < flake_threshold {
        assert_eq!(
            result, None,
            "below the lower flake threshold a row recovers"
        );
    } else {
        assert_eq!(
            result, stored,
            "at or above the flake threshold the stored state stays"
        );
    }
    kani::cover!(score.as_f64() < flake_threshold);
    kani::cover!(score.as_f64() >= flake_threshold && score.as_f64() < recover_threshold);
}

#[kani::proof]
#[kani::unwind(2)]
fn next_flaky_since_nan_thresholds_are_inert_for_new_state() {
    let (stored, now) = any_flaky_state();
    kani::assume(stored.is_none());
    let score = any_score();
    let flake_threshold: f64 = kani::any();
    let recover_threshold: f64 = kani::any();
    kani::assume(flake_threshold.is_nan());
    let result = next_flaky_since(stored, score, flake_threshold, recover_threshold, now);
    assert_eq!(
        result, None,
        "a NaN flake threshold never starts a flaky state"
    );
    kani::cover!(score.as_f64() == 1.0);
}

#[kani::proof]
#[kani::unwind(2)]
fn next_flaky_since_nan_thresholds_use_the_other_threshold_for_stored_state() {
    let (stored, now) = any_flaky_state();
    kani::assume(stored.is_some());
    let score = any_score();
    let flake_threshold: f64 = kani::any();
    let recover_threshold: f64 = kani::any();
    kani::assume(flake_threshold.is_nan() && !recover_threshold.is_nan());
    let result = next_flaky_since(stored, score, flake_threshold, recover_threshold, now);
    if score.as_f64() < recover_threshold {
        assert_eq!(
            result, None,
            "the finite recover threshold clears the state"
        );
    } else {
        assert_eq!(
            result, stored,
            "the finite recover threshold keeps the state"
        );
    }
    kani::cover!(result.is_none());
    kani::cover!(result.is_some());
}

#[kani::proof]
#[kani::unwind(2)]
fn next_flaky_since_both_nan_thresholds_keep_stored_state() {
    let (stored, now) = any_flaky_state();
    kani::assume(stored.is_some());
    let score = any_score();
    let flake_threshold: f64 = kani::any();
    let recover_threshold: f64 = kani::any();
    kani::assume(flake_threshold.is_nan() && recover_threshold.is_nan());
    let result = next_flaky_since(stored, score, flake_threshold, recover_threshold, now);
    assert_eq!(
        result, stored,
        "with both thresholds NaN the stored state stays"
    );
    kani::cover!(score.as_f64() == 0.0);
    kani::cover!(score.as_f64() == 1.0);
}

#[kani::proof]
#[kani::unwind(2)]
fn next_flaky_since_nan_recover_threshold_recovers_at_the_flake_threshold() {
    let (stored, now) = any_flaky_state();
    kani::assume(stored.is_some());
    let score = any_score();
    let flake_threshold: f64 = kani::any();
    let recover_threshold: f64 = kani::any();
    kani::assume(!flake_threshold.is_nan() && recover_threshold.is_nan());
    let result = next_flaky_since(stored, score, flake_threshold, recover_threshold, now);
    // `f64::min` ignores the NaN operand, so the flake threshold alone decides
    // and the row has no hysteresis band.
    assert_eq!(
        result.is_none(),
        score.as_f64() < flake_threshold,
        "with a NaN recover threshold the state clears below the flake threshold and only there"
    );
    if let Some(instant) = result {
        assert_eq!(Some(instant), stored, "a kept instant is the stored one");
    }
    kani::cover!(result.is_none());
    kani::cover!(result.is_some());
}

#[kani::proof]
#[kani::unwind(2)]
fn is_broken_a_nonpositive_threshold_is_disabled() {
    let fail_streak: i64 = kani::any();
    let broken_streak: i64 = kani::any();
    kani::assume(broken_streak <= 0);
    assert!(
        !is_broken(fail_streak, broken_streak),
        "a non-positive broken streak disables broken detection"
    );
    kani::cover!(fail_streak == i64::MAX);
    kani::cover!(broken_streak == 0);
}

#[kani::proof]
#[kani::unwind(2)]
fn is_broken_a_positive_threshold_means_reaching_it() {
    let fail_streak: i64 = kani::any();
    let broken_streak: i64 = kani::any();
    kani::assume(broken_streak > 0);
    assert_eq!(
        is_broken(fail_streak, broken_streak),
        fail_streak >= broken_streak,
        "a positive threshold is reached exactly when fail_streak is at least it"
    );
    kani::cover!(is_broken(fail_streak, broken_streak));
    kani::cover!(!is_broken(fail_streak, broken_streak));
}

#[kani::proof]
#[kani::unwind(2)]
fn is_broken_monotone_in_fail_streak() {
    let low: i64 = kani::any();
    let high: i64 = kani::any();
    let broken_streak: i64 = kani::any();
    kani::assume(broken_streak > 0 && low <= high);
    kani::assume(is_broken(low, broken_streak));
    assert!(
        is_broken(high, broken_streak),
        "raising the fail streak cannot undo broken detection"
    );
    kani::cover!(low < high);
}
