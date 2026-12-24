//! Acknowledge: a human's decision that a flaky Test or Job is owned for now.
//!
//! This module owns the `(acknowledged_until, acknowledge_reason)` pair for both
//! acknowledgeable entities. The REST route turns an `AcknowledgeIn` body into
//! the [`crate::decision::Decision`] it describes through [`crate::decision`] —
//! the one conversion in the workspace — and writes it through
//! [`crate::decision::set_decision`], the one decision write; the pair is the
//! descriptor's own columns, which `crate::entity` states. The retention
//! loop clears the same pair through [`crate::decision::clear_expired`], whose
//! lapse rule this module's clear states, when the expiry passes. An acknowledged
//! row still lists
//! in the leaderboard until the expiry clears, so the decision is reversible by
//! waiting or by a new request.
//!
//! The mechanism lives in one place for both targets: `crate::decision` states how
//! an acknowledgement's expiry takes effect, and the read filters and the filing
//! gate build their clauses from that statement instead of spelling the comparison,
//! so no statement can drift from the others. The clear the lapse path reaches states
//! the lapse rule the retention loop's prune consumes — the same arrangement
//! `crate::quarantine` keeps for a quarantine.
//!
//! The row is read and mapped through the shared entry points in `crate::reads`;
//! the table the write updates is named by the descriptor in `crate::entity`,
//! not by this module.

// Rust guideline compliant 2026-07-21

use flakeradar_core::model::EntityKind;
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{ConnectionTrait, Value};

use crate::decision::ExpiredDecision;
use crate::entity::entity;
use crate::error::DbError;
use crate::sql::{get, one, rows};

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
/// Reached through [`crate::decision::clear_expired`], the one lapse path, which is
/// what names this clear's decision; nothing else calls it directly.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "clear expired acknowledgements", skip_all, fields(db.operation.name = "clear expired acknowledgements"))]
pub(crate) async fn clear_expired_acknowledgements(
    db: &impl ConnectionTrait,
    now: DateTimeWithTimeZone,
) -> Result<Vec<ExpiredDecision>, DbError> {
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
            cleared.push(ExpiredDecision {
                entity: kind,
                id: get(row, "id")?,
                name: get(row, "name")?,
            });
        }
    }
    Ok(cleared)
}
