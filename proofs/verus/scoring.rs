//! Verus proofs for the pure counting and threshold rules in scoring.rs.
//!
//! The executable functions are copies of the code in
//! crates/flakeradar-core/src/scoring.rs and helpers.rs; `check.sh` fails when
//! the copy and the source drift apart. Specification functions describe the
//! rule without looking at the loop.

// Rust guideline compliant 2026-07-21

use std::collections::HashMap as BTreeMap;
use std::hash::RandomState;
use vstd::laws_eq::obeys_concrete_eq;
use vstd::prelude::*;
use vstd::std_specs::hash::{builds_valid_hashers, hash_map_inv, hash_map_wf, obeys_key_model};
use vstd::std_specs::iter::*;

verus! {

broadcast use vstd::std_specs::hash::group_hash_axioms;

// Verus has no specification for these f64 methods. The proof only reasons
// about the counting around them, so their results stay unconstrained.
pub assume_specification[f64::powf](a: f64, b: f64) -> f64;
pub assume_specification[f64::min](a: f64, b: f64) -> f64;

/// The number of non-skipped Executions at which a flip rate is fully trusted.
pub const FULL_CONFIDENCE_SAMPLES: usize = 7;

/// A sample or Execution count as a float.
pub fn count_as_f64(count: usize) -> (r: f64) {
    count as f64
}

/// The four Execution statuses, copied from model.rs.
#[derive(Clone, Copy, PartialEq, Eq, Structural)]
pub enum ExecutionStatus {
    Passed,
    Failed,
    Error,
    Skipped,
}

impl ExecutionStatus {
    /// Whether this status counts as failing for flakiness scoring.
    pub open spec fn is_failing_spec(self) -> bool {
        matches!(self, Self::Failed | Self::Error)
    }

    /// Whether this status counts as failing for flakiness scoring.
    pub fn is_failing(self) -> (r: bool)
        ensures
            r == self.is_failing_spec(),
    {
        matches!(self, Self::Failed | Self::Error)
    }
}

/// The number of non-skipped passing entries before the first failing entry,
/// scanning `s` from `i`.
///
/// This is the rule: skipped entries do not count, a failing entry stops the
/// count, and a passing entry adds one. At the end of the sequence the count
/// stops, so the result is at most the length.
pub open spec fn clean_streak_from(s: Seq<ExecutionStatus>, i: int) -> nat
    decreases s.len() - i,
{
    if i >= s.len() {
        0
    } else if s[i] == ExecutionStatus::Skipped {
        clean_streak_from(s, i + 1)
    } else if s[i].is_failing_spec() {
        0
    } else {
        1 + clean_streak_from(s, i + 1)
    }
}

/// The number of consecutive non-skipped failing entries, the reverse rule.
pub open spec fn fail_streak_from(s: Seq<ExecutionStatus>, i: int) -> nat
    decreases s.len() - i,
{
    if i >= s.len() {
        0
    } else if s[i] == ExecutionStatus::Skipped {
        fail_streak_from(s, i + 1)
    } else if s[i].is_failing_spec() {
        1 + fail_streak_from(s, i + 1)
    } else {
        0
    }
}

proof fn lemma_clean_skip(s: Seq<ExecutionStatus>, i: int)
    requires
        0 <= i < s.len(),
        s[i] == ExecutionStatus::Skipped,
    ensures
        clean_streak_from(s, i) == clean_streak_from(s, i + 1),
{}

proof fn lemma_clean_passing(s: Seq<ExecutionStatus>, i: int)
    requires
        0 <= i < s.len(),
        !s[i].is_failing_spec(),
        s[i] != ExecutionStatus::Skipped,
    ensures
        clean_streak_from(s, i) == 1 + clean_streak_from(s, i + 1),
{}

proof fn lemma_clean_failing(s: Seq<ExecutionStatus>, i: int)
    requires
        0 <= i < s.len(),
        s[i].is_failing_spec(),
    ensures
        clean_streak_from(s, i) == 0,
{}

proof fn lemma_skip_prefix(s: Seq<ExecutionStatus>, start: int, end: int)
    requires
        0 <= start <= end <= s.len(),
        forall|j: int| start <= j < end ==> s[j] == ExecutionStatus::Skipped,
    ensures
        clean_streak_from(s, start) == clean_streak_from(s, end),
    decreases end - start,
{
    if start < end {
        assert(s[start] == ExecutionStatus::Skipped);
        lemma_skip_prefix(s, start + 1, end);
    }
}

proof fn lemma_fail_skip(s: Seq<ExecutionStatus>, i: int)
    requires
        0 <= i < s.len(),
        s[i] == ExecutionStatus::Skipped,
    ensures
        fail_streak_from(s, i) == fail_streak_from(s, i + 1),
{}

proof fn lemma_fail_failing(s: Seq<ExecutionStatus>, i: int)
    requires
        0 <= i < s.len(),
        s[i].is_failing_spec(),
    ensures
        fail_streak_from(s, i) == 1 + fail_streak_from(s, i + 1),
{}

proof fn lemma_fail_passing(s: Seq<ExecutionStatus>, i: int)
    requires
        0 <= i < s.len(),
        !s[i].is_failing_spec(),
        s[i] != ExecutionStatus::Skipped,
    ensures
        fail_streak_from(s, i) == 0,
{}


/// The map a prefix of Executions builds: for each commit SHA, whether it saw
/// a pass and whether it saw a fail, ignoring skipped Executions.
pub open spec fn record_sha<'a>(
    m: Map<&'a str, (bool, bool)>,
    sha: &'a str,
    status: ExecutionStatus,
) -> Map<&'a str, (bool, bool)> {
    if status == ExecutionStatus::Skipped {
        m
    } else if status == ExecutionStatus::Failed || status == ExecutionStatus::Error {
        let old = if m.dom().contains(sha) { m[sha] } else { (false, false) };
        m.insert(sha, (old.0, true))
    } else {
        let old = if m.dom().contains(sha) { m[sha] } else { (false, false) };
        m.insert(sha, (true, old.1))
    }
}

/// The map built from the first `k` Executions.
pub open spec fn recorded_upto<'a>(
    executions: Seq<(&'a str, ExecutionStatus)>,
    k: int,
) -> Map<&'a str, (bool, bool)>
    decreases k,
{
    if k <= 0 {
        Map::empty()
    } else {
        let (sha, status) = executions[k - 1];
        record_sha(recorded_upto(executions, k - 1), sha, status)
    }
}

/// The number of commit SHAs that recorded both a pass and a fail.
pub open spec fn count_proven_shas(m: Map<&str, (bool, bool)>) -> nat {
    m.dom().filter(|sha: &str| m[sha].0 && m[sha].1).len()
}

/// The number of commit SHAs that recorded both a pass and a fail.
///
/// This proof uses `HashMap` in place of `BTreeMap`, because Verus has no
/// specification for `BTreeMap::entry` and `Entry::or_insert`. It proves the
/// map update rule and an upper bound, but not that the final count equals
/// `count_proven_shas`.
#[verifier::loop_isolation(false)]
pub fn count_proven_flakes(executions: &[(&str, ExecutionStatus)]) -> (n: usize)
    ensures
        n <= executions.len(),
        n as nat <= recorded_upto(executions@, executions@.len() as int).dom().len(),
{
    let mut by_sha: BTreeMap<&str, (bool, bool)> = BTreeMap::new();
    proof {
        assume(obeys_key_model::<&str>());
        assume(obeys_concrete_eq::<&str>());
        assert(builds_valid_hashers::<RandomState>());
        assert(hash_map_inv(&by_sha));
    }
    for (sha, status) in iter: executions
        invariant
            iter.index() <= executions.len(),
            hash_map_wf(&by_sha),
            hash_map_inv(&by_sha),
            by_sha@ == recorded_upto(executions@, iter.index() as int),
            by_sha@.dom().len() <= iter.index(),
        ensures
            by_sha@ == recorded_upto(executions@, executions.len() as int),
    {
        if *status == ExecutionStatus::Skipped {
            proof {
                assert(record_sha(
                    by_sha@,
                    iter.seq()[iter.index() as int].0,
                    iter.seq()[iter.index() as int].1,
                ) == by_sha@);
            }
            continue;
        }
        proof {
            assert(*status != ExecutionStatus::Skipped);
        }
        let entry = by_sha.entry(sha).or_insert((false, false));
        if status.is_failing() {
            entry.1 = true;
        } else {
            entry.0 = true;
        }
        proof {
            assert(executions@[iter.index() as int] == iter.seq()[iter.index() as int]);
            assert(iter.seq()[iter.index() as int].0 == *sha);
            assert(iter.seq()[iter.index() as int].1 == *status);
            assert(hash_map_inv(&by_sha));
            let k = iter.seq()[iter.index() as int].0;
            let st = iter.seq()[iter.index() as int].1;
            let old = recorded_upto(executions@, iter.index() as int);
            assert(old.dom().contains(k) || !old.dom().contains(k));
            assert(by_sha@.dom().contains(k));
            assert(by_sha@ =~= record_sha(old, k, st));
            assert(by_sha@.dom() == if old.dom().contains(k) {
                old.dom()
            } else {
                old.dom().insert(k)
            });
            vstd::set::lemma_set_insert_len(old.dom(), k);
        }
    }
    proof {
        assert(builds_valid_hashers::<RandomState>());
        assert(hash_map_wf(&by_sha));
        assert(by_sha@ == recorded_upto(executions@, executions@.len() as int));
    }
    by_sha
        .values()
        .filter(|(passed, failed)| *passed && *failed)
        .count()
}


/// The entries `flip_score` weighs: the newest `window` entries that are not
/// skipped.
///
/// The counting bounds are this function's contract: the list never grows past
/// the slice or the window. `.copied()` is written as `.map(|status| *status)`,
/// because Verus does not support the `Copied` adaptor.
pub fn relevant_statuses(statuses: &[ExecutionStatus], window: usize) -> (relevant: Vec<ExecutionStatus>)
    ensures
        relevant@.len() <= statuses@.len(),
        relevant@.len() <= window,
{
    statuses
        .iter()
        .take(window)
        .map(|status| *status)
        .filter(|status| *status != ExecutionStatus::Skipped)
        .collect()
}

/// The decayed transition rate over the newest `window` Executions.
///
/// This is a copy of `flip_score` that calls `relevant_statuses` where the
/// product writes the iterator chain (`check_copies.py` rewrites the call to
/// the chain's tokens). The f64 weight methods are uninterpreted, so this
/// proves only the counting around them: the relevant list stays inside the
/// slice and the window, and a slice or window shorter than two entries
/// scores 0.0.
pub fn flip_score(statuses: &[ExecutionStatus], decay: f64, window: usize) -> (r: f64)
    ensures
        (statuses@.len() < 2 || window < 2) ==> r == 0.0f64,
        statuses@.len() == 0 ==> r == 0.0f64,
{
    let relevant: Vec<ExecutionStatus> = relevant_statuses(statuses, window);
    if relevant.len() < 2 {
        return 0.0;
    }

    let mut numerator = 0.0;
    let mut denominator = 0.0;
    for (offset, (newer, older)) in relevant.iter().zip(relevant.iter().skip(1)).enumerate() {
        let weight = decay.powf(count_as_f64(offset));
        denominator += weight;
        if newer.is_failing() != older.is_failing() {
            numerator += weight;
        }
    }
    let raw = numerator / denominator;
    let confidence =
        1.0_f64.min(count_as_f64(relevant.len() - 1) / count_as_f64(FULL_CONFIDENCE_SAMPLES - 1));
    raw * confidence
}

/// Non-skipped passing Executions since the newest failure.
pub fn clean_streak(statuses: &[ExecutionStatus]) -> (streak: usize)
    ensures
        streak as nat == clean_streak_from(statuses@, 0),
        streak <= statuses.len(),
        // The newest non-skipped entry failing means zero.
        (exists|i: int|
            0 <= i < statuses@.len()
                && (forall|j: int| 0 <= j < i ==> statuses@[j] == ExecutionStatus::Skipped)
                && statuses@[i].is_failing_spec()) ==> streak == 0,
{
    let mut streak = 0;
    for status in iter: statuses
        invariant_except_break
            iter.index() <= statuses.len(),
            streak <= iter.index(),
            streak as nat + clean_streak_from(statuses@, iter.index() as int) == clean_streak_from(
                statuses@,
                0,
            ),
        ensures
            streak as nat == clean_streak_from(statuses@, 0),
            streak <= statuses.len(),
    {
        proof {
            assert(iter.index() < statuses.len());
            assert(statuses@[iter.index() as int] == *status);
        }
        if *status == ExecutionStatus::Skipped {
            proof {
                assert(statuses@[iter.index() as int] == ExecutionStatus::Skipped);
                lemma_clean_skip(statuses@, iter.index() as int);
            }
            continue;
        }
        if status.is_failing() {
            proof {
                assert(statuses@[iter.index() as int].is_failing_spec());
                lemma_clean_failing(statuses@, iter.index() as int);
            }
            break;
        }
        proof {
            assert(statuses@[iter.index() as int] == ExecutionStatus::Passed);
            lemma_clean_passing(statuses@, iter.index() as int);
        }
        streak += 1;
    }
    proof {
        if exists|i: int|
            0 <= i < statuses@.len()
                && (forall|j: int| 0 <= j < i ==> statuses@[j] == ExecutionStatus::Skipped)
                && statuses@[i].is_failing_spec()
        {
            let i = choose|i: int|
                0 <= i < statuses@.len()
                    && (forall|j: int| 0 <= j < i ==> statuses@[j] == ExecutionStatus::Skipped)
                    && statuses@[i].is_failing_spec();
            lemma_skip_prefix(statuses@, 0, i);
            lemma_clean_failing(statuses@, i);
            assert(streak == 0);
        }
    }
    streak
}

/// Consecutive non-skipped failures, newest first, the reverse of a Clean streak.
pub fn fail_streak(statuses: &[ExecutionStatus]) -> (streak: usize)
    ensures
        streak as nat == fail_streak_from(statuses@, 0),
        streak <= statuses.len(),
{
    let mut streak = 0;
    for status in iter: statuses
        invariant_except_break
            iter.index() <= statuses.len(),
            streak <= iter.index(),
            streak as nat + fail_streak_from(statuses@, iter.index() as int) == fail_streak_from(
                statuses@,
                0,
            ),
        ensures
            streak as nat == fail_streak_from(statuses@, 0),
            streak <= statuses.len(),
    {
        proof {
            assert(iter.index() < statuses.len());
            assert(statuses@[iter.index() as int] == *status);
        }
        if *status == ExecutionStatus::Skipped {
            proof {
                assert(statuses@[iter.index() as int] == ExecutionStatus::Skipped);
                lemma_fail_skip(statuses@, iter.index() as int);
            }
            continue;
        }
        if !status.is_failing() {
            proof {
                assert(!statuses@[iter.index() as int].is_failing_spec());
                assert(statuses@[iter.index() as int] != ExecutionStatus::Skipped);
                lemma_fail_passing(statuses@, iter.index() as int);
            }
            break;
        }
        proof {
            assert(statuses@[iter.index() as int].is_failing_spec());
            lemma_fail_failing(statuses@, iter.index() as int);
        }
        streak += 1;
    }
    streak
}

/// A Flakiness score, transcribed to an integer for the threshold rule.
#[derive(Clone, Copy)]
pub struct Score(pub i64);

impl Score {
    /// The score as the number the threshold comparison reads.
    pub open spec fn as_i64_spec(self) -> int {
        self.0 as int
    }

    /// The score as a number.
    pub fn as_i64(self) -> (r: i64)
        ensures
            r as int == self.as_i64_spec(),
    {
        self.0
    }
}

/// The lower of the Recover and Flake thresholds.
pub open spec fn threshold_floor(recover_threshold: int, flake_threshold: int) -> int {
    if recover_threshold <= flake_threshold {
        recover_threshold
    } else {
        flake_threshold
    }
}

/// The rule `next_flaky_since` implements, stated over integer scores.
///
/// Without a stored instant, a score at or over the Flake threshold starts one
/// at `now`, and a lower score leaves it absent. With a stored instant, a score
/// under the lower threshold clears it, and any other score keeps the stored
/// instant unchanged.
pub open spec fn next_flaky_since_rule<T>(
    before: Option<T>,
    score: int,
    flake_threshold: int,
    recover_threshold: int,
    after: Option<T>,
    now: T,
) -> bool {
    match before {
        None => match after {
            Some(r) => r == now && score >= flake_threshold,
            None => score < flake_threshold,
        },
        Some(stored) => match after {
            None => score < threshold_floor(recover_threshold, flake_threshold),
            Some(r) => r == stored && score >= threshold_floor(recover_threshold, flake_threshold),
        },
    }
}

/// The flaky state moves only at a crossing of a threshold.
///
/// An absent state appears only when the score reaches the Flake threshold.
/// A stored instant is cleared only when the score falls under the lower
/// threshold. Between the two thresholds the state is what it was.
pub open spec fn moves_only_at_crossing<T>(
    before: Option<T>,
    score: int,
    flake_threshold: int,
    recover_threshold: int,
    after: Option<T>,
) -> bool {
    before != after
        ==> ((after is Some && before is None) ==> score >= flake_threshold)
            && ((after is None && before is Some)
                ==> score < threshold_floor(recover_threshold, flake_threshold))
}

/// The flaky state a row holds after a Report, over an integer score.
///
/// Verus has no specification for `f64::min`, and treats floating point
/// comparisons as uninterpreted, so this is the integer transcription of
/// `next_flaky_since` from helpers.rs.
pub fn next_flaky_since<T>(
    flaky_since: Option<T>,
    score: Score,
    flake_threshold: i64,
    recover_threshold: i64,
    now: T,
) -> (result: Option<T>)
    ensures
        next_flaky_since_rule(
            flaky_since,
            score.as_i64_spec(),
            flake_threshold as int,
            recover_threshold as int,
            result,
            now,
        ),
        moves_only_at_crossing(
            flaky_since,
            score.as_i64_spec(),
            flake_threshold as int,
            recover_threshold as int,
            result,
        ),
{
    match flaky_since {
        None if score.as_i64() >= flake_threshold => Some(now),
        None => None,
        Some(_) if score.as_i64() < recover_threshold.min(flake_threshold) => None,
        Some(stored) => Some(stored),
    }
}

} // verus!
