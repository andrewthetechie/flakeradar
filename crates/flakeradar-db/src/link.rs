//! Single-use links that bind a User to a provider identity at its next login.
//!
//! Only the SHA-256 hash of a link secret is stored. Creating a link replaces
//! the User's previous unused link. A link is spent only when a provider login
//! succeeds and commits, so a refused login leaves it usable.

// Rust guideline compliant 2026-07-21

use chrono::{DateTime, Duration, Utc};
use flakeradar_core::auth::{AuditOutcome, Caller};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{
    ConnectionTrait, DbBackend, Statement, TransactionSession as _, TransactionTrait, Value,
};

use crate::audit::{self, AuditRecord};
use crate::auth::{AuthError, hash_secret};
use crate::error::DbError;
use crate::sql::{bigint_array, get, one, optional_timestamp, timestamp};

/// How long a link stays usable.
pub const LINK_DAYS: i64 = 7;

/// The User a live link names, without consuming it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkPreview {
    /// The link's id.
    pub link_id: i64,
    /// The User the link belongs to.
    pub user_id: i64,
    /// That User's username.
    pub username: String,
}

/// The answer of [`create`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedLink {
    /// Whether a previous unused link was replaced.
    pub replaced: bool,
    /// When the new link expires.
    pub expires_at: DateTime<Utc>,
}

/// One unused link row read under lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkRow {
    /// The link's id.
    pub id: i64,
    /// The User the link belongs to.
    pub user_id: i64,
    /// When the link expires.
    pub expires_at: DateTimeWithTimeZone,
}

/// Why a link cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkClaim {
    /// The link is live and still unused; the row is locked.
    Claimed(LinkRow),
    /// The link was already spent.
    Used,
    /// The link expired.
    Expired,
    /// No link has that id.
    Unknown,
}

/// Creates or replaces a User's unused link and audits the change.
///
/// # Errors
///
/// Returns [`AuthError::NotFound`] when the User does not exist,
/// [`AuthError::Conflict`] when another admin created a link at the same time,
/// and the database error when a statement fails.
pub async fn create(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    secret: &str,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<CreatedLink, AuthError> {
    let transaction = db.begin().await?;
    if one(
        &transaction,
        "SELECT id FROM users WHERE id = $1 FOR UPDATE".to_owned(),
        vec![Value::from(user_id)],
    )
    .await?
    .is_none()
    {
        transaction.rollback().await?;
        return Err(AuthError::NotFound("User not found".to_owned()));
    }
    let removed = transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM user_login_links WHERE user_id = $1 AND used_at IS NULL",
            vec![Value::from(user_id)],
        ))
        .await?
        .rows_affected();
    let replaced = removed > 0;
    let expires_at = now + Duration::days(LINK_DAYS);
    let inserted = transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO user_login_links (user_id, secret_hash, created_at, expires_at) \
             VALUES ($1, $2, $3, $4)",
            vec![
                Value::from(user_id),
                Value::from(hash_secret(secret)),
                Value::from(now),
                Value::from(expires_at),
            ],
        ))
        .await;
    if let Err(error) = inserted {
        transaction.rollback().await?;
        if is_unique_violation(&error) {
            return Err(AuthError::Conflict(
                "Another admin just created a link for this User. Reload.".to_owned(),
            ));
        }
        return Err(AuthError::Database(DbError::Database(error)));
    }
    audit::record(
        &transaction,
        AuditRecord {
            caller: actor,
            ip,
            action: if replaced { "link.replace" } else { "link.create" },
            repo: None,
            target: Some(&user_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(serde_json::json!({ "replaced": replaced, "expires_at": expires_at.with_timezone(&Utc) })),
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(CreatedLink {
        replaced,
        expires_at: expires_at.with_timezone(&Utc),
    })
}

/// Whether a database error is a unique-key violation.
fn is_unique_violation(error: &sea_orm::DbErr) -> bool {
    matches!(
        error.sql_err(),
        Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
    )
}

/// Deletes a User's unused link inside an existing transaction.
///
/// The caller must hold the User's row lock first: User rows lock before link
/// rows. Records `link.cancel` when a link existed. `reason` names the account
/// change that cancelled the link; `None` is an admin's direct cancellation.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement or Audit insert fails.
pub(crate) async fn cancel_unused(
    db: &impl ConnectionTrait,
    user_id: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
    reason: Option<&str>,
) -> Result<bool, DbError> {
    let removed = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM user_login_links WHERE user_id = $1 AND used_at IS NULL",
            vec![Value::from(user_id)],
        ))
        .await?
        .rows_affected();
    if removed == 0 {
        return Ok(false);
    }
    audit::record(
        db,
        AuditRecord {
            caller: actor,
            ip,
            action: "link.cancel",
            repo: None,
            target: Some(&user_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: reason.map(|reason| serde_json::json!({ "reason": reason })),
            at: now,
        },
    )
    .await?;
    Ok(true)
}

/// Cancels unused links of several Users in one delete statement.
///
/// The caller must hold each User's row lock first: User rows lock before link
/// rows. Records one `link.cancel` Audit entry for each User whose unused link
/// existed. `reason` names the account change that cancelled the links; `None`
/// is an admin's direct cancellation.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the delete or an Audit insert fails.
pub(crate) async fn cancel_unused_many(
    db: &impl ConnectionTrait,
    user_ids: &[i64],
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
    reason: Option<&str>,
) -> Result<usize, DbError> {
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM user_login_links \
              WHERE user_id = ANY($1::bigint[]) AND used_at IS NULL RETURNING user_id",
            vec![bigint_array(user_ids)],
        ))
        .await?;
    let mut canceled = Vec::with_capacity(rows.len());
    for row in &rows {
        canceled.push(get::<i64>(row, "user_id")?);
    }
    canceled.sort_unstable();
    for user_id in &canceled {
        audit::record(
            db,
            AuditRecord {
                caller: actor,
                ip,
                action: "link.cancel",
                repo: None,
                target: Some(&user_id.to_string()),
                outcome: AuditOutcome::Ok,
                detail: reason.map(|reason| serde_json::json!({ "reason": reason })),
                at: now,
            },
        )
        .await?;
    }
    Ok(canceled.len())
}

/// Cancels a User's unused link, auditing `link.cancel`.
///
/// Answers `false` when the User has no unused link.
///
/// # Errors
///
/// Returns the database error when a statement fails.
pub async fn cancel(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<bool, AuthError> {
    let transaction = db.begin().await?;
    crate::login::lock_user(&transaction, user_id).await?;
    if !cancel_unused(&transaction, user_id, actor, ip, now, None).await? {
        transaction.rollback().await?;
        return Ok(false);
    }
    transaction.commit().await?;
    Ok(true)
}

/// Reads the User a live, unused link names without changing it.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn preview(
    db: &impl ConnectionTrait,
    secret: &str,
    now: DateTimeWithTimeZone,
) -> Result<Option<LinkPreview>, DbError> {
    let row = one(
        db,
        "SELECT l.id AS link_id, l.user_id, u.username FROM user_login_links l \
           JOIN users u ON u.id = l.user_id \
          WHERE l.secret_hash = $1 AND l.used_at IS NULL AND l.expires_at > $2"
            .to_owned(),
        vec![Value::from(hash_secret(secret)), Value::from(now)],
    )
    .await?;
    row.map(|row| {
        Ok(LinkPreview {
            link_id: get(&row, "link_id")?,
            user_id: get(&row, "user_id")?,
            username: get(&row, "username")?,
        })
    })
    .transpose()
}

/// When the User's live unused link expires, if one exists.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn active_expiry(
    db: &impl ConnectionTrait,
    user_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<Option<DateTime<Utc>>, DbError> {
    let row = one(
        db,
        "SELECT expires_at FROM user_login_links \
          WHERE user_id = $1 AND used_at IS NULL AND expires_at > $2 \
          ORDER BY id DESC LIMIT 1"
            .to_owned(),
        vec![Value::from(user_id), Value::from(now)],
    )
    .await?;
    row.map(|row| timestamp(&row, "expires_at")).transpose()
}

/// Reads a link row by its id without locking or spending it.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn peek(db: &impl ConnectionTrait, link_id: i64) -> Result<Option<LinkRow>, DbError> {
    let row = one(
        db,
        "SELECT id, user_id, expires_at FROM user_login_links WHERE id = $1".to_owned(),
        vec![Value::from(link_id)],
    )
    .await?;
    row.map(|row| {
        Ok(LinkRow {
            id: get(&row, "id")?,
            user_id: get(&row, "user_id")?,
            expires_at: get(&row, "expires_at")?,
        })
    })
    .transpose()
}

/// Locks a link row by its id without spending it.
///
/// Marks nothing used, so a refused login can roll back and leave the link
/// usable. [`mark_used`] stamps it on the success branch.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn claim(
    db: &impl ConnectionTrait,
    link_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<LinkClaim, DbError> {
    let row = one(
        db,
        "SELECT id, user_id, expires_at, used_at FROM user_login_links \
          WHERE id = $1 FOR UPDATE"
            .to_owned(),
        vec![Value::from(link_id)],
    )
    .await?;
    let Some(row) = row else {
        return Ok(LinkClaim::Unknown);
    };
    if optional_timestamp(&row, "used_at")?.is_some() {
        return Ok(LinkClaim::Used);
    }
    let expires_at: DateTimeWithTimeZone = get(&row, "expires_at")?;
    if expires_at <= now {
        return Ok(LinkClaim::Expired);
    }
    Ok(LinkClaim::Claimed(LinkRow {
        id: get(&row, "id")?,
        user_id: get(&row, "user_id")?,
        expires_at,
    }))
}

/// Spends a claimed link row on the success branch.
///
/// Answers `false` when the link was already spent, which only a concurrent
/// finish can cause after the row lock.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the update fails.
pub async fn mark_used(
    db: &impl ConnectionTrait,
    link_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<bool, DbError> {
    let changed = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE user_login_links SET used_at = $2 WHERE id = $1 AND used_at IS NULL",
            vec![Value::from(link_id), Value::from(now)],
        ))
        .await?
        .rows_affected();
    Ok(changed == 1)
}

#[cfg(test)]
mod tests {
    use super::is_unique_violation;
    use sea_orm::{DbErr, RuntimeErr};

    #[test]
    fn only_driver_unique_violations_are_unique_violations() {
        assert!(!is_unique_violation(&DbErr::Custom("other".to_owned())));
        assert!(!is_unique_violation(&DbErr::Exec(RuntimeErr::Internal(
            "other".to_owned()
        ))));
    }
}
