//! Stored TOTP secrets, recovery codes and the budget of wrong codes.
//!
//! The server encrypts and decrypts; this module only moves the sealed bytes.
//! Every single-use rule is one conditional statement, so two requests that race
//! for the same step or code cannot both win.

// Rust guideline compliant 2026-07-21

use chrono::Duration;
use flakeradar_core::auth::{AuditOutcome, Caller};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{
    ConnectionTrait, DbBackend, Statement, TransactionSession as _, TransactionTrait, Value,
};

use crate::audit::{self, AuditRecord};
use crate::auth::hash_secret;
use crate::error::DbError;
use crate::link;
use crate::oauth;
use crate::sql::{get, one, rows};

/// Wrong authenticator codes one User may send within [`FAILED_CODES_HOURS`].
///
/// Six digits with a step of tolerance either side leave about a 1 in 333,000
/// chance per guess, so this caps a year of guessing near 2%.
pub const FAILED_CODES_MAX: i64 = 20;

/// How long a wrong code counts against the budget, in hours.
pub const FAILED_CODES_HOURS: i64 = 24;

/// One User's sealed TOTP secret.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredTotp {
    /// The User who owns the secret.
    pub user_id: i64,
    /// Which key sealed it.
    pub key_id: String,
    /// The nonce it was sealed with.
    pub nonce: Vec<u8>,
    /// The sealed secret and its tag.
    pub ciphertext: Vec<u8>,
    /// Whether the User proved their authenticator, which turns 2FA on.
    pub confirmed: bool,
}

impl std::fmt::Debug for StoredTotp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredTotp")
            .field("user_id", &self.user_id)
            .field("key_id", &self.key_id)
            .field("confirmed", &self.confirmed)
            .finish_non_exhaustive()
    }
}

/// What a User's proof of their authenticator confirms.
///
/// `keep_secret` is the cookie secret of the session that sent the code; every
/// other session of the User ends.
#[derive(Clone, Copy)]
pub struct Confirmation<'a> {
    /// The time step of the accepted code, which cannot be used again.
    pub step: i64,
    /// The hashes of the recovery codes to store.
    pub code_hashes: &'a [String],
    /// The cookie secret of the session that stays signed in.
    pub keep_secret: &'a str,
}

impl std::fmt::Debug for Confirmation<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Confirmation")
            .field("step", &self.step)
            .finish_non_exhaustive()
    }
}

/// Runs one statement and answers how many rows it changed.
async fn exec(db: &impl ConnectionTrait, sql: &str, values: Vec<Value>) -> Result<u64, DbError> {
    let statement = Statement::from_sql_and_values(DbBackend::Postgres, sql, values);
    Ok(db.execute_raw(statement).await?.rows_affected())
}

/// One stored row as its Rust shape.
fn stored(row: &sea_orm::QueryResult) -> Result<StoredTotp, DbError> {
    Ok(StoredTotp {
        user_id: get(row, "user_id")?,
        key_id: get(row, "key_id")?,
        nonce: get(row, "nonce")?,
        ciphertext: get(row, "ciphertext")?,
        confirmed: get(row, "confirmed")?,
    })
}

/// The columns [`stored`] reads.
const COLUMNS: &str = "user_id, key_id, nonce, ciphertext, confirmed_at IS NOT NULL AS confirmed";

/// Reads one User's secret, confirmed or pending.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn find(db: &impl ConnectionTrait, user_id: i64) -> Result<Option<StoredTotp>, DbError> {
    let sql = format!("SELECT {COLUMNS} FROM user_totp WHERE user_id = $1");
    match one(db, sql, vec![Value::from(user_id)]).await? {
        Some(row) => Ok(Some(stored(&row)?)),
        None => Ok(None),
    }
}

/// Every confirmed and pending secret, for re-encryption and health checks.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn all(db: &impl ConnectionTrait) -> Result<Vec<StoredTotp>, DbError> {
    let sql = format!("SELECT {COLUMNS} FROM user_totp ORDER BY user_id");
    let mut found = Vec::new();
    for row in rows(db, sql, Vec::new()).await? {
        found.push(stored(&row)?);
    }
    Ok(found)
}

/// Replaces one secret's sealing, when it is still sealed by `old_key_id`.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the update fails.
pub async fn reseal(
    db: &impl ConnectionTrait,
    sealed: &StoredTotp,
    old_key_id: &str,
) -> Result<(), DbError> {
    let _ = exec(
        db,
        "UPDATE user_totp SET key_id = $3, nonce = $4, ciphertext = $5 \
         WHERE user_id = $1 AND key_id = $2",
        vec![
            Value::from(sealed.user_id),
            Value::from(old_key_id.to_owned()),
            Value::from(sealed.key_id.clone()),
            Value::from(sealed.nonce.clone()),
            Value::from(sealed.ciphertext.clone()),
        ],
    )
    .await?;
    Ok(())
}

/// Stores a pending enrollment, replacing an earlier pending one.
///
/// Answers `false` when 2FA is already on, which the enrollment must not undo.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn start(
    db: &impl ConnectionTrait,
    sealed: &StoredTotp,
    now: DateTimeWithTimeZone,
) -> Result<bool, DbError> {
    let changed = exec(
        db,
        "INSERT INTO user_totp (user_id, key_id, nonce, ciphertext, created_at) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (user_id) DO UPDATE \
         SET key_id = EXCLUDED.key_id, nonce = EXCLUDED.nonce, \
             ciphertext = EXCLUDED.ciphertext, created_at = EXCLUDED.created_at \
         WHERE user_totp.confirmed_at IS NULL",
        vec![
            Value::from(sealed.user_id),
            Value::from(sealed.key_id.clone()),
            Value::from(sealed.nonce.clone()),
            Value::from(sealed.ciphertext.clone()),
            Value::from(now),
        ],
    )
    .await?;
    Ok(changed == 1)
}

/// Turns 2FA on for a pending enrollment and stores its recovery code hashes.
///
/// `sealed` must still be the stored ciphertext, so a code proved against one
/// secret cannot confirm a later one. Every session of the User ends except the
/// one `proof` keeps, and every MCP grant ends. The `totp.enable` entry commits
/// with the change. Answers `false` when the pending secret is gone or replaced.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn confirm(
    db: &(impl ConnectionTrait + TransactionTrait),
    sealed: &StoredTotp,
    proof: Confirmation<'_>,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<bool, DbError> {
    let transaction = db.begin().await?;
    // Lock the User first, as sign-in, password change and reset do, and end
    // grants before touching user_totp so every path locks in the same order.
    crate::login::lock_user(&transaction, sealed.user_id).await?;
    let ended = oauth::end_grants(&transaction, sealed.user_id, now).await?;
    let changed = exec(
        &transaction,
        "UPDATE user_totp SET confirmed_at = $3, last_step = $4 \
         WHERE user_id = $1 AND ciphertext = $2 AND confirmed_at IS NULL",
        vec![
            Value::from(sealed.user_id),
            Value::from(sealed.ciphertext.clone()),
            Value::from(now),
            Value::from(proof.step),
        ],
    )
    .await?;
    if changed != 1 {
        transaction.rollback().await?;
        return Ok(false);
    }
    let _ = exec(
        &transaction,
        "DELETE FROM recovery_codes WHERE user_id = $1",
        vec![Value::from(sealed.user_id)],
    )
    .await?;
    for hash in proof.code_hashes {
        let _ = exec(
            &transaction,
            "INSERT INTO recovery_codes (user_id, code_hash) VALUES ($1, $2)",
            vec![Value::from(sealed.user_id), Value::from(hash.clone())],
        )
        .await?;
    }
    let _ = exec(
        &transaction,
        "DELETE FROM sessions WHERE user_id = $1 AND secret_hash <> $2",
        vec![
            Value::from(sealed.user_id),
            Value::from(hash_secret(proof.keep_secret)),
        ],
    )
    .await?;
    let _ = link::cancel_unused(
        &transaction,
        sealed.user_id,
        actor,
        ip,
        now,
        Some("totp.enable"),
    )
    .await?;
    record(
        &transaction,
        "totp.enable",
        sealed.user_id,
        actor,
        ip,
        now,
        Some(serde_json::json!({ "mcp_grants_ended": ended })),
    )
    .await?;
    transaction.commit().await?;
    Ok(true)
}

/// Takes `step` as used for the currently stored secret.
///
/// `ciphertext` must be the secret the code was checked against, so a code for
/// a replaced secret cannot sign in.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the update fails.
pub async fn claim_step(
    db: &impl ConnectionTrait,
    user_id: i64,
    step: i64,
    ciphertext: &[u8],
) -> Result<bool, DbError> {
    let changed = exec(
        db,
        "UPDATE user_totp SET last_step = $2 \
         WHERE user_id = $1 AND ciphertext = $3 AND confirmed_at IS NOT NULL \
           AND (last_step IS NULL OR last_step < $2)",
        vec![
            Value::from(user_id),
            Value::from(step),
            Value::from(ciphertext.to_vec()),
        ],
    )
    .await?;
    Ok(changed == 1)
}

/// Spends one unused recovery code.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the update fails.
pub async fn claim_recovery_code(
    db: &impl ConnectionTrait,
    user_id: i64,
    code_hash: &str,
    now: DateTimeWithTimeZone,
) -> Result<bool, DbError> {
    let changed = exec(
        db,
        "UPDATE recovery_codes SET used_at = $3 \
         WHERE user_id = $1 AND code_hash = $2 AND used_at IS NULL",
        vec![
            Value::from(user_id),
            Value::from(code_hash.to_owned()),
            Value::from(now),
        ],
    )
    .await?;
    Ok(changed == 1)
}

/// The instant at or before which a wrong code no longer counts.
fn window_start(now: DateTimeWithTimeZone) -> DateTimeWithTimeZone {
    now - Duration::hours(FAILED_CODES_HOURS)
}

/// The wrong codes of a User that still count.
async fn failures(
    db: &impl ConnectionTrait,
    user_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<(i64, bool), DbError> {
    let sql = "SELECT count(*) AS total, coalesce(bool_or(reached_limit), FALSE) AS reached \
               FROM totp_failures WHERE user_id = $1 AND failed_at > $2"
        .to_owned();
    let values = vec![Value::from(user_id), Value::from(window_start(now))];
    match one(db, sql, values).await? {
        Some(row) => Ok((get(&row, "total")?, get(&row, "reached")?)),
        None => Ok((0, false)),
    }
}

/// Whether a User has used up their wrong codes, so none is checked for now.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn codes_blocked(
    db: &impl ConnectionTrait,
    user_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<bool, DbError> {
    Ok(failures(db, user_id, now).await?.0 >= FAILED_CODES_MAX)
}

/// Counts one wrong code, auditing `totp.blocked` when it uses up the budget.
///
/// Run it on a transaction that holds the User's row lock, so that racing
/// requests cannot overrun the budget. At most one entry is written per window.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn count_wrong_code(
    transaction: &impl ConnectionTrait,
    user_id: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    let _ = exec(
        transaction,
        "DELETE FROM totp_failures WHERE user_id = $1 AND failed_at <= $2",
        vec![Value::from(user_id), Value::from(window_start(now))],
    )
    .await?;
    let (before, reached) = failures(transaction, user_id, now).await?;
    let blocks = !reached && before + 1 >= FAILED_CODES_MAX;
    let _ = exec(
        transaction,
        "INSERT INTO totp_failures (user_id, failed_at, reached_limit) VALUES ($1, $2, $3)",
        vec![Value::from(user_id), Value::from(now), Value::from(blocks)],
    )
    .await?;
    if blocks {
        audit::record(
            transaction,
            AuditRecord {
                caller: actor,
                ip,
                action: "totp.blocked",
                repo: None,
                target: Some(&user_id.to_string()),
                outcome: AuditOutcome::Denied,
                detail: None,
                at: now,
            },
        )
        .await?;
    }
    Ok(())
}

/// Removes a User's secret and recovery codes on `db`, usually a transaction.
async fn remove(db: &impl ConnectionTrait, user_id: i64) -> Result<(), DbError> {
    for table in ["user_totp", "recovery_codes", "login_tickets"] {
        let sql = format!("DELETE FROM {table} WHERE user_id = $1");
        let _ = exec(db, &sql, vec![Value::from(user_id)]).await?;
    }
    Ok(())
}

/// Inserts one successful second-factor entry.
async fn record(
    db: &impl ConnectionTrait,
    action: &str,
    user_id: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
    detail: Option<serde_json::Value>,
) -> Result<(), DbError> {
    let mut detail = detail.unwrap_or_else(|| serde_json::json!({}));
    if let Some(user) = one(
        db,
        "SELECT username FROM users WHERE id = $1".to_owned(),
        vec![Value::from(user_id)],
    )
    .await?
    {
        let name = serde_json::json!(get::<String>(&user, "username")?);
        if let Some(fields) = detail.as_object_mut() {
            let _ = fields.insert("name".to_owned(), name);
        }
    }
    audit::record(
        db,
        AuditRecord {
            caller: actor,
            ip,
            action,
            repo: None,
            target: Some(&user_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(detail),
            at: now,
        },
    )
    .await
}

/// Turns a User's own 2FA off, auditing `totp.disable`.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn disable(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    let transaction = db.begin().await?;
    crate::login::lock_user(&transaction, user_id).await?;
    remove(&transaction, user_id).await?;
    let _ =
        link::cancel_unused(&transaction, user_id, actor, ip, now, Some("totp.disable")).await?;
    record(&transaction, "totp.disable", user_id, actor, ip, now, None).await?;
    transaction.commit().await?;
    Ok(())
}

/// Clears another User's 2FA and ends their sessions and MCP grants, auditing
/// `totp.disable`.
///
/// This is the admin and CLI reset for a lost authenticator.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn reset(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    let transaction = db.begin().await?;
    let ended = oauth::end_grants(&transaction, user_id, now).await?;
    remove(&transaction, user_id).await?;
    // Only this reset lifts a block early; turning 2FA off oneself does not.
    let _ = exec(
        &transaction,
        "DELETE FROM totp_failures WHERE user_id = $1",
        vec![Value::from(user_id)],
    )
    .await?;
    let _ = exec(
        &transaction,
        "DELETE FROM sessions WHERE user_id = $1",
        vec![Value::from(user_id)],
    )
    .await?;
    let _ = link::cancel_unused(&transaction, user_id, actor, ip, now, Some("totp.reset")).await?;
    record(
        &transaction,
        "totp.disable",
        user_id,
        actor,
        ip,
        now,
        Some(serde_json::json!({ "mcp_grants_ended": ended })),
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use flakeradar_core::auth::{AccessLevel, Caller};
    use flakeradar_test_support::{FIXTURE_INSTANT, TestDb};
    use sea_orm::{ConnectionTrait as _, Statement};

    use super::{Confirmation, record};
    use crate::auth::{NewUser, create_user};

    #[tokio::test]
    async fn a_non_object_detail_still_records_the_audit_entry() {
        let db = TestDb::new().await.expect("a test database");
        let now = FIXTURE_INSTANT.fixed_offset();
        let row = db
            .connection()
            .query_one_raw(Statement::from_string(
                sea_orm::DbBackend::Postgres,
                "INSERT INTO users \
                 (username, username_key, password_hash, access_level, all_repos, \
                  created_at, created_by_name) \
                 VALUES ('ada', 'ada', 'placeholder', 'read', true, now(), 'test') \
                 RETURNING id"
                    .to_owned(),
            ))
            .await
            .expect("the User inserts")
            .expect("one id row");
        let user_id: i64 = row.try_get("", "id").expect("an id");
        let detail = serde_json::json!(["not", "an", "object"]);
        record(
            db.connection(),
            "totp.disable",
            user_id,
            &Caller::cli(),
            None,
            now,
            Some(detail.clone()),
        )
        .await
        .expect("the Audit entry writes");
        let row = db
            .connection()
            .query_one_raw(Statement::from_string(
                sea_orm::DbBackend::Postgres,
                format!(
                    "SELECT detail FROM audit_events \
                      WHERE action = 'totp.disable' AND target = '{user_id}'"
                ),
            ))
            .await
            .expect("the Audit row reads")
            .expect("one row");
        let saved: serde_json::Value = row.try_get("", "detail").expect("detail");
        assert_eq!(saved, detail);
    }

    #[tokio::test]
    async fn a_non_object_audit_detail_keeps_its_shape_without_a_name() {
        let db = TestDb::new().await.expect("a test database");
        let actor = Caller::cli();
        let now = Utc::now().fixed_offset();
        let user = create_user(
            db.connection(),
            &NewUser {
                username: "totp-audit".to_owned(),
                password: "correct-horse-1!".to_owned(),
                access_level: AccessLevel::Read,
                all_repos: true,
                repos: Vec::new(),
                must_change_password: false,
                created_by: "test".to_owned(),
            },
            &actor,
            None,
            now,
        )
        .await
        .expect("the User is created");
        record(
            db.connection(),
            "totp.test",
            user.id,
            &actor,
            None,
            now,
            Some(serde_json::json!(["kept"])),
        )
        .await
        .expect("the audit entry writes");
        let row = db
            .connection()
            .query_one_raw(sea_orm::Statement::from_string(
                sea_orm::DbBackend::Postgres,
                "SELECT detail::text AS detail FROM audit_events WHERE action = 'totp.test' \
                 ORDER BY id DESC LIMIT 1"
                    .to_owned(),
            ))
            .await
            .expect("the audit row reads")
            .expect("the audit row exists");
        let detail: Option<String> = row.try_get("", "detail").expect("a detail");
        let detail: serde_json::Value =
            serde_json::from_str(detail.as_deref().expect("a detail")).expect("JSON detail");
        assert_eq!(detail, serde_json::json!(["kept"]));
    }

    #[test]
    fn a_confirmation_never_shows_the_session_secret_or_the_code_hashes() {
        let hashes = ["recovery-hash".to_owned()];
        let shown = format!(
            "{:?}",
            Confirmation {
                step: 7,
                code_hashes: &hashes,
                keep_secret: "session-secret",
            }
        );
        assert!(shown.contains("step: 7"), "{shown}");
        assert!(!shown.contains("session-secret"), "{shown}");
        assert!(!shown.contains("recovery-hash"), "{shown}");
    }
}
