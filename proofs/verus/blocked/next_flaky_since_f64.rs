//! The direct f64 attempt at helpers.rs next_flaky_since, kept to record what
//! Verus refuses. check.sh does not run this file.

// Rust guideline compliant 2026-07-21

use vstd::prelude::*;

verus! {

#[derive(Clone, Copy)]
pub struct Score(pub f64);

impl Score {
    pub fn as_f64(self) -> f64 {
        self.0
    }
}

pub fn next_flaky_since<T>(
    flaky_since: Option<T>,
    score: Score,
    flake_threshold: f64,
    recover_threshold: f64,
    now: T,
) -> (result: Option<T>)
    ensures
        match flaky_since {
            None => match result {
                Some(_) => score.as_f64() >= flake_threshold,
                None => score.as_f64() < flake_threshold,
            },
            Some(stored) => match result {
                None => score.as_f64() < recover_threshold.min(flake_threshold),
                Some(r) => r == stored,
            },
        },
{
    match flaky_since {
        None if score.as_f64() >= flake_threshold => Some(now),
        None => None,
        Some(_) if score.as_f64() < recover_threshold.min(flake_threshold) => None,
        Some(stored) => Some(stored),
    }
}

} // verus!
