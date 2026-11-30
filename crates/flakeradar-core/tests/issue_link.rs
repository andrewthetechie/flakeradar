//! What this module promises, asserted from outside it.

// Rust guideline compliant 2026-07-21

use flakeradar_core::issue_link::clears_fixed_note;

#[test]
fn a_clean_streak_of_zero_clears_a_fixed_note() {
    assert!(
        clears_fixed_note(0),
        "ADR 0007: a streak of 0 clears the note"
    );
}

#[test]
fn a_positive_clean_streak_keeps_a_fixed_note() {
    assert!(
        !clears_fixed_note(1),
        "any other streak leaves the stamp alone"
    );
}
