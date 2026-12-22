//! MCP sign-in storage: registered clients, authorization requests, grants,
//! codes and tokens.
//!
//! Secrets arrive in the clear and are stored only as digests. Every operation
//! that spends or ends a grant's secret first locks the grant row, so two
//! requests that present one secret are answered one after the other.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv6Addr};

use chrono::{DateTime, Duration, Utc};
use flakeradar_core::auth::{AccessLevel, AuditOutcome, Caller, CallerKind, Scope};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{
    ConnectionTrait, DbBackend, QueryResult, Statement, TransactionSession as _, TransactionTrait,
    Value,
};
use serde_json::{Value as JsonValue, json};

use crate::audit::{self, AuditRecord};
use crate::auth::{hash_secret, random_secret};
use crate::error::DbError;
use crate::sql::{get, one, optional_timestamp, rows, timestamp};

/// How long an authorization request waits for the User's decision.
pub const REQUEST_MINUTES: i64 = 10;

/// How long an authorization code can be exchanged.
pub const CODE_SECONDS: i64 = 60;

/// How long an access token is accepted.
pub const ACCESS_SECONDS: i64 = 60 * 60;

/// How long a refresh token is accepted; each rotation starts it again.
pub const REFRESH_DAYS: i64 = 30;

/// How long a registration that no User approved is kept.
pub const UNUSED_CLIENT_HOURS: i64 = 24;

/// Registrations no User has approved that are kept at once; the oldest makes
/// room, so a flood cannot stop new clients from registering.
pub const UNUSED_CLIENTS_MAX: i64 = 1000;

/// Authorization requests one session may have waiting.
const REQUESTS_PER_SESSION: i64 = 20;

/// How long a new registration is safe from eviction.
pub const PROTECTED_CLIENT_MINUTES: i64 = 60;

/// How long a registration that was once approved outlives its last approval,
/// once no grant or request names it.
pub const IDLE_CLIENT_DAYS: i64 = 30;

/// How long after a rotation the previous refresh token is refused without
/// ending the grant.
const REUSE_GRACE_SECONDS: i64 = 10;

/// Rotations one grant may make in an hour. A client renews about once an hour.
const REFRESHES_PER_HOUR: i64 = 30;

/// Rotations one grant may make in a day, which bounds the spent tokens kept to
/// recognize a replay: each stays until it would have expired.
const REFRESHES_PER_DAY: i64 = 200;

/// The advisory lock namespace that keeps one refusal entry per minute.
const REFUSAL_LOCK_SPACE: i32 = 726_300_004;

/// The advisory lock that keeps [`UNUSED_CLIENTS_MAX`] under concurrency.
const REGISTRATION_LOCK_KEY: i64 = 726_300_003;

/// A client that registered itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    /// The identifier the server gave it.
    pub client_id: String,
    /// The name it gave itself.
    pub name: String,
    /// Its home page, when it named one.
    pub uri: Option<String>,
    /// The redirect URIs it may ask for.
    pub redirect_uris: Vec<String>,
}

/// An authorization request that was checked and waits for a decision.
#[derive(Debug, Clone, Copy)]
pub struct NewRequest<'a> {
    /// The session that may decide it.
    pub session_id: i64,
    /// That session's User.
    pub user_id: i64,
    /// The client asking.
    pub client_id: &'a str,
    /// Its display name.
    pub client_name: &'a str,
    /// Where the answer goes.
    pub redirect_uri: &'a str,
    /// The client's `state`, echoed back.
    pub state: Option<&'a str>,
    /// The PKCE S256 challenge.
    pub code_challenge: &'a str,
    /// The MCP endpoint the tokens will be for.
    pub resource: &'a str,
    /// Whether the client asked to write.
    pub write_requested: bool,
}

/// Who decides an authorization request, and how.
#[derive(Debug, Clone, Copy)]
pub struct Decision<'a> {
    /// The `request_id` the approval page was given.
    pub request_id: &'a str,
    /// The deciding session.
    pub session_id: i64,
    /// Its User.
    pub user_id: i64,
    /// Whether the User approved.
    pub approve: bool,
    /// Whether the User chose a read-only grant.
    pub read_only: bool,
    /// The client's address.
    pub ip: Option<&'a str>,
}

/// Where a decided request sends the browser.
#[derive(Clone)]
pub struct Decided {
    /// The request's redirect URI.
    pub redirect_uri: String,
    /// The request's `state`.
    pub state: Option<String>,
    /// The authorization code, when the User approved.
    pub code: Option<String>,
}

impl std::fmt::Debug for Decided {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decided").finish_non_exhaustive()
    }
}

/// A fresh access and refresh token.
#[derive(Clone)]
pub struct Issued {
    /// The access token.
    pub access_token: String,
    /// The refresh token.
    pub refresh_token: String,
    /// Whether the access token may only read.
    pub read_only: bool,
}

impl std::fmt::Debug for Issued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Issued").finish_non_exhaustive()
    }
}

/// Why a code or refresh token was not exchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The code or token is unknown, spent, expired or not this client's.
    Grant,
    /// The requested scope is more than the grant holds.
    Scope,
    /// The requested resource is not the grant's.
    Target,
    /// The grant refreshed too often; the seconds to wait.
    Throttled(u64),
}

/// What a client presents to exchange a code.
#[derive(Clone, Copy)]
pub struct CodeExchange<'a> {
    /// The code.
    pub code: &'a str,
    /// The client presenting it.
    pub client_id: &'a str,
    /// The redirect URI it was asked for with.
    pub redirect_uri: &'a str,
    /// The S256 challenge of the presented verifier.
    pub challenge: &'a str,
    /// The resource this server is now; a grant for another one is refused.
    pub resource: &'a str,
    /// The client's address.
    pub ip: Option<&'a str>,
}

impl std::fmt::Debug for CodeExchange<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeExchange").finish_non_exhaustive()
    }
}

/// What a client presents to rotate a refresh token.
#[derive(Clone, Copy)]
pub struct Refresh<'a> {
    /// The refresh token.
    pub token: &'a str,
    /// The client presenting it.
    pub client_id: &'a str,
    /// Whether the new access token should write; `None` keeps the grant's.
    pub write: Option<bool>,
    /// The resource this server is now; a grant for another one is refused.
    pub resource: &'a str,
    /// The client's address.
    pub ip: Option<&'a str>,
}

impl std::fmt::Debug for Refresh<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Refresh").finish_non_exhaustive()
    }
}

/// The User and grant behind a live access token, as they are now.
#[derive(Debug, Clone)]
pub struct Access {
    /// The User.
    pub user_id: i64,
    /// Their username.
    pub username: String,
    /// Their Access level.
    pub level: AccessLevel,
    /// Their Scope.
    pub scope: Scope,
    /// Whether they are disabled.
    pub disabled: bool,
    /// Whether they must change their password first.
    pub must_change_password: bool,
    /// The client's name.
    pub client_name: String,
    /// Whether the token may only read.
    pub read_only: bool,
}

/// One connected client of a User.
#[derive(Debug, Clone)]
pub struct Grant {
    /// The grant's id.
    pub id: i64,
    /// The client's name.
    pub client_name: String,
    /// Whether it may only read.
    pub read_only: bool,
    /// When it was approved.
    pub created_at: DateTime<Utc>,
    /// When its access token was last used.
    pub last_used_at: Option<DateTime<Utc>>,
}

/// The grant a locked row describes.
struct Locked {
    id: i64,
    user_id: i64,
    username: String,
    client_id: String,
    client_name: String,
    resource: String,
    read_only: bool,
    blocked: bool,
}

/// Runs one statement and answers how many rows it changed.
async fn exec(db: &impl ConnectionTrait, sql: &str, values: Vec<Value>) -> Result<u64, DbError> {
    let statement = Statement::from_sql_and_values(DbBackend::Postgres, sql, values);
    Ok(db.execute_raw(statement).await?.rows_affected())
}

/// The Caller a grant's Audit entries are recorded under.
fn client_caller(user_id: i64, username: &str, client_name: &str) -> Caller {
    let mut caller = Caller::user(user_id, username, AccessLevel::Read, Scope::all());
    caller.client_name = Some(client_name.to_owned());
    caller
}

/// One `mcp.*` entry.
struct Entry<'a> {
    caller: &'a Caller,
    ip: Option<&'a str>,
    action: &'a str,
    grant_id: Option<i64>,
    outcome: AuditOutcome,
    detail: JsonValue,
}

/// Records one `mcp.*` entry.
async fn record(
    db: &impl ConnectionTrait,
    entry: Entry<'_>,
    at: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    let target = entry.grant_id.map(|id| id.to_string());
    audit::record(
        db,
        AuditRecord {
            caller: entry.caller,
            ip: entry.ip,
            action: entry.action,
            repo: None,
            target: target.as_deref(),
            outcome: entry.outcome,
            detail: Some(entry.detail),
            at,
        },
    )
    .await
}

/// Evicts unused registrations until one more fits. Answers the seconds to wait
/// when too few may be evicted.
async fn make_room(
    db: &impl ConnectionTrait,
    now: DateTimeWithTimeZone,
) -> Result<Option<u64>, DbError> {
    let unused = count(
        db,
        "SELECT count(*) AS total FROM oauth_clients WHERE used_at IS NULL",
        Vec::new(),
    )
    .await?;
    let excess = unused - (UNUSED_CLIENTS_MAX - 1);
    if excess <= 0 {
        return Ok(None);
    }
    let protected = now - Duration::minutes(PROTECTED_CLIENT_MINUTES);
    let evicted = exec(
        db,
        "DELETE FROM oauth_clients WHERE id IN (SELECT c.id FROM oauth_clients c \
         WHERE c.used_at IS NULL AND c.created_at <= $1 AND NOT EXISTS \
               (SELECT 1 FROM oauth_requests r WHERE r.client_id = c.client_id AND r.expires_at > $2) \
         ORDER BY c.created_at, c.id LIMIT $3)",
        vec![
            Value::from(protected),
            Value::from(now),
            Value::from(excess),
        ],
    )
    .await?;
    if i64::try_from(evicted).is_ok_and(|evicted| evicted >= excess) {
        return Ok(None);
    }
    // The first registration to lose its protection, or else the first request
    // to expire.
    let oldest = one(
        db,
        "SELECT min(created_at) AS oldest FROM oauth_clients \
         WHERE used_at IS NULL AND created_at > $1"
            .to_owned(),
        vec![Value::from(protected)],
    )
    .await?;
    let oldest = match oldest {
        Some(row) => optional_timestamp(&row, "oldest")?,
        None => None,
    };
    Ok(Some(oldest.map_or_else(
        || seconds(Duration::minutes(REQUEST_MINUTES)),
        |oldest| seconds(oldest + Duration::minutes(PROTECTED_CLIENT_MINUTES) - now.to_utc()),
    )))
}

/// A wait as whole seconds, at least one.
fn seconds(wait: Duration) -> u64 {
    u64::try_from(wait.num_seconds()).unwrap_or_default().max(1)
}

/// The `total` a counting statement answers.
async fn count(db: &impl ConnectionTrait, sql: &str, values: Vec<Value>) -> Result<i64, DbError> {
    match one(db, sql.to_owned(), values).await? {
        Some(row) => get(&row, "total"),
        None => Ok(0),
    }
}

/// Stores a new registration.
///
/// At [`UNUSED_CLIENTS_MAX`] unused ones, the oldest makes room, unless it is
/// younger than [`PROTECTED_CLIENT_MINUTES`] or a User is deciding about it.
/// Answers the seconds to wait when none can make room.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn register_client(
    db: &(impl ConnectionTrait + TransactionTrait),
    client: &Client,
    now: DateTimeWithTimeZone,
) -> Result<Result<(), u64>, DbError> {
    let transaction = db.begin().await?;
    let _ = exec(
        &transaction,
        "SELECT pg_advisory_xact_lock($1)",
        vec![Value::from(REGISTRATION_LOCK_KEY)],
    )
    .await?;
    if let Some(wait) = make_room(&transaction, now).await? {
        transaction.rollback().await?;
        return Ok(Err(wait));
    }
    let _ = exec(
        &transaction,
        "INSERT INTO oauth_clients (client_id, client_name, client_uri, redirect_uris, created_at) \
         VALUES ($1, $2, $3, $4, $5)",
        vec![
            Value::from(client.client_id.clone()),
            Value::from(client.name.clone()),
            Value::from(client.uri.clone()),
            Value::Json(Some(Box::new(json!(client.redirect_uris)))),
            Value::from(now),
        ],
    )
    .await?;
    transaction.commit().await?;
    Ok(Ok(()))
}

/// Reads a registration that is approved or still young enough to be.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn find_client(
    db: &impl ConnectionTrait,
    client_id: &str,
    now: DateTimeWithTimeZone,
) -> Result<Option<Client>, DbError> {
    let Some(row) = one(
        db,
        "SELECT client_id, client_name, client_uri, redirect_uris FROM oauth_clients \
         WHERE client_id = $1 AND (used_at IS NOT NULL OR created_at > $2)"
            .to_owned(),
        vec![
            Value::from(client_id.to_owned()),
            Value::from(now - Duration::hours(UNUSED_CLIENT_HOURS)),
        ],
    )
    .await?
    else {
        return Ok(None);
    };
    let uris: JsonValue = get(&row, "redirect_uris")?;
    Ok(Some(Client {
        client_id: get(&row, "client_id")?,
        name: get(&row, "client_name")?,
        uri: get(&row, "client_uri")?,
        redirect_uris: serde_json::from_value(uris).map_err(|error| {
            DbError::UnusableStoredValue {
                column: "redirect_uris",
                what: "a list of strings",
                detail: error.to_string(),
            }
        })?,
    }))
}

/// Stores a checked authorization request and answers its `request_id`.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn store_request(
    db: &(impl ConnectionTrait + TransactionTrait),
    request: NewRequest<'_>,
    now: DateTimeWithTimeZone,
) -> Result<String, DbError> {
    let secret = random_secret();
    let transaction = db.begin().await?;
    let _ = exec(
        &transaction,
        "DELETE FROM oauth_requests WHERE id IN (SELECT id FROM oauth_requests \
         WHERE session_id = $1 ORDER BY id DESC OFFSET $2)",
        vec![
            Value::from(request.session_id),
            Value::from(REQUESTS_PER_SESSION - 1),
        ],
    )
    .await?;
    let _ = exec(
        &transaction,
        "INSERT INTO oauth_requests (secret_hash, session_id, user_id, client_id, client_name, \
         redirect_uri, state, code_challenge, resource, write_requested, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        vec![
            Value::from(hash_secret(&secret)),
            Value::from(request.session_id),
            Value::from(request.user_id),
            Value::from(request.client_id.to_owned()),
            Value::from(request.client_name.to_owned()),
            Value::from(request.redirect_uri.to_owned()),
            Value::from(request.state.map(str::to_owned)),
            Value::from(request.code_challenge.to_owned()),
            Value::from(request.resource.to_owned()),
            Value::from(request.write_requested),
            Value::from(now + Duration::minutes(REQUEST_MINUTES)),
        ],
    )
    .await?;
    transaction.commit().await?;
    Ok(secret)
}

/// Creates the grant and the code an approved `request` asks for, records
/// `mcp.approve` and answers the code.
async fn approve(
    db: &impl ConnectionTrait,
    request: &QueryResult,
    caller: &Caller,
    level: &str,
    decision: &Decision<'_>,
    now: DateTimeWithTimeZone,
) -> Result<String, DbError> {
    let client_id: String = get(request, "client_id")?;
    let client_name: String = get(request, "client_name")?;
    let redirect_uri: String = get(request, "redirect_uri")?;
    let writes: bool = get(request, "write_requested")?;
    let can_write = AccessLevel::from_wire(level).is_some_and(AccessLevel::can_write);
    let read_only = decision.read_only || !writes || !can_write;
    let resource: String = get(request, "resource")?;
    let grant = one(
        db,
        "INSERT INTO oauth_grants (user_id, client_id, client_name, resource, read_only, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id"
            .to_owned(),
        vec![
            Value::from(decision.user_id),
            Value::from(client_id.clone()),
            Value::from(client_name),
            Value::from(resource),
            Value::from(read_only),
            Value::from(now),
        ],
    )
    .await?
    .ok_or_else(|| {
        DbError::Database(sea_orm::DbErr::RecordNotFound(
            "the created grant answered no id".to_owned(),
        ))
    })?;
    let grant_id: i64 = get(&grant, "id")?;
    let code = random_secret();
    let challenge: String = get(request, "code_challenge")?;
    let _ = exec(
        db,
        "INSERT INTO oauth_codes (secret_hash, grant_id, redirect_uri, code_challenge, expires_at) \
         VALUES ($1, $2, $3, $4, $5)",
        vec![
            Value::from(hash_secret(&code)),
            Value::from(grant_id),
            Value::from(redirect_uri.clone()),
            Value::from(challenge),
            Value::from(now + Duration::seconds(CODE_SECONDS)),
        ],
    )
    .await?;
    let _ = exec(
        db,
        "UPDATE oauth_clients SET used_at = $2 WHERE client_id = $1",
        vec![Value::from(client_id.clone()), Value::from(now)],
    )
    .await?;
    record(
        db,
        Entry {
            caller,
            ip: decision.ip,
            action: "mcp.approve",
            grant_id: Some(grant_id),
            outcome: AuditOutcome::Ok,
            detail: json!({ "client_id": client_id, "read_only": read_only }),
        },
        now,
    )
    .await?;
    Ok(code)
}

/// Spends an authorization request, creating the grant and its code when the
/// User approved, and records `mcp.approve`.
///
/// Answers `None` when the request is unknown, spent, expired or another
/// session's, or when the User may no longer approve anything.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn decide(
    db: &(impl ConnectionTrait + TransactionTrait),
    decision: Decision<'_>,
    now: DateTimeWithTimeZone,
) -> Result<Option<Decided>, DbError> {
    let transaction = db.begin().await?;
    // The row lock orders this against a password change or a disable, whose
    // trigger then ends the grant made here.
    let user = one(
        &transaction,
        "SELECT username, access_level FROM users WHERE id = $1 AND disabled_at IS NULL \
         AND NOT must_change_password FOR SHARE"
            .to_owned(),
        vec![Value::from(decision.user_id)],
    )
    .await?;
    let session = one(
        &transaction,
        "SELECT 1 AS live FROM sessions WHERE id = $1 AND user_id = $2".to_owned(),
        vec![
            Value::from(decision.session_id),
            Value::from(decision.user_id),
        ],
    )
    .await?;
    let (Some(user), Some(_)) = (user, session) else {
        return Ok(None);
    };
    let Some(request) = one(
        &transaction,
        "DELETE FROM oauth_requests WHERE secret_hash = $1 AND session_id = $2 AND expires_at > $3 \
         RETURNING client_id, client_name, redirect_uri, state, code_challenge, resource, write_requested"
            .to_owned(),
        vec![
            Value::from(hash_secret(decision.request_id)),
            Value::from(decision.session_id),
            Value::from(now),
        ],
    )
    .await?
    else {
        return Ok(None);
    };
    let username: String = get(&user, "username")?;
    let level: String = get(&user, "access_level")?;
    let client_id: String = get(&request, "client_id")?;
    let client_name: String = get(&request, "client_name")?;
    let redirect_uri: String = get(&request, "redirect_uri")?;
    let state: Option<String> = get(&request, "state")?;
    let caller = client_caller(decision.user_id, &username, &client_name);
    if !decision.approve {
        record(
            &transaction,
            Entry {
                caller: &caller,
                ip: decision.ip,
                action: "mcp.approve",
                grant_id: None,
                outcome: AuditOutcome::Denied,
                detail: json!({ "client_id": client_id }),
            },
            now,
        )
        .await?;
        transaction.commit().await?;
        return Ok(Some(Decided {
            redirect_uri,
            state,
            code: None,
        }));
    }
    let code = approve(&transaction, &request, &caller, &level, &decision, now).await?;
    transaction.commit().await?;
    Ok(Some(Decided {
        redirect_uri,
        state,
        code: Some(code),
    }))
}

/// Locks the grant that owns the secret in `table`, which is `oauth_codes` or
/// `oauth_tokens`.
async fn lock_grant(
    db: &impl ConnectionTrait,
    table: &'static str,
    secret_hash: &str,
) -> Result<Option<Locked>, DbError> {
    let sql = format!(
        "SELECT g.id, g.user_id, g.client_id, g.client_name, g.resource, g.read_only, \
                u.username, (u.disabled_at IS NOT NULL OR u.must_change_password) AS blocked \
           FROM oauth_grants g JOIN users u ON u.id = g.user_id \
          WHERE g.id = (SELECT grant_id FROM {table} WHERE secret_hash = $1) \
            FOR UPDATE OF g"
    );
    let Some(row) = one(db, sql, vec![Value::from(secret_hash.to_owned())]).await? else {
        return Ok(None);
    };
    Ok(Some(Locked {
        id: get(&row, "id")?,
        user_id: get(&row, "user_id")?,
        username: get(&row, "username")?,
        client_id: get(&row, "client_id")?,
        client_name: get(&row, "client_name")?,
        resource: get(&row, "resource")?,
        read_only: get(&row, "read_only")?,
        blocked: get(&row, "blocked")?,
    }))
}

/// Deletes a grant with everything it issued and records `mcp.disconnect`.
async fn end_grant(
    db: &impl ConnectionTrait,
    grant: &Locked,
    ip: Option<&str>,
    outcome: AuditOutcome,
    reason: &str,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    let _ = exec(
        db,
        "DELETE FROM oauth_grants WHERE id = $1",
        vec![Value::from(grant.id)],
    )
    .await?;
    let caller = client_caller(grant.user_id, &grant.username, &grant.client_name);
    record(
        db,
        Entry {
            caller: &caller,
            ip,
            action: "mcp.disconnect",
            grant_id: Some(grant.id),
            outcome,
            detail: json!({ "reason": reason }),
        },
        now,
    )
    .await
}

/// Writes one access and one refresh token for `grant`.
async fn issue(
    db: &impl ConnectionTrait,
    grant: &Locked,
    read_only: bool,
    now: DateTimeWithTimeZone,
) -> Result<Issued, DbError> {
    let issued = Issued {
        access_token: random_secret(),
        refresh_token: random_secret(),
        read_only,
    };
    for (token, kind, read_only, expires) in [
        (
            &issued.access_token,
            "access",
            read_only,
            now + Duration::seconds(ACCESS_SECONDS),
        ),
        (
            &issued.refresh_token,
            "refresh",
            grant.read_only,
            now + Duration::days(REFRESH_DAYS),
        ),
    ] {
        let _ = exec(
            db,
            "INSERT INTO oauth_tokens (secret_hash, grant_id, kind, read_only, expires_at) \
             VALUES ($1, $2, $3, $4, $5)",
            vec![
                Value::from(hash_secret(token)),
                Value::from(grant.id),
                Value::from(kind.to_owned()),
                Value::from(read_only),
                Value::from(expires),
            ],
        )
        .await?;
    }
    Ok(issued)
}

/// Exchanges an authorization code, once, for tokens.
///
/// A second presentation of a code, or a first one with the wrong client,
/// redirect URI or verifier, ends the grant.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn exchange_code(
    db: &(impl ConnectionTrait + TransactionTrait),
    exchange: CodeExchange<'_>,
    now: DateTimeWithTimeZone,
) -> Result<Result<Issued, Refusal>, DbError> {
    let hash = hash_secret(exchange.code);
    let transaction = db.begin().await?;
    let Some(grant) = lock_grant(&transaction, "oauth_codes", &hash).await? else {
        return Ok(Err(Refusal::Grant));
    };
    let Some(code) = one(
        &transaction,
        "SELECT redirect_uri, code_challenge, expires_at, used_at FROM oauth_codes \
         WHERE secret_hash = $1"
            .to_owned(),
        vec![Value::from(hash.clone())],
    )
    .await?
    else {
        return Ok(Err(Refusal::Grant));
    };
    let fault = if optional_timestamp(&code, "used_at")?.is_some() {
        Some("code_reuse")
    } else if grant.client_id != exchange.client_id {
        Some("client_mismatch")
    } else if get::<String>(&code, "redirect_uri")? != exchange.redirect_uri {
        Some("redirect_mismatch")
    } else if get::<String>(&code, "code_challenge")? != exchange.challenge {
        Some("verifier_mismatch")
    } else if timestamp(&code, "expires_at")? <= now.to_utc() {
        Some("code_expired")
    } else if grant.blocked {
        Some("user_blocked")
    } else {
        None
    };
    if let Some(reason) = fault {
        end_grant(
            &transaction,
            &grant,
            exchange.ip,
            AuditOutcome::Denied,
            reason,
            now,
        )
        .await?;
        transaction.commit().await?;
        return Ok(Err(Refusal::Grant));
    }
    // The code is good: a wrong resource leaves it for a corrected request.
    if exchange.resource != grant.resource {
        return Ok(Err(Refusal::Target));
    }
    let _ = exec(
        &transaction,
        "UPDATE oauth_codes SET used_at = $2 WHERE secret_hash = $1",
        vec![Value::from(hash), Value::from(now)],
    )
    .await?;
    let issued = issue(&transaction, &grant, grant.read_only, now).await?;
    transaction.commit().await?;
    Ok(Ok(issued))
}

/// Whether no refresh token of the grant was rotated after this spent one.
async fn is_previous(
    db: &impl ConnectionTrait,
    grant_id: i64,
    secret_hash: &str,
) -> Result<bool, DbError> {
    let later = count(
        db,
        "SELECT count(*) AS total FROM oauth_tokens \
         WHERE grant_id = $1 AND kind = 'refresh' AND used_at IS NOT NULL \
           AND id > (SELECT id FROM oauth_tokens WHERE secret_hash = $2)",
        vec![Value::from(grant_id), Value::from(secret_hash.to_owned())],
    )
    .await?;
    Ok(later == 0)
}

/// The seconds a grant must wait before it may refresh again, if it must.
async fn refresh_wait(
    db: &impl ConnectionTrait,
    grant_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<Option<u64>, DbError> {
    for (limit, window) in [
        (REFRESHES_PER_HOUR, Duration::hours(1)),
        (REFRESHES_PER_DAY, Duration::days(1)),
    ] {
        let Some(row) = one(
            db,
            "SELECT used_at FROM oauth_tokens \
             WHERE grant_id = $1 AND kind = 'refresh' AND used_at > $2 \
             ORDER BY used_at DESC OFFSET $3 LIMIT 1"
                .to_owned(),
            vec![
                Value::from(grant_id),
                Value::from(now - window),
                Value::from(limit - 1),
            ],
        )
        .await?
        else {
            continue;
        };
        let used = timestamp(&row, "used_at")?;
        return Ok(Some(seconds(used + window - now.to_utc())));
    }
    Ok(None)
}

/// Spends a refresh token for a new pair of tokens.
///
/// A spent refresh token that comes back ends the grant.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn refresh(
    db: &(impl ConnectionTrait + TransactionTrait),
    refresh: Refresh<'_>,
    now: DateTimeWithTimeZone,
) -> Result<Result<Issued, Refusal>, DbError> {
    let hash = hash_secret(refresh.token);
    let transaction = db.begin().await?;
    let Some(grant) = lock_grant(&transaction, "oauth_tokens", &hash).await? else {
        return Ok(Err(Refusal::Grant));
    };
    let Some(token) = one(
        &transaction,
        "SELECT expires_at, used_at FROM oauth_tokens WHERE secret_hash = $1 AND kind = 'refresh'"
            .to_owned(),
        vec![Value::from(hash.clone())],
    )
    .await?
    else {
        return Ok(Err(Refusal::Grant));
    };
    // Another client's request neither spends the token nor ends the grant.
    if grant.client_id != refresh.client_id {
        return Ok(Err(Refusal::Grant));
    }
    if let Some(used) = optional_timestamp(&token, "used_at")? {
        // Two processes sharing a token refresh together. Shortly after its
        // rotation, the previous token is refused and nothing else happens.
        if now.to_utc() - used < Duration::seconds(REUSE_GRACE_SECONDS)
            && is_previous(&transaction, grant.id, &hash).await?
        {
            return Ok(Err(Refusal::Grant));
        }
        end_grant(
            &transaction,
            &grant,
            refresh.ip,
            AuditOutcome::Denied,
            "refresh_reuse",
            now,
        )
        .await?;
        transaction.commit().await?;
        return Ok(Err(Refusal::Grant));
    }
    if timestamp(&token, "expires_at")? <= now.to_utc() || grant.blocked {
        return Ok(Err(Refusal::Grant));
    }
    if refresh.resource != grant.resource {
        return Ok(Err(Refusal::Target));
    }
    if refresh.write == Some(true) && grant.read_only {
        return Ok(Err(Refusal::Scope));
    }
    if let Some(wait) = refresh_wait(&transaction, grant.id, now).await? {
        return Ok(Err(Refusal::Throttled(wait)));
    }
    let read_only = grant.read_only || refresh.write == Some(false);
    let _ = exec(
        &transaction,
        "UPDATE oauth_tokens SET used_at = $2 WHERE secret_hash = $1",
        vec![Value::from(hash), Value::from(now)],
    )
    .await?;
    let issued = issue(&transaction, &grant, read_only, now).await?;
    transaction.commit().await?;
    Ok(Ok(issued))
}

/// Revokes a token a client gives back.
///
/// A refresh token ends its grant; an access token ends alone. An unknown token
/// or another client's changes nothing.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn revoke(
    db: &(impl ConnectionTrait + TransactionTrait),
    token: &str,
    client_id: &str,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    let hash = hash_secret(token);
    let transaction = db.begin().await?;
    let Some(grant) = lock_grant(&transaction, "oauth_tokens", &hash).await? else {
        return Ok(());
    };
    if grant.client_id != client_id {
        return Ok(());
    }
    let access = exec(
        &transaction,
        "DELETE FROM oauth_tokens WHERE secret_hash = $1 AND kind = 'access'",
        vec![Value::from(hash)],
    )
    .await?;
    if access == 0 {
        end_grant(
            &transaction,
            &grant,
            ip,
            AuditOutcome::Ok,
            "revoked_by_client",
            now,
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(())
}

/// Reads what a live access token for `resource` stands for right now.
///
/// The grant's last use is moved at most once a minute.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn authenticate(
    db: &impl ConnectionTrait,
    token: &str,
    resource: &str,
    now: DateTimeWithTimeZone,
) -> Result<Option<Access>, DbError> {
    let Some(row) = one(
        db,
        "SELECT g.id AS grant_id, g.client_name, g.last_used_at, t.read_only, u.id AS user_id, \
                u.username, u.access_level, u.all_repos, u.disabled_at, u.must_change_password \
           FROM oauth_tokens t \
           JOIN oauth_grants g ON g.id = t.grant_id \
           JOIN users u ON u.id = g.user_id \
          WHERE t.secret_hash = $1 AND t.kind = 'access' AND t.expires_at > $2 AND g.resource = $3"
            .to_owned(),
        vec![
            Value::from(hash_secret(token)),
            Value::from(now),
            Value::from(resource.to_owned()),
        ],
    )
    .await?
    else {
        return Ok(None);
    };
    let access = access_of(db, &row).await?;
    let stale = optional_timestamp(&row, "last_used_at")?
        .is_none_or(|used| used <= now.to_utc() - Duration::minutes(1));
    if stale {
        let _ = exec(
            db,
            "UPDATE oauth_grants SET last_used_at = $2 WHERE id = $1",
            vec![Value::from(get::<i64>(&row, "grant_id")?), Value::from(now)],
        )
        .await?;
    }
    Ok(Some(access))
}

/// The [`Access`] one joined row describes, with the User's Repos.
async fn access_of(db: &impl ConnectionTrait, row: &QueryResult) -> Result<Access, DbError> {
    let user_id: i64 = get(row, "user_id")?;
    let level_text: String = get(row, "access_level")?;
    let level =
        AccessLevel::from_wire(&level_text).ok_or_else(|| DbError::UnusableStoredValue {
            column: "access_level",
            what: "one of read, write or admin",
            detail: format!("got '{level_text}'"),
        })?;
    let mut repos = Vec::new();
    for repo in rows(
        db,
        "SELECT repo_name FROM user_repos WHERE user_id = $1",
        vec![Value::from(user_id)],
    )
    .await?
    {
        repos.push(get::<String>(&repo, "repo_name")?);
    }
    let all_repos: bool = get(row, "all_repos")?;
    let scope = Scope::from_parts(all_repos || level.is_admin(), repos).map_err(|error| {
        DbError::UnusableStoredValue {
            column: "repo_name",
            what: "a Repo name",
            detail: error.to_string(),
        }
    })?;
    Ok(Access {
        user_id,
        username: get(row, "username")?,
        level,
        scope,
        disabled: optional_timestamp(row, "disabled_at")?.is_some(),
        must_change_password: get(row, "must_change_password")?,
        client_name: get(row, "client_name")?,
        read_only: get(row, "read_only")?,
    })
}

/// Lists a User's connected clients, newest first.
///
/// A grant whose tokens have all expired is not connected, nor is one whose code
/// was never exchanged.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn list_grants(
    db: &impl ConnectionTrait,
    user_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<Vec<Grant>, DbError> {
    let mut grants = Vec::new();
    for row in rows(
        db,
        "SELECT g.id, g.client_name, g.read_only, g.created_at, g.last_used_at \
           FROM oauth_grants g \
          WHERE g.user_id = $1 AND EXISTS (SELECT 1 FROM oauth_tokens t \
                WHERE t.grant_id = g.id AND t.used_at IS NULL AND t.expires_at > $2) \
          ORDER BY g.created_at DESC, g.id DESC",
        vec![Value::from(user_id), Value::from(now)],
    )
    .await?
    {
        grants.push(Grant {
            id: get(&row, "id")?,
            client_name: get(&row, "client_name")?,
            read_only: get(&row, "read_only")?,
            created_at: timestamp(&row, "created_at")?,
            last_used_at: optional_timestamp(&row, "last_used_at")?,
        });
    }
    Ok(grants)
}

/// Ends every grant of a User and answers how many were connections: those with
/// a token or a code that still worked.
///
/// Call it inside the transaction that changes or deletes the User, ahead of
/// that statement, so the Audit entry of the change can carry the number. It
/// locks the User's row, so no approval can add a grant in between.
pub(crate) async fn end_grants(
    db: &impl ConnectionTrait,
    user_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<u64, DbError> {
    let _ = exec(
        db,
        "SELECT 1 FROM users WHERE id = $1 FOR UPDATE",
        vec![Value::from(user_id)],
    )
    .await?;
    let connected = exec(
        db,
        "DELETE FROM oauth_grants g WHERE g.user_id = $1 AND (EXISTS (SELECT 1 FROM oauth_tokens t \
         WHERE t.grant_id = g.id AND t.used_at IS NULL AND t.expires_at > $2) \
         OR EXISTS (SELECT 1 FROM oauth_codes c \
         WHERE c.grant_id = g.id AND c.used_at IS NULL AND c.expires_at > $2))",
        vec![Value::from(user_id), Value::from(now)],
    )
    .await?;
    let _ = exec(
        db,
        "DELETE FROM oauth_grants WHERE user_id = $1",
        vec![Value::from(user_id)],
    )
    .await?;
    Ok(connected)
}

/// Ends one of the `actor` User's grants and records `mcp.disconnect`.
///
/// Answers `false` when the User has no grant with that id.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn disconnect(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    grant_id: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<bool, DbError> {
    let transaction = db.begin().await?;
    let Some(row) = one(
        &transaction,
        "DELETE FROM oauth_grants WHERE id = $1 AND user_id = $2 RETURNING client_name".to_owned(),
        vec![Value::from(grant_id), Value::from(user_id)],
    )
    .await?
    else {
        return Ok(false);
    };
    let mut caller = actor.clone();
    caller.client_name = Some(get(&row, "client_name")?);
    record(
        &transaction,
        Entry {
            caller: &caller,
            ip,
            action: "mcp.disconnect",
            grant_id: Some(grant_id),
            outcome: AuditOutcome::Ok,
            detail: json!({ "reason": "disconnected_by_user" }),
        },
        now,
    )
    .await?;
    transaction.commit().await?;
    Ok(true)
}

/// What one [`prune`] deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pruned {
    /// Expired authorization requests.
    pub requests: u64,
    /// Expired access and refresh tokens.
    pub tokens: u64,
    /// Grants with nothing left to use.
    pub grants: u64,
    /// Registrations nobody uses.
    pub clients: u64,
}

/// Deletes one batch of each kind of row nothing can use again.
///
/// Those are expired requests and tokens, dead grants, and registrations never
/// approved after [`UNUSED_CLIENT_HOURS`] or without a grant or request
/// [`IDLE_CLIENT_DAYS`] after the last approval.
///
/// A spent refresh token stays until it expires: until then its return means
/// somebody else holds it.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a delete fails.
pub async fn prune(
    db: &impl ConnectionTrait,
    now: DateTimeWithTimeZone,
    batch: u64,
) -> Result<Pruned, DbError> {
    let registered = now - Duration::hours(UNUSED_CLIENT_HOURS);
    let idle = now - Duration::days(IDLE_CLIENT_DAYS);
    let requests = delete_batch(
        db,
        "DELETE FROM oauth_requests WHERE id IN \
         (SELECT id FROM oauth_requests WHERE expires_at <= $1 LIMIT $2)",
        now,
        batch,
    )
    .await?;
    let tokens = delete_batch(
        db,
        "DELETE FROM oauth_tokens WHERE id IN \
         (SELECT id FROM oauth_tokens WHERE kind = 'refresh' AND expires_at <= $1 LIMIT $2)",
        now,
        batch,
    )
    .await?;
    // An access token stays while its client could still renew, so that one
    // coming back late is told apart from a token that was never issued.
    let tokens = tokens
        + delete_batch(
            db,
            "DELETE FROM oauth_tokens WHERE id IN \
             (SELECT id FROM oauth_tokens WHERE kind = 'access' AND expires_at <= $1 LIMIT $2)",
            now - Duration::days(REFRESH_DAYS),
            batch.saturating_sub(tokens),
        )
        .await?;
    let grants = delete_batch(
        db,
        "DELETE FROM oauth_grants WHERE id IN (SELECT g.id FROM oauth_grants g \
         WHERE NOT EXISTS (SELECT 1 FROM oauth_tokens t \
               WHERE t.grant_id = g.id AND t.expires_at > $1) \
           AND NOT EXISTS (SELECT 1 FROM oauth_codes c \
               WHERE c.grant_id = g.id AND c.used_at IS NULL AND c.expires_at > $1) LIMIT $2)",
        now,
        batch,
    )
    .await?;
    // Both kinds of unused registration share one batch, so a full count means
    // there may be more.
    let mut clients = delete_batch(
        db,
        "DELETE FROM oauth_clients WHERE id IN (SELECT c.id FROM oauth_clients c \
         WHERE c.used_at IS NULL AND c.created_at <= $1 \
           AND NOT EXISTS (SELECT 1 FROM oauth_requests r WHERE r.client_id = c.client_id) \
         LIMIT $2)",
        registered,
        batch,
    )
    .await?;
    clients += delete_batch(
        db,
        "DELETE FROM oauth_clients WHERE id IN (SELECT c.id FROM oauth_clients c \
         WHERE c.used_at <= $1 \
           AND NOT EXISTS (SELECT 1 FROM oauth_grants g WHERE g.client_id = c.client_id) \
           AND NOT EXISTS (SELECT 1 FROM oauth_requests r WHERE r.client_id = c.client_id) \
         LIMIT $2)",
        idle,
        batch.saturating_sub(clients),
    )
    .await?;
    Ok(Pruned {
        requests,
        tokens,
        grants,
        clients,
    })
}

/// Runs one delete bound to a cutoff and a row limit.
async fn delete_batch(
    db: &impl ConnectionTrait,
    sql: &str,
    cutoff: DateTimeWithTimeZone,
    batch: u64,
) -> Result<u64, DbError> {
    exec(db, sql, vec![Value::from(cutoff), Value::from(batch)]).await
}

/// Whether `token` is an access token that was issued and has run out.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn is_expired_access(
    db: &impl ConnectionTrait,
    token: &str,
    now: DateTimeWithTimeZone,
) -> Result<bool, DbError> {
    let found = count(
        db,
        "SELECT count(*) AS total FROM oauth_tokens \
         WHERE secret_hash = $1 AND kind = 'access' AND expires_at <= $2",
        vec![Value::from(hash_secret(token)), Value::from(now)],
    )
    .await?;
    Ok(found > 0)
}

/// The name a registration or a grant holds for `client_id`.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn client_name(
    db: &impl ConnectionTrait,
    client_id: &str,
) -> Result<Option<String>, DbError> {
    let row = one(
        db,
        "SELECT client_name FROM oauth_clients WHERE client_id = $1 \
         UNION ALL SELECT client_name FROM oauth_grants WHERE client_id = $1 LIMIT 1"
            .to_owned(),
        vec![Value::from(client_id.to_owned())],
    )
    .await?;
    row.map(|row| get(&row, "client_name")).transpose()
}

/// Records a refused request as `action`, outcome `denied`.
///
/// One entry covers a source and a reason for a minute, and counts in
/// `suppressed` the ones it stands for, so a flood cannot fill the log. A source
/// is an address, or the /64 of an IPv6 one. No part of the request is kept.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn record_refusal(
    db: &(impl ConnectionTrait + TransactionTrait),
    action: &str,
    reason: &str,
    client_name: Option<&str>,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    let source = source_of(ip);
    let transaction = db.begin().await?;
    let _ = exec(
        &transaction,
        "SELECT pg_advisory_xact_lock($1, hashtext($2))",
        vec![
            Value::from(REFUSAL_LOCK_SPACE),
            Value::from(format!("{action} {reason} {source}")),
        ],
    )
    .await?;
    let counted = exec(
        &transaction,
        "UPDATE audit_events SET detail = jsonb_set(detail, '{suppressed}', \
                to_jsonb((detail->>'suppressed')::bigint + 1)) \
         WHERE id = (SELECT id FROM audit_events \
              WHERE at > $1 AND action = $2 AND outcome = 'denied' AND caller_kind = 'anonymous' \
                AND detail->>'reason' = $3 AND detail->>'source' = $4 \
              ORDER BY at DESC, id DESC LIMIT 1)",
        vec![
            Value::from(now - Duration::minutes(1)),
            Value::from(action.to_owned()),
            Value::from(reason.to_owned()),
            Value::from(source.clone()),
        ],
    )
    .await?;
    if counted == 0 {
        let mut caller = nobody();
        caller.client_name = client_name.map(str::to_owned);
        audit::record(
            &transaction,
            AuditRecord {
                caller: &caller,
                ip,
                action,
                repo: None,
                target: None,
                outcome: AuditOutcome::Denied,
                detail: Some(json!({ "reason": reason, "source": source, "suppressed": 0 })),
                at: now,
            },
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(())
}

/// What refusals from `ip` are counted under. One host can walk its IPv6 /64.
fn source_of(ip: Option<&str>) -> String {
    let text = ip.unwrap_or_default();
    match text.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => {
            let [a, b, c, d, ..] = v6.segments();
            format!("{}/64", Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0))
        }
        _ => text.to_owned(),
    }
}

/// The Caller of a request that proved nothing.
fn nobody() -> Caller {
    Caller {
        kind: CallerKind::Anonymous,
        id: None,
        name: String::new(),
        access: AccessLevel::Read,
        scope: Scope::Repos(BTreeSet::new()),
        client_name: None,
        secret_id: None,
    }
}
