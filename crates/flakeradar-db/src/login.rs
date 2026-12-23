//! What signing in and managing one's own account read and write.
//!
//! Password hashes are made and checked by the server, which bounds how many run
//! at once; this module stores them. Each change commits with its Audit entry.

// Rust guideline compliant 2026-07-21

use chrono::{DateTime, Duration, Utc};
use flakeradar_core::auth::{AuditEventOut, AuditOutcome, Caller};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{
    ConnectionTrait, DbBackend, Statement, TransactionSession as _, TransactionTrait, Value,
};

use crate::audit::{self, AuditRecord};
use crate::auth::{
    AuthError, SESSION_IDLE_DAYS, SESSION_TOTAL_DAYS, create_session, hash_secret, random_secret,
};
use crate::error::DbError;
use crate::link;
use crate::oauth;
use crate::sql::{get, one, optional_timestamp, required_one, rows, timestamp};

/// How long a login ticket for the second step lives, in minutes.
pub const TICKET_MINUTES: i64 = 5;

/// How many codes one login ticket accepts before it is spent.
pub const TICKET_ATTEMPTS: i64 = 5;

/// What a password check needs to know about one User.
#[derive(Clone)]
pub struct Credentials {
    /// The User's id.
    pub user_id: i64,
    /// The username as stored.
    pub username: String,
    /// The Argon2id PHC string; `None` for a federated User.
    pub password_hash: Option<String>,
    /// Whether the User is disabled.
    pub disabled: bool,
    /// Whether the User must choose a new password.
    pub must_change_password: bool,
    /// Whether signing in needs a second step.
    pub totp_enabled: bool,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("user_id", &self.user_id)
            .field("username", &self.username)
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

/// A login ticket that has just spent one of its attempts.
#[derive(Debug, Clone)]
pub struct Ticket {
    /// The ticket row's id.
    pub id: i64,
    /// The User it is bound to.
    pub user_id: i64,
    /// The digest of the password hash the first step proved.
    pub password_digest: String,
}

/// One live session as its owner sees it.
#[derive(Debug, Clone)]
pub struct SessionRow {
    /// The session's id.
    pub id: i64,
    /// When it began.
    pub created_at: DateTime<Utc>,
    /// When it last made a request, to the minute.
    pub last_seen_at: DateTime<Utc>,
    /// The address it began from.
    pub ip: Option<String>,
    /// The browser it began with.
    pub user_agent: Option<String>,
}

/// What starting a password-only sign-in answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Started {
    /// A session was made; the value is its cookie secret.
    SignedIn(String),
    /// The password matched and confirmed 2FA is on; the value is the ticket
    /// for the second step.
    SecondStep(String),
    /// The User was disabled, deleted or given another password.
    Refused,
}

/// What checking a sign-in under the User's row lock answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verified {
    /// The sign-in is allowed; the value is the new session's cookie secret.
    SignedIn(String),
    /// The password matched but confirmed 2FA is on and no second factor was
    /// proved.
    SecondStep,
    /// The User was disabled, deleted or given another password.
    Refused,
}

/// The facts a new session is made from.
#[derive(Debug, Clone, Copy)]
pub struct SignIn<'a> {
    /// The User signing in.
    pub user_id: i64,
    /// The password hash the sign-in proved, which must still be current.
    pub password_hash: &'a str,
    /// The client's address.
    pub ip: Option<&'a str>,
    /// The client's `User-Agent`.
    pub user_agent: Option<&'a str>,
    /// The cookie secret the request already carried, whose session ends.
    pub previous_secret: Option<&'a str>,
}

/// Runs one statement and answers how many rows it changed.
async fn exec(db: &impl ConnectionTrait, sql: &str, values: Vec<Value>) -> Result<u64, DbError> {
    let statement = Statement::from_sql_and_values(DbBackend::Postgres, sql, values);
    Ok(db.execute_raw(statement).await?.rows_affected())
}

/// Locks a User's row until the transaction ends.
///
/// The second step takes this first, so its attempts run one at a time and lock
/// rows in the order a disable or password change does.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn lock_user(transaction: &impl ConnectionTrait, user_id: i64) -> Result<(), DbError> {
    let _ = one(
        transaction,
        "SELECT id FROM users WHERE id = $1 FOR UPDATE".to_owned(),
        vec![Value::from(user_id)],
    )
    .await?;
    Ok(())
}

/// Reads what a password check needs, by username key or id.
async fn credentials(
    db: &impl ConnectionTrait,
    condition: &str,
    value: Value,
) -> Result<Option<Credentials>, DbError> {
    let sql = format!(
        "SELECT u.id, u.username, u.password_hash, u.disabled_at, u.must_change_password, \
                EXISTS (SELECT 1 FROM user_totp t \
                        WHERE t.user_id = u.id AND t.confirmed_at IS NOT NULL) AS totp_enabled \
           FROM users u WHERE {condition}"
    );
    let Some(row) = one(db, sql, vec![value]).await? else {
        return Ok(None);
    };
    Ok(Some(Credentials {
        user_id: get(&row, "id")?,
        username: get(&row, "username")?,
        password_hash: get(&row, "password_hash")?,
        disabled: optional_timestamp(&row, "disabled_at")?.is_some(),
        must_change_password: get(&row, "must_change_password")?,
        totp_enabled: get(&row, "totp_enabled")?,
    }))
}

/// Reads a User's credentials by username key.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn by_username_key(
    db: &impl ConnectionTrait,
    key: &str,
) -> Result<Option<Credentials>, DbError> {
    credentials(db, "u.username_key = $1", Value::from(key.to_owned())).await
}

/// Reads a User's credentials by id.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn by_id(
    db: &impl ConnectionTrait,
    user_id: i64,
) -> Result<Option<Credentials>, DbError> {
    credentials(db, "u.id = $1", Value::from(user_id)).await
}

/// Whether no User exists yet, so the install still needs its first admin.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn setup_required(db: &impl ConnectionTrait) -> Result<bool, DbError> {
    let row = required_one(
        db,
        "SELECT NOT EXISTS (SELECT 1 FROM users) AS required".to_owned(),
        Vec::new(),
        "User existence",
    )
    .await?;
    get(&row, "required")
}

/// Starts a password-only sign-in, records `login` and stamps the User's last login.
///
/// Everything commits together. Answers [`Started::SecondStep`] with a fresh
/// login ticket when confirmed 2FA is on, and [`Started::Refused`] when the
/// User was disabled, deleted or given another password since the password was
/// checked.
///
/// # Errors
///
/// Returns the database error.
pub async fn sign_in(
    db: &(impl ConnectionTrait + TransactionTrait),
    facts: SignIn<'_>,
    actor: &Caller,
    now: DateTimeWithTimeZone,
) -> Result<Started, AuthError> {
    let transaction = db.begin().await?;
    let started = match sign_in_on(&transaction, facts, actor, now, false).await? {
        Verified::SignedIn(secret) => Started::SignedIn(secret),
        Verified::SecondStep => {
            let ticket = random_secret();
            create_ticket(
                &transaction,
                facts.user_id,
                &ticket,
                facts.password_hash,
                now,
            )
            .await?;
            Started::SecondStep(ticket)
        }
        Verified::Refused => Started::Refused,
    };
    if matches!(&started, Started::Refused) {
        transaction.rollback().await?;
    } else {
        transaction.commit().await?;
    }
    Ok(started)
}

/// [`sign_in`] inside a transaction the caller commits.
///
/// `second_factor` says the caller already proved a confirmed authenticator code
/// or recovery code, so confirmed 2FA does not stop the session.
///
/// # Errors
///
/// Returns the database error.
pub async fn sign_in_on(
    transaction: &(impl ConnectionTrait + TransactionTrait),
    facts: SignIn<'_>,
    actor: &Caller,
    now: DateTimeWithTimeZone,
    second_factor: bool,
) -> Result<Verified, AuthError> {
    // Take the row lock first, then read the User and confirmed 2FA state in a
    // fresh statement so a confirmation committed while this waited is seen.
    let locked = one(
        transaction,
        "SELECT id FROM users WHERE id = $1 FOR UPDATE".to_owned(),
        vec![Value::from(facts.user_id)],
    )
    .await?;
    if locked.is_none() {
        return Ok(Verified::Refused);
    }
    let current = one(
        transaction,
        "SELECT password_hash, disabled_at, \
                EXISTS (SELECT 1 FROM user_totp t \
                        WHERE t.user_id = users.id AND t.confirmed_at IS NOT NULL) AS totp_enabled \
           FROM users WHERE id = $1"
            .to_owned(),
        vec![Value::from(facts.user_id)],
    )
    .await?;
    let Some(row) = current else {
        return Ok(Verified::Refused);
    };
    if optional_timestamp(&row, "disabled_at")?.is_some() {
        return Ok(Verified::Refused);
    }
    if get::<Option<String>>(&row, "password_hash")?.as_deref() != Some(facts.password_hash) {
        return Ok(Verified::Refused);
    }
    if get::<bool>(&row, "totp_enabled")? && !second_factor {
        return Ok(Verified::SecondStep);
    }
    if let Some(previous) = facts.previous_secret {
        let _ = exec(
            transaction,
            "DELETE FROM sessions WHERE secret_hash = $1",
            vec![Value::from(hash_secret(previous))],
        )
        .await?;
    }
    let _ = exec(
        transaction,
        "DELETE FROM sessions WHERE user_id = $1 AND (created_at <= $2 OR last_seen_at <= $3)",
        vec![
            Value::from(facts.user_id),
            Value::from(now - Duration::days(SESSION_TOTAL_DAYS)),
            Value::from(now - Duration::days(SESSION_IDLE_DAYS)),
        ],
    )
    .await?;
    let (_session_id, secret) =
        create_session(transaction, facts.user_id, now, facts.ip, facts.user_agent).await?;
    let _ = exec(
        transaction,
        "UPDATE users SET last_login_at = $2 WHERE id = $1",
        vec![Value::from(facts.user_id), Value::from(now)],
    )
    .await?;
    audit::record(
        transaction,
        AuditRecord {
            caller: actor,
            ip: facts.ip,
            action: "login",
            repo: None,
            target: None,
            outcome: AuditOutcome::Ok,
            detail: Some(serde_json::json!({ "method": "password" })),
            at: now,
        },
    )
    .await?;
    Ok(Verified::SignedIn(secret))
}

/// Stores a login ticket for the second step and drops expired ones.
///
/// Only the hash of `secret` is stored.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn create_ticket(
    db: &impl ConnectionTrait,
    user_id: i64,
    secret: &str,
    password_hash: &str,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    let _ = exec(
        db,
        "DELETE FROM login_tickets WHERE expires_at <= $1",
        vec![Value::from(now)],
    )
    .await?;
    let _ = exec(
        db,
        "INSERT INTO login_tickets (user_id, secret_hash, password_digest, created_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5)",
        vec![
            Value::from(user_id),
            Value::from(hash_secret(secret)),
            Value::from(hash_secret(password_hash)),
            Value::from(now),
            Value::from(now + Duration::minutes(TICKET_MINUTES)),
        ],
    )
    .await?;
    Ok(())
}

/// Spends one attempt of a live ticket.
///
/// Answers `None` for a ticket that is unknown, expired, used or out of
/// attempts.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the update fails.
pub async fn attempt_ticket(
    db: &impl ConnectionTrait,
    secret: &str,
    now: DateTimeWithTimeZone,
) -> Result<Option<Ticket>, DbError> {
    let row = one(
        db,
        "UPDATE login_tickets SET attempts = attempts + 1 \
         WHERE secret_hash = $1 AND used_at IS NULL AND expires_at > $2 AND attempts < $3 \
         RETURNING id, user_id, password_digest"
            .to_owned(),
        vec![
            Value::from(hash_secret(secret)),
            Value::from(now),
            Value::from(TICKET_ATTEMPTS),
        ],
    )
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(Ticket {
        id: get(&row, "id")?,
        user_id: get(&row, "user_id")?,
        password_digest: get(&row, "password_digest")?,
    }))
}

/// Spends the ticket itself; only one caller ever gets `true`.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the update fails.
pub async fn consume_ticket(
    db: &impl ConnectionTrait,
    ticket_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<bool, DbError> {
    let changed = exec(
        db,
        "UPDATE login_tickets SET used_at = $2 WHERE id = $1 AND used_at IS NULL",
        vec![Value::from(ticket_id), Value::from(now)],
    )
    .await?;
    Ok(changed == 1)
}

/// Ends the session `secret` names and records `logout`.
///
/// Answers `false` when no session had that secret.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn sign_out(
    db: &(impl ConnectionTrait + TransactionTrait),
    secret: &str,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<bool, DbError> {
    let transaction = db.begin().await?;
    let row = one(
        &transaction,
        "DELETE FROM sessions s USING users u \
         WHERE s.secret_hash = $1 AND u.id = s.user_id RETURNING u.id, u.username"
            .to_owned(),
        vec![Value::from(hash_secret(secret))],
    )
    .await?;
    let Some(row) = row else {
        transaction.rollback().await?;
        return Ok(false);
    };
    let actor = Caller::user(
        get(&row, "id")?,
        get::<String>(&row, "username")?,
        flakeradar_core::auth::AccessLevel::Read,
        flakeradar_core::auth::Scope::all(),
    );
    audit::record(
        &transaction,
        AuditRecord {
            caller: &actor,
            ip,
            action: "logout",
            repo: None,
            target: None,
            outcome: AuditOutcome::Ok,
            detail: None,
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(true)
}

/// Stores a User's own new password and ends every other session.
///
/// `keep_secret` is the cookie of the session that stays. Records
/// `password.change`. Answers `false` when the password `old_hash` proved is no
/// longer current.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[expect(
    clippy::too_many_arguments,
    reason = "each is one fact of the change and its Audit entry"
)]
pub async fn change_password(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    old_hash: &str,
    new_hash: &str,
    keep_secret: &str,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<bool, DbError> {
    let transaction = db.begin().await?;
    let ended = oauth::end_grants(&transaction, user_id, now).await?;
    let changed = exec(
        &transaction,
        "UPDATE users SET password_hash = $3, must_change_password = FALSE \
         WHERE id = $1 AND password_hash = $2 AND disabled_at IS NULL",
        vec![
            Value::from(user_id),
            Value::from(old_hash.to_owned()),
            Value::from(new_hash.to_owned()),
        ],
    )
    .await?;
    if changed != 1 {
        transaction.rollback().await?;
        return Ok(false);
    }
    let _ = exec(
        &transaction,
        "DELETE FROM sessions WHERE user_id = $1 AND secret_hash <> $2",
        vec![Value::from(user_id), Value::from(hash_secret(keep_secret))],
    )
    .await?;
    let _ = exec(
        &transaction,
        "DELETE FROM login_tickets WHERE user_id = $1",
        vec![Value::from(user_id)],
    )
    .await?;
    let _ = link::cancel_unused(
        &transaction,
        user_id,
        actor,
        ip,
        now,
        Some("password.change"),
    )
    .await?;
    audit::record(
        &transaction,
        AuditRecord {
            caller: actor,
            ip,
            action: "password.change",
            repo: None,
            target: Some(&user_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(serde_json::json!({ "mcp_grants_ended": ended })),
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(true)
}

/// Lists a User's live sessions, newest first.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn list_sessions(
    db: &impl ConnectionTrait,
    user_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<Vec<SessionRow>, DbError> {
    let found = rows(
        db,
        "SELECT id, created_at, last_seen_at, ip, user_agent FROM sessions \
         WHERE user_id = $1 AND created_at > $2 AND last_seen_at > $3 \
         ORDER BY last_seen_at DESC, id DESC",
        vec![
            Value::from(user_id),
            Value::from(now - Duration::days(SESSION_TOTAL_DAYS)),
            Value::from(now - Duration::days(SESSION_IDLE_DAYS)),
        ],
    )
    .await?;
    let mut sessions = Vec::new();
    for row in found {
        sessions.push(SessionRow {
            id: get(&row, "id")?,
            created_at: timestamp(&row, "created_at")?,
            last_seen_at: timestamp(&row, "last_seen_at")?,
            ip: get(&row, "ip")?,
            user_agent: get(&row, "user_agent")?,
        });
    }
    Ok(sessions)
}

/// The id of the session whose cookie holds `secret`.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn session_id(db: &impl ConnectionTrait, secret: &str) -> Result<Option<i64>, DbError> {
    let row = one(
        db,
        "SELECT id FROM sessions WHERE secret_hash = $1".to_owned(),
        vec![Value::from(hash_secret(secret))],
    )
    .await?;
    row.map(|row| get(&row, "id")).transpose()
}

/// Ends one of a User's own sessions, recording `session.end`.
///
/// Answers `false` when the User has no such session.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn end_session(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    session_id: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<bool, DbError> {
    let transaction = db.begin().await?;
    let changed = exec(
        &transaction,
        "DELETE FROM sessions WHERE id = $1 AND user_id = $2",
        vec![Value::from(session_id), Value::from(user_id)],
    )
    .await?;
    if changed != 1 {
        transaction.rollback().await?;
        return Ok(false);
    }
    audit::record(
        &transaction,
        AuditRecord {
            caller: actor,
            ip,
            action: "session.end",
            repo: None,
            target: Some(&session_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: None,
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(true)
}

/// Lists a User's own login and MCP entries, newest first, with the total.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn activity(
    db: &impl ConnectionTrait,
    user_id: i64,
    limit: i64,
    offset: i64,
) -> Result<(Vec<AuditEventOut>, i64), DbError> {
    const MINE: &str = "caller_kind = 'user' AND caller_id = $1 AND action IN \
        ('login', 'login.second_factor_required', 'login.challenge_failed', 'logout', \
         'mcp.approve', 'mcp.disconnect')";
    let count = required_one(
        db,
        format!("SELECT count(*) AS total FROM audit_events WHERE {MINE}"),
        vec![Value::from(user_id)],
        "activity count",
    )
    .await?;
    let sql = format!(
        "SELECT id, at, caller_kind, caller_id, caller_name, client_name, secret_id, \
                action, repo, target, outcome, ip, detail \
           FROM audit_events WHERE {MINE} ORDER BY at DESC, id DESC LIMIT $2 OFFSET $3"
    );
    let mut items = Vec::new();
    for row in rows(
        db,
        sql,
        vec![
            Value::from(user_id),
            Value::from(limit),
            Value::from(offset),
        ],
    )
    .await?
    {
        items.push(audit::event_out(&row)?);
    }
    Ok((items, get(&count, "total")?))
}
