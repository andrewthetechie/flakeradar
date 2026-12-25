// Rust guideline compliant 2026-07-21

//! Kani harnesses for the pure retention batch rules.

use super::{PruneResult, batch_limit, cutoff};
use chrono::TimeDelta;

/// Independent rule: a round is full when a counted table equals the batch.
fn is_full_expected(round: &PruneResult, batch: u64) -> bool {
    round.reports == batch
        || round.failed_reports == batch
        || round.executions == batch
        || round.runs == batch
        || round.job_executions == batch
        || round.test_score_history == batch
        || round.job_score_history == batch
        || round.audit_events == batch
        || round.oauth_requests == batch
        || round.oauth_tokens == batch
        || round.oauth_grants == batch
        || round.oauth_clients == batch
}

/// A negative batch deletes nothing; a non-negative batch is its count.
#[kani::proof]
#[kani::unwind(1)]
fn batch_limit_never_wraps_a_negative_setting() {
    let batch: i64 = kani::any();
    let limit = batch_limit(batch);
    if batch < 0 {
        assert_eq!(limit, 0);
    } else {
        assert_eq!(limit, batch as u64);
    }
    kani::cover!(batch < 0);
    kani::cover!(batch == 0);
    kani::cover!(batch > 0);
}

/// A round is full when any one table deleted a full batch.
#[kani::proof]
#[kani::unwind(14)]
fn full_round_checks_every_table_separately() {
    let round = PruneResult {
        reports: kani::any(),
        failed_reports: kani::any(),
        executions: kani::any(),
        runs: kani::any(),
        job_executions: kani::any(),
        test_score_history: kani::any(),
        job_score_history: kani::any(),
        expired_quarantines: kani::any(),
        expired_acknowledgements: kani::any(),
        notifications_dropped: kani::any(),
        audit_events: kani::any(),
        audit_read_counts: kani::any(),
        oauth_requests: kani::any(),
        oauth_tokens: kani::any(),
        oauth_grants: kani::any(),
        oauth_clients: kani::any(),
    };
    let batch: u64 = kani::any();
    assert_eq!(round.is_full(batch), is_full_expected(&round, batch));
    kani::cover!(round.test_score_history == batch && round.job_score_history == 0);
    kani::cover!(!round.is_full(batch));
}

/// The cutoff clamps extreme day settings instead of overflowing.
#[kani::proof]
#[kani::unwind(1)]
fn cutoff_clamps_extreme_day_settings() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00")
        .expect("the fixed instant parses")
        .fixed_offset();
    assert_eq!(cutoff(now, 0), now);
    assert_eq!(cutoff(now, 7), now - TimeDelta::days(7));
    assert_eq!(cutoff(now, i64::MAX), now - TimeDelta::days(100_000));
    assert_eq!(cutoff(now, i64::MIN), now + TimeDelta::days(100_000));
    assert_eq!(cutoff(now, 100_000), now - TimeDelta::days(100_000));
    assert_eq!(cutoff(now, -100_000), now + TimeDelta::days(100_000));
    kani::cover!(cutoff(now, 7) < now);
}
