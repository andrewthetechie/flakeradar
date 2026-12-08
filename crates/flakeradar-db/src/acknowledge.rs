//! Acknowledge: a human's decision that a flaky Test or Job is owned for now.
//!
//! This module owns the `(acknowledged_until, acknowledge_reason)` pair for both
//! acknowledgeable entities. The REST route turns an `AcknowledgeIn` body into
//! the [`crate::decision::Decision`] it describes through [`crate::decision`] —
//! the one conversion in the workspace — and writes it through
//! [`crate::decision::set_decision`], the one decision write; the pair is the
//! descriptor's own columns, which `crate::entity` states. The retention
//! loop clears the same pair through [`clear_expired_acknowledgements`] when the
//! expiry passes. An acknowledged row still lists
//! in the leaderboard until the expiry clears, so the decision is reversible by
//! waiting or by a new request.
//!
//! The rules live here, once for both targets: `live_condition` and
//! `lapsed_condition` state when an acknowledgement counts, and
//! [`clear_expired_acknowledgements`] states the lapse rule the retention loop's
//! prune consumes — the same arrangement `crate::quarantine` keeps for a
//! quarantine. The listings and the filing gate call the condition instead of
//! spelling the comparison, so no statement can drift from the others.
//!
//! The row is read and mapped through the shared entry points in `crate::reads`;
//! the table the write updates is named by the descriptor in `crate::entity`,
//! not by this module.

// Rust guideline compliant 2026-07-21

use flakeradar_core::model::EntityKind;
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{ConnectionTrait, Value};

use crate::entity::entity;
use crate::error::DbError;
use crate::sql::{Fragment, get, one, rows};

/// The condition for a live acknowledgement, over the row aliased `alias`.
///
/// This is the one place the rule is stated: an acknowledgement is live while its
/// expiry is in the future. The fragment carries the instant as its own value, so
/// no caller has to know where the clause lands: a listing and a filing gate
/// embed it at different positions and each gets its own placeholder.
#[must_use]
pub(crate) fn live_condition(alias: &str, now: DateTimeWithTimeZone) -> Fragment {
    let mut fragment = Fragment::new(format!("{alias}.acknowledged_until > $1"));
    fragment.bind(Value::from(now));
    fragment
}

/// The condition for a lapsed or absent acknowledgement, over the row aliased
/// `alias`: everything [`live_condition`] rejects, parenthesized so an `OR` in the
/// surrounding statement cannot read past it. Like [`live_condition`] it carries the
/// instant as its one value, so its caller embeds it instead of naming a position.
#[must_use]
pub(crate) fn lapsed_condition(alias: &str, now: DateTimeWithTimeZone) -> Fragment {
    let mut fragment = Fragment::new(format!(
        "({alias}.acknowledged_until IS NULL OR {alias}.acknowledged_until <= $1)"
    ));
    fragment.bind(Value::from(now));
    fragment
}

/// One acknowledgement the lapse cleared.
///
/// A named row, so the caller states which entity it is logging rather than
/// reading a table name out of a tuple.
#[derive(Debug, Clone)]
pub struct ExpiredAcknowledgement {
    /// Whether the cleared row was a Test or a Job.
    pub kind: EntityKind,
    /// The cleared row's id.
    pub id: i32,
    /// The cleared row's name.
    pub name: String,
}

/// Clears every acknowledgement whose human-set end has passed, all in this round.
///
/// This is the one place the lapse rule is stated: a row whose expiry passed loses
/// the same pair [`crate::decision::set_decision`] stores. One `UPDATE ...
/// RETURNING` per table clears that table's whole set, so the number of
/// statements no longer grows with
/// the number of expired rows, and a table is only touched when it has a due row,
/// so a round with nothing due sends no `UPDATE` at all. The caller logs each
/// cleared row it returns, which is where the operator-facing line stays.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn clear_expired_acknowledgements(
    db: &impl ConnectionTrait,
    now: DateTimeWithTimeZone,
) -> Result<Vec<ExpiredAcknowledgement>, DbError> {
    let mut cleared = Vec::new();
    for kind in [EntityKind::Test, EntityKind::Job] {
        let table = entity(kind).table;
        let due = one(
            db,
            format!("SELECT 1 FROM {table} WHERE acknowledged_until <= $1 LIMIT 1"),
            vec![Value::from(now)],
        )
        .await?;
        if due.is_none() {
            continue;
        }
        let expired = rows(
            db,
            format!(
                "UPDATE {table} SET acknowledged_until = NULL, acknowledge_reason = NULL \
                  WHERE acknowledged_until <= $1 \
                  RETURNING id, name"
            ),
            vec![Value::from(now)],
        )
        .await?;
        for row in &expired {
            cleared.push(ExpiredAcknowledgement {
                kind,
                id: get(row, "id")?,
                name: get(row, "name")?,
            });
        }
    }
    Ok(cleared)
}
