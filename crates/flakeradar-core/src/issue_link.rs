//! The rules of a row's Issue link that more than one crate needs.
//!
//! A fixed note is stamped once a fix holds, and a Clean streak of 0 says the
//! newest Execution failed again, which undoes that proof: that streak is what
//! clears the stamp, so the note can be earned again (ADR 0007). The rescore
//! computes it and the Issue-link statements write it, so the rule lives here
//! where both can read it.

// Rust guideline compliant 2026-07-21

/// Whether a row's Clean streak is one that clears its fixed-note stamp (ADR
/// 0007).
#[must_use]
pub fn clears_fixed_note(clean_streak: i32) -> bool {
    clean_streak == 0
}
