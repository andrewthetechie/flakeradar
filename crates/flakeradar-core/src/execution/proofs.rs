// Rust guideline compliant 2026-07-21

//! Kani harnesses for the pure planning counts.

use super::PlanCounts;
use crate::model::ExecutionStatus;

/// Adding one status increments exactly its own counter.
#[kani::proof]
#[kani::unwind(5)]
fn counts_add_only_their_own_status() {
    let choice: u8 = kani::any();
    kani::assume(choice < 4);
    let status = match choice {
        0 => ExecutionStatus::Passed,
        1 => ExecutionStatus::Failed,
        2 => ExecutionStatus::Error,
        _ => ExecutionStatus::Skipped,
    };
    let mut counts = PlanCounts::default();
    counts.add(status);
    assert_eq!(
        counts.passed,
        i64::from(matches!(status, ExecutionStatus::Passed))
    );
    assert_eq!(
        counts.failed,
        i64::from(matches!(status, ExecutionStatus::Failed))
    );
    assert_eq!(
        counts.error,
        i64::from(matches!(status, ExecutionStatus::Error))
    );
    assert_eq!(
        counts.skipped,
        i64::from(matches!(status, ExecutionStatus::Skipped))
    );
    assert_eq!(counts.retried, 0);
    assert_eq!(counts.duplicate, 0);
    counts.add(status);
    match status {
        ExecutionStatus::Passed => assert_eq!(counts.passed, 2),
        ExecutionStatus::Failed => assert_eq!(counts.failed, 2),
        ExecutionStatus::Error => assert_eq!(counts.error, 2),
        ExecutionStatus::Skipped => assert_eq!(counts.skipped, 2),
    }
    kani::cover!(counts.passed == 2);
}
