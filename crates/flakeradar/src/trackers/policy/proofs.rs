// Rust guideline compliant 2026-07-21

//! Kani proof harnesses for the Tracker status policy table.

use super::Action::{Rearm, SkipRepo, SkipRow, Stop, Use};
use super::{Action, Operation, Verdict, action, batch_stop};

/// The policy the module doc states, written out independently of `action`.
///
/// Rows are `Operation` values in declaration order and columns are `Verdict`
/// values in declaration order.
const TABLE: [[Action; 8]; 6] = [
    // File: Accepted, RateLimited, Unauthorized, RepoDenied, NotFound, Gone, Other, Unreachable
    [
        Use, Stop, SkipRepo, SkipRepo, SkipRepo, SkipRepo, SkipRow, Stop,
    ],
    // Sync
    [
        Use, Stop, SkipRepo, SkipRepo, Rearm, SkipRepo, SkipRow, Stop,
    ],
    // Note
    [
        Use, Stop, SkipRow, SkipRepo, SkipRepo, SkipRepo, SkipRow, Stop,
    ],
    // CloseNote
    [
        Use, Stop, SkipRow, SkipRepo, SkipRepo, SkipRepo, SkipRow, Stop,
    ],
    // CloseDeleted
    [
        Use, Stop, SkipRow, SkipRow, SkipRow, SkipRow, SkipRow, SkipRow,
    ],
    // Reopen
    [Use, Stop, SkipRepo, SkipRepo, Rearm, Rearm, SkipRow, Stop],
];

fn operation_at(index: usize) -> Operation {
    match index {
        0 => Operation::File,
        1 => Operation::Sync,
        2 => Operation::Note,
        3 => Operation::CloseNote,
        4 => Operation::CloseDeleted,
        _ => Operation::Reopen,
    }
}

fn verdict_at(index: usize) -> Verdict {
    match index {
        0 => Verdict::Accepted,
        1 => Verdict::RateLimited,
        2 => Verdict::Unauthorized,
        3 => Verdict::RepoDenied,
        4 => Verdict::NotFound,
        5 => Verdict::Gone,
        6 => Verdict::Other,
        _ => Verdict::Unreachable,
    }
}

#[kani::proof]
#[kani::unwind(2)]
fn action_matches_the_documented_table_in_every_cell() {
    let row: u8 = kani::any();
    let column: u8 = kani::any();
    kani::assume(row < 6);
    kani::assume(column < 8);
    let row = usize::from(row);
    let column = usize::from(column);
    let expected = TABLE[row][column];
    let chosen = action(operation_at(row), verdict_at(column));
    assert_eq!(chosen, expected, "every cell of the policy table");
    match chosen {
        Use => kani::cover!(chosen == Use),
        Rearm => kani::cover!(chosen == Rearm),
        SkipRow => kani::cover!(chosen == SkipRow),
        SkipRepo => kani::cover!(chosen == SkipRepo),
        Stop => kani::cover!(chosen == Stop),
    }
}

#[kani::proof]
#[kani::unwind(2)]
fn only_unreachable_ends_a_batch_as_unreachable() {
    let column: u8 = kani::any();
    kani::assume(column < 8);
    let verdict = verdict_at(usize::from(column));
    let stop = batch_stop(verdict);
    assert_eq!(
        stop == super::BatchStop::Unreachable,
        verdict == Verdict::Unreachable
    );
    kani::cover!(verdict == Verdict::Unreachable);
    kani::cover!(verdict == Verdict::RateLimited);
}
