//! Quarantine: a human's decision that a flaky Test is skipped for now.
//!
//! This module owns the `(quarantined, quarantined_at, quarantine_reason,
//! quarantine_expires_at)` state for `test_cases`. The REST route turns a
//! `QuarantineIn` body into the [`crate::decision::Decision`] it describes
//! through [`crate::decision`] — the one conversion in the workspace — and writes
//! it through [`crate::decision::set_decision`], the one decision write; the
//! columns are the Test descriptor's, which `crate::entity` states.
//! [`quarantine_list`] serves the skip list the runners poll, and the lapse rule
//! this module's clear states is what [`crate::decision::clear_expired`], the one
//! lapse path, runs for the retention loop's prune.
//! A quarantined Test keeps listing in
//! the leaderboard, and the runner skip list serves it until the expiry clears
//! or a new request releases it.

// Rust guideline compliant 2026-07-21

use flakeradar_core::{dto::QuarantineItem, model::EntityKind};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{ConnectionTrait, Value};

use crate::decision::ExpiredDecision;
use crate::entity::entity;
use crate::error::DbError;
use crate::reads::{Scope, apply_scope};
use crate::sql::{Binds, fingerprint, get, id, optional_timestamp, rows};

/// For test runners: the quarantined Tests to skip in one Repo and Project.
///
/// The scope's `None` Project means the whole Repo, which the REST door never
/// sends: it spells its `default` fallback itself.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "list quarantine", skip_all, fields(db.operation.name = "list quarantine"))]
pub async fn quarantine_list(
    db: &impl ConnectionTrait,
    scope: &Scope,
) -> Result<Vec<QuarantineItem>, DbError> {
    let mut filter = Binds::new();
    filter.raw("t.quarantined");
    apply_scope(scope, entity(EntityKind::Test), &mut filter);
    let sql = format!(
        "SELECT t.* FROM test_cases t \
           JOIN projects p ON p.id = t.project_id \
           JOIN repos r ON r.id = p.repo_id{} \
          ORDER BY t.name, t.id",
        filter.suffix()
    );
    let mut items = Vec::new();
    for row in rows(db, sql, filter.into_values()).await? {
        items.push(QuarantineItem {
            suite: get(&row, "suite")?,
            classname: get(&row, "classname")?,
            name: get(&row, "name")?,
            fingerprint: fingerprint(&get::<String>(&row, "fingerprint")?, "fingerprint")?,
            file: get(&row, "file")?,
            line: get::<Option<i32>>(&row, "line")?.map(id),
            quarantined_at: optional_timestamp(&row, "quarantined_at")?,
            reason: get(&row, "quarantine_reason")?,
            expires_at: optional_timestamp(&row, "quarantine_expires_at")?,
        });
    }
    Ok(items)
}

/// Clears every quarantine whose human-set expiry has passed, all in this round.
///
/// This is the one place the four-column lapse rule is stated: a Test that
/// expires loses the same four values a clearing [`crate::decision::Decision`]
/// stores.
/// One `UPDATE ... RETURNING` clears the whole set, so the number of statements
/// no longer grows with the number of expired Tests. The caller logs each
/// cleared Test it returns, which is where the operator-facing line stays.
///
/// Reached through [`crate::decision::clear_expired`], the one lapse path, which is
/// what names this clear's decision; nothing else calls it directly.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub(crate) async fn clear_expired_quarantines(
    db: &impl ConnectionTrait,
    now: DateTimeWithTimeZone,
) -> Result<Vec<ExpiredDecision>, DbError> {
    let cleared = rows(
        db,
        "UPDATE test_cases SET quarantined = FALSE, quarantined_at = NULL, \
            quarantine_reason = NULL, quarantine_expires_at = NULL \
          WHERE quarantined AND quarantine_expires_at <= $1 \
          RETURNING id, name",
        vec![Value::from(now)],
    )
    .await?;
    cleared
        .iter()
        .map(|row| {
            Ok(ExpiredDecision {
                entity: EntityKind::Test,
                id: get::<i32>(row, "id")?,
                name: get::<String>(row, "name")?,
            })
        })
        .collect()
}
