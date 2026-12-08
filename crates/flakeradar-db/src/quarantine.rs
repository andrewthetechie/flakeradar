//! Quarantine: a human's decision that a flaky Test is skipped for now.
//!
//! This module owns the `(quarantined, quarantined_at, quarantine_reason,
//! quarantine_expires_at)` state for `test_cases`. The REST route turns a
//! `QuarantineIn` body into the [`crate::decision::Decision`] it describes
//! through [`crate::decision`] — the one conversion in the workspace — and writes
//! it through [`crate::decision::set_decision`], the one decision write; the
//! columns are the Test descriptor's, which `crate::entity` states.
//! [`quarantine_list`] serves the skip list the runners poll, and
//! [`clear_expired_quarantines`] states the lapse rule the retention loop's prune
//! consumes. A quarantined Test keeps listing in
//! the leaderboard, and the runner skip list serves it until the expiry clears
//! or a new request releases it.

// Rust guideline compliant 2026-07-21

use flakeradar_core::dto::QuarantineItem;
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{ConnectionTrait, Value};

use crate::error::DbError;
use crate::sql::{fingerprint, get, id, optional_timestamp, rows};

/// For test runners: the quarantined Tests to skip in one Repo and Project.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn quarantine_list(
    db: &impl ConnectionTrait,
    repo: &str,
    project: &str,
) -> Result<Vec<QuarantineItem>, DbError> {
    let sql = "SELECT t.* FROM test_cases t \
           JOIN projects p ON p.id = t.project_id \
           JOIN repos r ON r.id = p.repo_id \
          WHERE r.name = $1 AND p.name = $2 AND t.quarantined \
          ORDER BY t.name, t.id";
    let mut items = Vec::new();
    for row in rows(
        db,
        sql,
        vec![
            Value::from(repo.to_owned()),
            Value::from(project.to_owned()),
        ],
    )
    .await?
    {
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
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn clear_expired_quarantines(
    db: &impl ConnectionTrait,
    now: DateTimeWithTimeZone,
) -> Result<Vec<(i32, String)>, DbError> {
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
        .map(|row| Ok((get::<i32>(row, "id")?, get::<String>(row, "name")?)))
        .collect()
}
