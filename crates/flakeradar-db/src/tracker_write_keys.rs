//! Pending Tracker write keys and their cleanup.
//!
//! A key is written before a plugin request that needs idempotency and kept
//! until the write settles. A stopped filing batch also leaves a pending create
//! row for every candidate it did not reach, for every Tracker kind, so the next
//! leader files those candidates. The unique index on each target and operation
//! makes one pending row per write, and a plugin returns the first result when
//! the same key arrives again after a lost answer or a restart.

// Rust guideline compliant 2026-07-21

use std::fmt;

use chrono::{DateTime, TimeDelta, Utc};
use flakeradar_core::model::EntityKind;
use sea_orm::{ConnectionTrait, DbBackend, Statement, Value};

use crate::error::DbError;
use crate::issue_links::IssueTarget;
use crate::sql::{get, required_one};

const KEY_MAX_CHARS: usize = 200;

/// How long a pending create row stays recoverable for a later leader term.
///
/// After this bound the next Report that touches the Test or Job files it, as
/// before the hand-back. Lowering it drops an eligible hand-back sooner;
/// raising it makes every leader term retry older targets. Older rows stay in
/// the table because a plugin row is the idempotency key of an uncertain write.
pub const PENDING_CREATE_MAX_AGE_DAYS: i64 = 7;

/// One idempotency key sent to a plugin Tracker.
#[derive(Clone, PartialEq, Eq)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    /// Generates a fresh random key for one plugin write.
    #[must_use]
    pub fn generate() -> Self {
        Self(crate::auth::random_secret())
    }

    /// Parses a key that came from the wire or the database.
    #[must_use]
    pub fn from_wire(value: &str) -> Option<Self> {
        let valid = !value.is_empty()
            && value.chars().count() <= KEY_MAX_CHARS
            && value
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '~' | '-'));
        valid.then(|| Self(value.to_owned()))
    }

    /// The key as sent in the `Idempotency-Key` header.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for IdempotencyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("IdempotencyKey(..)")
    }
}

/// The plugin write a key belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// Create one issue.
    Create,
    /// Comment that a fix appears to hold.
    NoteFixed,
    /// Comment when a remembered close is reopened.
    ReopenComment,
}

impl Operation {
    /// The stored spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::NoteFixed => "note_fixed",
            Self::ReopenComment => "reopen_comment",
        }
    }
}

/// The target column and the other target column for `kind`.
fn target_columns(kind: EntityKind) -> (&'static str, &'static str) {
    match kind {
        EntityKind::Test => ("test_case_id", "job_id"),
        EntityKind::Job => ("job_id", "test_case_id"),
    }
}

/// Returns the pending key for one write, creating it when the write is new.
///
/// The key is reused only while the Tracker, Destination and issue id match
/// the stored row. A changed assignment or link replaces it with a fresh key
/// and resets `created_at` to `now`. The caller commits its transaction before
/// sending the request, so the key survives a restart.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the upsert fails, or
/// [`DbError::UnusableStoredValue`] when a stored key breaks its rule.
pub async fn key_for(
    db: &impl ConnectionTrait,
    target: IssueTarget,
    operation: Operation,
    tracker_id: i32,
    destination: &str,
    issue_id: &str,
    now: DateTime<Utc>,
) -> Result<IdempotencyKey, DbError> {
    let (column, other_column) = target_columns(target.entity);
    let matched = "tracker_write_keys.tracker_id = EXCLUDED.tracker_id \
        AND tracker_write_keys.destination = EXCLUDED.destination \
        AND tracker_write_keys.issue_id = EXCLUDED.issue_id";
    let sql = format!(
        "INSERT INTO tracker_write_keys ({column}, {other_column}, tracker_id, destination, \
         operation, issue_id, idempotency_key, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT ({column}, operation) WHERE {column} IS NOT NULL DO UPDATE SET \
         tracker_id = EXCLUDED.tracker_id, destination = EXCLUDED.destination, \
         issue_id = EXCLUDED.issue_id, \
         idempotency_key = CASE WHEN {matched} THEN tracker_write_keys.idempotency_key \
         ELSE EXCLUDED.idempotency_key END, \
         created_at = CASE WHEN {matched} THEN tracker_write_keys.created_at \
         ELSE EXCLUDED.created_at END \
         RETURNING idempotency_key"
    );
    let candidate = IdempotencyKey::generate();
    let row = required_one(
        db,
        sql,
        vec![
            Value::from(target.entity_id),
            Value::from(None::<i32>),
            Value::from(tracker_id),
            Value::from(destination.to_owned()),
            Value::from(operation.as_str().to_owned()),
            Value::from(issue_id.to_owned()),
            Value::from(candidate.expose().to_owned()),
            Value::from(now),
        ],
        "tracker write key upsert",
    )
    .await?;
    let key: String = get(&row, "idempotency_key")?;
    IdempotencyKey::from_wire(&key).ok_or_else(|| DbError::UnusableStoredValue {
        column: "tracker_write_keys.idempotency_key",
        what: "an idempotency key",
        detail: "not a URL-safe value of at most 200 characters".to_owned(),
    })
}

/// Removes one pending key after its write settles, answering whether a row matched.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the delete fails.
pub async fn clear_matching(
    db: &impl ConnectionTrait,
    target: IssueTarget,
    operation: Operation,
    key: &IdempotencyKey,
) -> Result<bool, DbError> {
    let (column, _) = target_columns(target.entity);
    let sql = format!(
        "DELETE FROM tracker_write_keys WHERE {column} = $1 AND operation = $2 \
         AND idempotency_key = $3"
    );
    let done = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [
                Value::from(target.entity_id),
                Value::from(operation.as_str().to_owned()),
                Value::from(key.expose().to_owned()),
            ],
        ))
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Removes the pending row for one target and operation, answering whether one matched.
///
/// A filing batch hand-back writes a create row for a forge Tracker that sends
/// no key; this clears it when the create settles.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the delete fails.
pub async fn clear_for_target(
    db: &impl ConnectionTrait,
    target: IssueTarget,
    operation: Operation,
) -> Result<bool, DbError> {
    let (column, _) = target_columns(target.entity);
    let sql = format!("DELETE FROM tracker_write_keys WHERE {column} = $1 AND operation = $2");
    let done = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [
                Value::from(target.entity_id),
                Value::from(operation.as_str().to_owned()),
            ],
        ))
        .await?;
    Ok(done.rows_affected() > 0)
}

/// The Tests and Jobs with a pending create row younger than
/// [`PENDING_CREATE_MAX_AGE_DAYS`], after removing young rows whose target
/// already has a live Issue link.
///
/// A row at or older than the bound is left in the table and not answered, so a
/// plugin key for an uncertain write is never deleted.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn pending_creates(
    db: &impl ConnectionTrait,
    now: DateTime<Utc>,
) -> Result<Vec<IssueTarget>, DbError> {
    let cutoff = now - TimeDelta::days(PENDING_CREATE_MAX_AGE_DAYS);
    let cleanup = "DELETE FROM tracker_write_keys tw WHERE tw.operation = 'create' \
         AND tw.created_at > $1 \
         AND (EXISTS (SELECT 1 FROM issue_links il WHERE il.test_case_id = tw.test_case_id \
                      AND il.state <> 'closed') \
              OR EXISTS (SELECT 1 FROM issue_links il WHERE il.job_id = tw.job_id \
                         AND il.state <> 'closed'))";
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        cleanup,
        [Value::from(cutoff)],
    ))
    .await?;
    let mut targets = Vec::new();
    let sql = "SELECT test_case_id, job_id FROM tracker_write_keys \
               WHERE operation = 'create' AND created_at > $1 ORDER BY id";
    for row in crate::sql::rows(db, sql, vec![Value::from(cutoff)]).await? {
        let test_id: Option<i32> = get(&row, "test_case_id")?;
        let job_id: Option<i32> = get(&row, "job_id")?;
        if let Some(entity_id) = test_id {
            targets.push(IssueTarget {
                entity: EntityKind::Test,
                entity_id,
            });
        } else if let Some(entity_id) = job_id {
            targets.push(IssueTarget {
                entity: EntityKind::Job,
                entity_id,
            });
        }
    }
    Ok(targets)
}

/// Removes every pending key of one Tracker, answering how many rows were removed.
///
/// The admin Tracker update calls this when the address or kind changes,
/// because a key belongs to the endpoint that received it.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the delete fails.
pub async fn clear_all_for_tracker(
    db: &impl ConnectionTrait,
    tracker_id: i32,
) -> Result<u64, DbError> {
    let done = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM tracker_write_keys WHERE tracker_id = $1",
            [Value::from(tracker_id)],
        ))
        .await?;
    Ok(done.rows_affected())
}
