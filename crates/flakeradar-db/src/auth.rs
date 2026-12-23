//! Users, API tokens, sessions and password hashing.
//!
//! Passwords are hashed with Argon2id. Token and session secrets are random and
//! only their SHA-256 hash is stored. Every write here that the Audit log names
//! inserts its entry in the same transaction.

// Rust guideline compliant 2026-07-21

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{Error, PasswordHasher as _, PasswordVerifier as _};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, Utc};
use flakeradar_core::auth::{
    AccessLevel, ApiTokenCreatedOut, ApiTokenOut, ApiTokenSecretOut, AuditOutcome, Caller,
    PASSWORD_MAX_BYTES, PasswordError, Scope, TokenStatus, UserOut, validate_password,
};
use flakeradar_core::federated::{Groups, LoginMethod};
use rand::Rng as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{
    ConnectionTrait, DbBackend, Statement, TransactionSession as _, TransactionTrait, Value,
};
use serde_json::json;
use sha2::{Digest as _, Sha256};

use crate::audit::{self, AuditRecord};
use crate::error::DbError;
use crate::group_mapping::{self, MAPPING_LOCK_KEY};
use crate::link;
use crate::oauth;
use crate::sql::{get, groups_from_json, one, optional_timestamp, required_one, rows, timestamp};

/// How long a new API token lasts when the request names no expiry.
pub const DEFAULT_TOKEN_DAYS: i64 = 365;

/// The window before expiry in which a token reports `expiring`.
pub const EXPIRING_SOON_DAYS: i64 = 14;

/// The longest a session may sit idle, in days.
pub const SESSION_IDLE_DAYS: i64 = 7;

/// The longest a session may live in total, in days.
pub const SESSION_TOTAL_DAYS: i64 = 30;

/// The smallest rotation overlap and the largest, both in seconds.
pub const ROTATION_OVERLAP_MAX_SECONDS: i64 = 7 * 24 * 60 * 60;

/// The API token secret prefix.
pub const TOKEN_PREFIX: &str = "flkr_";

/// The default session cookie name over plain HTTP.
pub const SESSION_COOKIE: &str = "flakeradar_session";

/// The session cookie name with the `__Host-` prefix when Secure.
pub const SECURE_SESSION_COOKIE: &str = "__Host-flakeradar_session";

/// Why a User, token or session write failed.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// A statement failed.
    #[error(transparent)]
    Database(#[from] DbError),
    /// The password breaks the policy.
    #[error(transparent)]
    Password(#[from] PasswordError),
    /// A field breaks its rule.
    #[error("{0}")]
    Invalid(String),
    /// The request is missing a required field or combination.
    #[error("{0}")]
    BadRequest(String),
    /// The named User or token does not exist.
    #[error("{0}")]
    NotFound(String),
    /// The change conflicts with the current state, such as the last admin.
    #[error("{0}")]
    Conflict(String),
    /// The server could not hash or check a password: memory, entropy or a lost task.
    ///
    /// It says nothing about the password, so it is never a wrong one.
    #[error("password work failed: {0}")]
    Hashing(String),
}

impl From<sea_orm::DbErr> for AuthError {
    fn from(error: sea_orm::DbErr) -> Self {
        Self::Database(DbError::Database(error))
    }
}

/// The fields of a new User an admin or the CLI creates.
#[derive(Clone)]
pub struct NewUser {
    /// The username as typed.
    pub username: String,
    /// The initial password.
    pub password: String,
    /// What the User may do.
    pub access_level: AccessLevel,
    /// Whether the Scope covers every Repo.
    pub all_repos: bool,
    /// The Repo names in the Scope when not every Repo.
    pub repos: Vec<String>,
    /// Whether the User must choose a new password at first login.
    pub must_change_password: bool,
    /// Who created the User.
    pub created_by: String,
}

impl std::fmt::Debug for NewUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewUser")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("access_level", &self.access_level)
            .field("all_repos", &self.all_repos)
            .field("repos", &self.repos)
            .field("must_change_password", &self.must_change_password)
            .field("created_by", &self.created_by)
            .finish()
    }
}

/// The fields of a new federated User an admin creates without a password.
#[derive(Debug, Clone)]
pub struct NewFederatedUser {
    /// The username as typed.
    pub username: String,
    /// What the User may do.
    pub access_level: AccessLevel,
    /// Whether the Scope covers every Repo.
    pub all_repos: bool,
    /// The Repo names in the Scope when not every Repo.
    pub repos: Vec<String>,
    /// Who created the User.
    pub created_by: String,
}

/// The fields of a new API token an admin creates.
#[derive(Debug, Clone)]
pub struct NewToken {
    /// The token's name.
    pub name: String,
    /// What the token may do; never admin.
    pub access_level: AccessLevel,
    /// Whether the Scope covers every Repo.
    pub all_repos: bool,
    /// The Repo names in the Scope when not every Repo.
    pub repos: Vec<String>,
    /// When the token expires, or `None` when it never does.
    pub expires_at: Option<DateTime<Utc>>,
}

/// The fields an API token update may change.
#[derive(Debug, Clone, Default)]
pub struct TokenPatch {
    /// A new name.
    pub name: Option<String>,
    /// A new Access level.
    pub access_level: Option<AccessLevel>,
    /// A new all-Repos flag.
    pub all_repos: Option<bool>,
    /// A replacement Repo list.
    pub repos: Option<Vec<String>>,
    /// `None` leaves expiry unchanged; `Some(None)` never expires.
    pub expires_at: Option<Option<DateTime<Utc>>>,
}

/// The fields an admin User update may change.
#[derive(Debug, Clone, Default)]
pub struct UserPatch {
    /// A new Access level.
    pub access_level: Option<AccessLevel>,
    /// A new all-Repos flag.
    pub all_repos: Option<bool>,
    /// A replacement Repo list.
    pub repos: Option<Vec<String>>,
}

/// A session resolved from its cookie secret.
#[derive(Debug, Clone)]
pub struct ResolvedSession {
    /// The session row's id.
    pub session_id: i64,
    /// The signed-in User.
    pub user: UserOut,
    /// The Repos the User can see.
    pub scope: Scope,
    /// What the User may do.
    pub access: AccessLevel,
}

/// An API token resolved from its presented secret.
#[derive(Debug, Clone)]
pub struct ResolvedToken {
    /// The token's id.
    pub id: i64,
    /// The token's name.
    pub name: String,
    /// What the token may do.
    pub access: AccessLevel,
    /// The Repos the token can see.
    pub scope: Scope,
    /// The presented secret row's id.
    pub secret_id: i64,
}

/// Hashes `password` with Argon2id, returning the PHC string to store.
///
/// The salt is 16 bytes from the operating system's generator.
///
/// # Errors
///
/// Returns [`AuthError::Hashing`] when Argon2 cannot run or the system
/// generator supplies no salt. Nothing is hashed with a weaker salt.
pub fn hash_password(password: &str) -> Result<String, AuthError> {
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|error| AuthError::Hashing(error.to_string()))?;
    Ok(hash.to_string())
}

/// Whether `password` matches the stored Argon2id hash.
///
/// # Errors
///
/// Returns [`AuthError::Invalid`] when the stored hash is not a usable Argon2
/// hash, and [`AuthError::Hashing`] when the check itself could not run.
pub fn verify_password(password: &str, encoded: &str) -> Result<bool, AuthError> {
    let parsed = PasswordHash::new(encoded).map_err(|error| {
        AuthError::Invalid(format!("stored password hash is unreadable: {error}"))
    })?;
    match Argon2::default().verify_password(password.as_bytes(), &parsed) {
        Ok(()) => Ok(true),
        Err(Error::PasswordInvalid) => Ok(false),
        // What the stored hash asks for is wrong, not the server.
        Err(
            error @ (Error::Algorithm
            | Error::EncodingInvalid
            | Error::OutputSize
            | Error::ParamInvalid { .. }
            | Error::ParamsInvalid
            | Error::SaltInvalid
            | Error::Version),
        ) => Err(AuthError::Invalid(format!(
            "stored password hash is unusable: {error}"
        ))),
        // Out of memory and anything unforeseen: no verdict on the password.
        Err(error) => Err(AuthError::Hashing(error.to_string())),
    }
}

/// Hashes a password on a blocking thread so Argon2 never stalls the runtime.
async fn hash_password_off_thread(password: String) -> Result<String, AuthError> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|error| AuthError::Hashing(format!("hashing did not finish: {error}")))?
}

/// Verifies a password on a blocking thread so Argon2 never stalls the runtime.
async fn verify_password_off_thread(password: String, encoded: String) -> Result<bool, AuthError> {
    tokio::task::spawn_blocking(move || verify_password(&password, &encoded))
        .await
        .map_err(|error| AuthError::Hashing(format!("verification did not finish: {error}")))?
}

/// The lowercase hexadecimal SHA-256 digest of `secret`.
#[must_use]
pub fn hash_secret(secret: &str) -> String {
    let digest = Sha256::digest(secret.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// A fresh random secret of 32 bytes as unpadded base64url.
///
/// The bytes come from the operating system's generator ([`SysRng`]).
///
/// # Panics
///
/// Panics when the system generator fails, so no predictable secret is issued.
#[must_use]
pub fn random_secret() -> String {
    let mut bytes = [0_u8; 32];
    UnwrapErr(SysRng).fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// A fresh API token secret: `flkr_` plus 32 random bytes in base64url.
///
/// # Panics
///
/// Panics when the system generator fails, as [`random_secret`] does.
#[must_use]
pub fn generate_token_secret() -> String {
    format!("{TOKEN_PREFIX}{}", random_secret())
}

/// The hint stored for a token secret: its last four characters.
#[must_use]
pub fn token_hint(secret: &str) -> String {
    let mut chars: Vec<char> = secret.chars().collect();
    let start = chars.len().saturating_sub(4);
    chars.drain(..start);
    chars.into_iter().collect()
}

/// The lowercase username key a username is unique by.
#[must_use]
pub fn username_key(username: &str) -> String {
    username.trim().to_lowercase()
}

/// Validates and trims a username.
///
/// # Errors
///
/// Returns [`AuthError::Invalid`] when the name is empty, over 100 characters
/// or holds a control character.
pub fn validate_username(raw: &str) -> Result<String, AuthError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(AuthError::Invalid(
            "username must be 1-100 characters with no control characters".to_owned(),
        ));
    }
    Ok(name.to_owned())
}

/// Validates a token name and trims it.
fn validate_token_name(raw: &str) -> Result<String, AuthError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(AuthError::Invalid(
            "name must be 1-100 characters with no control characters".to_owned(),
        ));
    }
    Ok(name.to_owned())
}

/// Validates an API token's Access level.
fn validate_token_access(access: AccessLevel) -> Result<(), AuthError> {
    if access.is_admin() {
        return Err(AuthError::Invalid(
            "an API token's access_level must be read or write".to_owned(),
        ));
    }
    Ok(())
}

/// The normalized Scope a create or update describes.
fn scope_of(all_repos: bool, repos: &[String], force_all: bool) -> Result<Scope, AuthError> {
    Scope::from_parts(all_repos || force_all, repos.iter().cloned())
        .map_err(|error| AuthError::Invalid(error.to_string()))
}

/// Refuses a create or update request whose Scope fields contradict each other.
fn check_requested_scope(
    all_repos: bool,
    repos: &[String],
    force_all: bool,
) -> Result<(), AuthError> {
    if all_repos && !repos.is_empty() {
        return Err(AuthError::Invalid(
            "all_repos true and a non-empty repos list contradict each other; \
             send all_repos true with no repos, or all_repos false with repos"
                .to_owned(),
        ));
    }
    if force_all && !repos.is_empty() {
        return Err(AuthError::Invalid(
            "an admin User always has all Repos; send all_repos true with no repos".to_owned(),
        ));
    }
    Ok(())
}

/// The normalized Scope a create or update request asks for.
///
/// A named Repo list with `all_repos` false, or omitted, narrows the Scope.
/// `all_repos` true with a non-empty list is a contradiction and answers 422.
/// An admin User always covers every Repo, so a named list for an admin also
/// answers 422 instead of being ignored.
fn requested_scope(all_repos: bool, repos: &[String], force_all: bool) -> Result<Scope, AuthError> {
    check_requested_scope(all_repos, repos, force_all)?;
    scope_of(all_repos, repos, force_all)
}

/// Reads the Repo names one owner holds from `table`.
async fn owner_repos(
    db: &impl ConnectionTrait,
    table: &'static str,
    column: &'static str,
    owner_id: i64,
) -> Result<Vec<String>, AuthError> {
    let sql = format!("SELECT repo_name FROM {table} WHERE {column} = $1 ORDER BY repo_name");
    let mut repos = Vec::new();
    for row in rows(db, sql, vec![Value::from(owner_id)]).await? {
        repos.push(get::<String>(&row, "repo_name")?);
    }
    Ok(repos)
}

/// Turns the JSON array of Repo names in one resolving query into a list.
fn repos_from_json(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// Replaces the Repo rows one owner holds.
async fn replace_repos(
    db: &impl ConnectionTrait,
    table: &'static str,
    column: &'static str,
    owner_id: i64,
    repos: &[String],
) -> Result<(), AuthError> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!("DELETE FROM {table} WHERE {column} = $1"),
        vec![Value::from(owner_id)],
    ))
    .await?;
    for repo in repos {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!("INSERT INTO {table} ({column}, repo_name) VALUES ($1, $2)"),
            vec![Value::from(owner_id), Value::from(repo.clone())],
        ))
        .await?;
    }
    Ok(())
}

/// Builds a User response from its row and Repo list.
fn user_out(
    row: &sea_orm::QueryResult,
    repos: Vec<String>,
    now: DateTimeWithTimeZone,
) -> Result<UserOut, AuthError> {
    let access_text: String = get(row, "access_level")?;
    let access = AccessLevel::from_wire(&access_text).ok_or_else(|| {
        AuthError::Database(DbError::UnusableStoredValue {
            column: "access_level",
            what: "one of read, write or admin",
            detail: format!("got '{access_text}'"),
        })
    })?;
    let all_repos: bool = get(row, "all_repos")?;
    let password_hash: Option<String> = get(row, "password_hash")?;
    let stored_groups: Option<serde_json::Value> = get(row, "provider_groups")?;
    let link_expires_at: Option<DateTimeWithTimeZone> = get(row, "link_expires_at")?;
    Ok(UserOut {
        id: get(row, "id")?,
        username: get(row, "username")?,
        access_level: access,
        all_repos: all_repos || access.is_admin(),
        repos: if all_repos || access.is_admin() {
            Vec::new()
        } else {
            repos
        },
        must_change_password: get(row, "must_change_password")?,
        totp_enabled: get(row, "totp_enabled")?,
        // The server fills this in: it depends on the server's clock.
        second_factor_blocked: false,
        disabled_at: optional_timestamp(row, "disabled_at")?,
        created_at: timestamp(row, "created_at")?,
        created_by_name: get(row, "created_by_name")?,
        last_login_at: optional_timestamp(row, "last_login_at")?,
        login_method: if password_hash.is_some() {
            LoginMethod::Local
        } else {
            LoginMethod::Federated
        },
        last_provider_login_at: optional_timestamp(row, "last_provider_login_at")?,
        provider_groups: match groups_from_json(stored_groups).map_err(AuthError::Database)? {
            Groups::Known(groups) => Some(groups),
            Groups::Unknown => None,
        },
        link_expires_at: link_expires_at
            .filter(|at| *at > now)
            .map(|at| at.with_timezone(&Utc)),
    })
}

/// The User table columns one read selects.
const USER_COLUMNS: &str = "id, username, password_hash, must_change_password, \
    access_level, all_repos, disabled_at, created_at, created_by_name, last_login_at, \
    last_provider_login_at, \
    (SELECT i.groups FROM user_identities i WHERE i.user_id = users.id) AS provider_groups, \
    (SELECT l.expires_at FROM user_login_links l \
      WHERE l.user_id = users.id AND l.used_at IS NULL ORDER BY l.id DESC LIMIT 1) AS link_expires_at, \
    EXISTS (SELECT 1 FROM user_totp t WHERE t.user_id = users.id AND t.confirmed_at IS NOT NULL) AS totp_enabled";

/// Loads one User by id inside `db`.
async fn load_user(
    db: &impl ConnectionTrait,
    user_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<Option<UserOut>, AuthError> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE id = $1");
    let Some(row) = one(db, sql, vec![Value::from(user_id)]).await? else {
        return Ok(None);
    };
    let repos = owner_repos(db, "user_repos", "user_id", user_id).await?;
    Ok(Some(user_out(&row, repos, now)?))
}

/// Loads one User by username key inside `db`.
async fn load_user_by_key(
    db: &impl ConnectionTrait,
    key: &str,
    now: DateTimeWithTimeZone,
) -> Result<Option<UserOut>, AuthError> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE username_key = $1");
    let Some(row) = one(db, sql, vec![Value::from(key.to_owned())]).await? else {
        return Ok(None);
    };
    let user_id: i64 = get(&row, "id")?;
    let repos = owner_repos(db, "user_repos", "user_id", user_id).await?;
    Ok(Some(user_out(&row, repos, now)?))
}

/// Creates a User and audits `user.create` in the same transaction.
///
/// Hashes on the blocking pool with no bound of its own. A server, which must
/// bound it, hashes first and calls [`create_user_hashed`].
///
/// # Errors
///
/// Returns [`AuthError::Invalid`] for a bad name, password, level or Repo,
/// [`AuthError::Conflict`] for a duplicate username, and the database error.
pub async fn create_user(
    db: &(impl ConnectionTrait + TransactionTrait),
    new: &NewUser,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<UserOut, AuthError> {
    validate_username(&new.username)?;
    validate_password(&new.password)?;
    let password_hash = hash_password_off_thread(new.password.clone()).await?;
    create_user_hashed(db, new, password_hash, actor, ip, now).await
}

/// [`create_user`] with the hash of `new.password` already made.
///
/// # Errors
///
/// As [`create_user`].
pub async fn create_user_hashed(
    db: &(impl ConnectionTrait + TransactionTrait),
    new: &NewUser,
    password_hash: String,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<UserOut, AuthError> {
    let username = validate_username(&new.username)?;
    validate_password(&new.password)?;
    let key = username_key(&username);
    let access = new.access_level;
    let force_all = access.is_admin();
    let scope = requested_scope(new.all_repos, &new.repos, force_all)?;
    let repos = scope.repo_names();
    let all_repos = scope.is_all();
    let transaction = db.begin().await?;
    let exists = one(
        &transaction,
        "SELECT 1 AS found FROM users WHERE username_key = $1".to_owned(),
        vec![Value::from(key.clone())],
    )
    .await?;
    if exists.is_some() {
        transaction.rollback().await?;
        return Err(AuthError::Conflict(format!(
            "a User named '{username}' already exists"
        )));
    }
    let inserted = transaction
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO users \
             (username, username_key, password_hash, must_change_password, access_level, all_repos, created_at, created_by_name) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
            vec![
                Value::from(username.clone()),
                Value::from(key),
                Value::from(password_hash),
                Value::from(new.must_change_password),
                Value::from(access.as_str().to_owned()),
                Value::from(all_repos),
                Value::from(now),
                Value::from(new.created_by.clone()),
            ],
        ))
        .await?
        .ok_or_else(|| AuthError::Database(DbError::Database(sea_orm::DbErr::RecordNotFound(
            "the created User answered no id".to_owned(),
        ))))?;
    let user_id: i64 = get(&inserted, "id")?;
    for repo in &repos {
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO user_repos (user_id, repo_name) VALUES ($1, $2)",
                vec![Value::from(user_id), Value::from(repo.clone())],
            ))
            .await?;
    }
    audit::record(
        &transaction,
        AuditRecord {
            caller: actor,
            ip,
            action: "user.create",
            repo: None,
            target: Some(&user_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({
                "access_level": new.access_level.as_str(),
                "all_repos": all_repos,
                "repos": &repos,
                "name": username,
                "login_method": "local",
            })),
            at: now,
        },
    )
    .await?;
    let out = load_user(&transaction, user_id, now)
        .await?
        .ok_or_else(|| AuthError::NotFound("User not found".to_owned()))?;
    transaction.commit().await?;
    Ok(out)
}

/// Creates a password-less federated User waiting for its first link.
///
/// Audits `user.create` in the same transaction.
///
/// # Errors
///
/// Returns [`AuthError::Invalid`] for a bad name, level or Repo,
/// [`AuthError::Conflict`] for a duplicate username, and the database error.
pub async fn create_federated_user(
    db: &(impl ConnectionTrait + TransactionTrait),
    new: &NewFederatedUser,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<UserOut, AuthError> {
    let username = validate_username(&new.username)?;
    let key = username_key(&username);
    let requested = requested_scope(new.all_repos, &new.repos, new.access_level.is_admin())?;
    let transaction = db.begin().await?;
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_advisory_xact_lock_shared($1)",
            vec![Value::from(MAPPING_LOCK_KEY)],
        ))
        .await?;
    let rules = group_mapping::list_rules(&transaction).await?;
    let (access, scope) = if rules.is_empty() {
        (new.access_level, requested)
    } else {
        (AccessLevel::Read, requested_scope(false, &[], false)?)
    };
    let repos = scope.repo_names();
    let all_repos = scope.is_all();
    let exists = one(
        &transaction,
        "SELECT 1 AS found FROM users WHERE username_key = $1".to_owned(),
        vec![Value::from(key.clone())],
    )
    .await?;
    if exists.is_some() {
        transaction.rollback().await?;
        return Err(AuthError::Conflict(format!(
            "a User named '{username}' already exists"
        )));
    }
    let inserted = transaction
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO users \
             (username, username_key, password_hash, must_change_password, access_level, all_repos, created_at, created_by_name) \
             VALUES ($1, $2, NULL, FALSE, $3, $4, $5, $6) RETURNING id",
            vec![
                Value::from(username.clone()),
                Value::from(key),
                Value::from(access.as_str().to_owned()),
                Value::from(all_repos),
                Value::from(now),
                Value::from(new.created_by.clone()),
            ],
        ))
        .await?
        .ok_or_else(|| {
            AuthError::Database(DbError::Database(sea_orm::DbErr::RecordNotFound(
                "the created User answered no id".to_owned(),
            )))
        })?;
    let user_id: i64 = get(&inserted, "id")?;
    for repo in &repos {
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO user_repos (user_id, repo_name) VALUES ($1, $2)",
                vec![Value::from(user_id), Value::from(repo.clone())],
            ))
            .await?;
    }
    audit::record(
        &transaction,
        AuditRecord {
            caller: actor,
            ip,
            action: "user.create",
            repo: None,
            target: Some(&user_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({
                "access_level": access.as_str(),
                "all_repos": all_repos,
                "repos": &repos,
                "name": username,
                "login_method": "federated",
            })),
            at: now,
        },
    )
    .await?;
    let out = load_user(&transaction, user_id, now)
        .await?
        .ok_or_else(|| AuthError::NotFound("User not found".to_owned()))?;
    transaction.commit().await?;
    Ok(out)
}

/// What the Audit log says a User may do.
fn user_facts(access: AccessLevel, all_repos: bool, repos: &[String]) -> serde_json::Value {
    json!({ "access_level": access.as_str(), "all_repos": all_repos, "repos": repos })
}

/// The name, rights and expiry of a token, for the Audit log. Never a secret.
fn token_facts(token: &ApiTokenOut) -> serde_json::Value {
    json!({
        "name": token.name,
        "access_level": token.access_level.as_str(),
        "all_repos": token.all_repos,
        "repos": token.repos,
        "expires_at": token.expires_at,
    })
}

/// Lists Users with their total, ordered by id.
///
/// # Errors
///
/// Returns the database error.
pub async fn list_users(
    db: &impl ConnectionTrait,
    limit: i64,
    offset: i64,
    now: DateTimeWithTimeZone,
) -> Result<(Vec<UserOut>, i64), AuthError> {
    let total_row = required_one(
        db,
        "SELECT count(*) AS total FROM users".to_owned(),
        Vec::new(),
        "User count",
    )
    .await?;
    let total: i64 = get(&total_row, "total")?;
    let sql = format!("SELECT {USER_COLUMNS} FROM users ORDER BY id LIMIT $1 OFFSET $2");
    let mut users = Vec::new();
    for row in rows(db, sql, vec![Value::from(limit), Value::from(offset)]).await? {
        let user_id: i64 = get(&row, "id")?;
        let repos = owner_repos(db, "user_repos", "user_id", user_id).await?;
        users.push(user_out(&row, repos, now)?);
    }
    Ok((users, total))
}

/// Reads one User by id.
///
/// # Errors
///
/// Returns the database error.
pub async fn get_user(
    db: &impl ConnectionTrait,
    user_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<Option<UserOut>, AuthError> {
    load_user(db, user_id, now).await
}

/// Reads one User by username, ignoring case.
///
/// # Errors
///
/// Returns the database error.
pub async fn find_user_by_username(
    db: &impl ConnectionTrait,
    username: &str,
    now: DateTimeWithTimeZone,
) -> Result<Option<UserOut>, AuthError> {
    load_user_by_key(db, &username_key(username), now).await
}

/// Whether any active local admin exists (password set and not disabled).
///
/// # Errors
///
/// Returns [`AuthError::Database`] when the query fails.
pub async fn has_active_local_admin(db: &impl ConnectionTrait) -> Result<bool, AuthError> {
    let row = required_one(
        db,
        "SELECT EXISTS (SELECT 1 FROM users WHERE access_level = 'admin' \
                        AND disabled_at IS NULL AND password_hash IS NOT NULL) AS present"
            .to_owned(),
        Vec::new(),
        "active local admin check",
    )
    .await?;
    Ok(get(&row, "present")?)
}

/// Locks every active admin row in the transaction so concurrent admin
/// changes serialize and cannot remove the last active admin together.
pub(crate) async fn lock_active_admins(db: &impl ConnectionTrait) -> Result<Vec<i64>, AuthError> {
    let mut ids = Vec::new();
    for row in rows(
        db,
        "SELECT id FROM users WHERE access_level = 'admin' AND disabled_at IS NULL \
           AND password_hash IS NOT NULL ORDER BY id FOR UPDATE"
            .to_owned(),
        Vec::new(),
    )
    .await?
    {
        ids.push(get(&row, "id")?);
    }
    Ok(ids)
}

/// Whether the User signs in with a local password.
async fn is_local_user(db: &impl ConnectionTrait, user_id: i64) -> Result<bool, AuthError> {
    let row = one(
        db,
        "SELECT password_hash IS NOT NULL AS local FROM users WHERE id = $1".to_owned(),
        vec![Value::from(user_id)],
    )
    .await?
    .ok_or_else(|| AuthError::NotFound("User not found".to_owned()))?;
    Ok(get(&row, "local")?)
}

/// Refuses a change that would leave no active local admin.
fn guard_last_admin(active_admins: &[i64], target: &UserOut, local: bool) -> Result<(), AuthError> {
    if local
        && target.access_level.is_admin()
        && target.disabled_at.is_none()
        && !active_admins.iter().any(|id| *id != target.id)
    {
        return Err(AuthError::Conflict(
            "cannot remove, disable or demote the last active admin".to_owned(),
        ));
    }
    Ok(())
}

/// Updates a User's Access level, all-Repos flag or Repo list, auditing
/// `user.update` in the same transaction.
///
/// The change takes the shared mapping lock before any row lock, so it cannot
/// form a lock cycle with a login or a save.
///
/// # Errors
///
/// Returns [`AuthError::NotFound`], [`AuthError::Invalid`] or
/// [`AuthError::Conflict`] for the last active admin.
#[expect(
    clippy::too_many_lines,
    reason = "the lock order, checks and audit read best in one function"
)]
pub async fn update_user(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    patch: &UserPatch,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<UserOut, AuthError> {
    let transaction = db.begin().await?;
    let _ = transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_advisory_xact_lock_shared($1)",
            vec![Value::from(MAPPING_LOCK_KEY)],
        ))
        .await?;
    let rules = group_mapping::list_rules(&transaction).await?;
    let active_admins = lock_active_admins(&transaction).await?;
    let Some(current) = load_user(&transaction, user_id, now).await? else {
        transaction.rollback().await?;
        return Err(AuthError::NotFound("User not found".to_owned()));
    };
    let Some(locked_local) = one(
        &transaction,
        "SELECT password_hash IS NOT NULL AS local FROM users WHERE id = $1 FOR UPDATE".to_owned(),
        vec![Value::from(user_id)],
    )
    .await?
    else {
        transaction.rollback().await?;
        return Err(AuthError::NotFound("User not found".to_owned()));
    };
    let local: bool = get(&locked_local, "local")?;
    if !rules.is_empty() && !local {
        transaction.rollback().await?;
        return Err(AuthError::Conflict(
            "This User's access is set by the Group mapping".to_owned(),
        ));
    }
    let new_access = patch.access_level.unwrap_or(current.access_level);
    if !new_access.is_admin() {
        guard_last_admin(&active_admins, &current, local)?;
    }
    if current.access_level.is_admin()
        && !new_access.is_admin()
        && patch.all_repos.is_none()
        && patch.repos.is_none()
    {
        transaction.rollback().await?;
        return Err(AuthError::BadRequest(
            "Demoting an admin requires a Scope: send all_repos or repos with the new access_level"
                .to_owned(),
        ));
    }
    let new_all = match (patch.all_repos, patch.repos.as_ref()) {
        (Some(all), _) => all,
        (None, Some(_)) => false,
        (None, None) => current.all_repos,
    } || new_access.is_admin();
    let source_repos = match &patch.repos {
        Some(repos) => repos.clone(),
        None => current.repos.clone(),
    };
    check_requested_scope(
        patch.all_repos.unwrap_or(false),
        patch.repos.as_deref().unwrap_or_default(),
        new_access.is_admin(),
    )?;
    let scope = scope_of(new_all, &source_repos, new_access.is_admin())?;
    let scope_changed = current.access_level != new_access
        || current.all_repos != scope.is_all()
        || current.repos != scope.repo_names();
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE users SET access_level = $2, all_repos = $3 WHERE id = $1",
            vec![
                Value::from(user_id),
                Value::from(new_access.as_str().to_owned()),
                Value::from(scope.is_all()),
            ],
        ))
        .await?;
    if patch.all_repos.is_some() || patch.repos.is_some() || new_access.is_admin() {
        replace_repos(
            &transaction,
            "user_repos",
            "user_id",
            user_id,
            &scope.repo_names(),
        )
        .await?;
    }
    if scope_changed {
        let _ =
            link::cancel_unused(&transaction, user_id, actor, ip, now, Some("user.update")).await?;
    }
    audit::record(
        &transaction,
        AuditRecord {
            caller: actor,
            ip,
            action: "user.update",
            repo: None,
            target: Some(&user_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({
                "name": current.username,
                "old": user_facts(current.access_level, current.all_repos, &current.repos),
                "new": user_facts(new_access, scope.is_all(), &scope.repo_names()),
            })),
            at: now,
        },
    )
    .await?;
    let out = load_user(&transaction, user_id, now)
        .await?
        .ok_or_else(|| AuthError::NotFound("User not found".to_owned()))?;
    transaction.commit().await?;
    Ok(out)
}

/// Disables a User and ends their sessions, auditing `user.disable`.
///
/// # Errors
///
/// Returns [`AuthError::NotFound`] or [`AuthError::Conflict`] for the last
/// active admin.
pub async fn disable_user(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<UserOut, AuthError> {
    let transaction = db.begin().await?;
    let active_admins = lock_active_admins(&transaction).await?;
    let Some(current) = load_user(&transaction, user_id, now).await? else {
        transaction.rollback().await?;
        return Err(AuthError::NotFound("User not found".to_owned()));
    };
    if current.disabled_at.is_none() {
        let local = is_local_user(&transaction, user_id).await?;
        guard_last_admin(&active_admins, &current, local)?;
        let ended = oauth::end_grants(&transaction, user_id, now).await?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE users SET disabled_at = $2 WHERE id = $1",
                vec![Value::from(user_id), Value::from(now)],
            ))
            .await?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "DELETE FROM sessions WHERE user_id = $1",
                vec![Value::from(user_id)],
            ))
            .await?;
        let _ = link::cancel_unused(&transaction, user_id, actor, ip, now, Some("user.disable"))
            .await?;
        audit::record(
            &transaction,
            AuditRecord {
                caller: actor,
                ip,
                action: "user.disable",
                repo: None,
                target: Some(&user_id.to_string()),
                outcome: AuditOutcome::Ok,
                detail: Some(json!({ "name": current.username, "mcp_grants_ended": ended })),
                at: now,
            },
        )
        .await?;
    }
    let out = load_user(&transaction, user_id, now)
        .await?
        .ok_or_else(|| AuthError::NotFound("User not found".to_owned()))?;
    transaction.commit().await?;
    Ok(out)
}

/// Enables a disabled User, auditing `user.enable`.
///
/// # Errors
///
/// Returns [`AuthError::NotFound`].
pub async fn enable_user(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<UserOut, AuthError> {
    let transaction = db.begin().await?;
    let Some(current) = load_user(&transaction, user_id, now).await? else {
        transaction.rollback().await?;
        return Err(AuthError::NotFound("User not found".to_owned()));
    };
    if current.disabled_at.is_some() {
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE users SET disabled_at = NULL WHERE id = $1",
                vec![Value::from(user_id)],
            ))
            .await?;
        let _ =
            link::cancel_unused(&transaction, user_id, actor, ip, now, Some("user.enable")).await?;
        audit::record(
            &transaction,
            AuditRecord {
                caller: actor,
                ip,
                action: "user.enable",
                repo: None,
                target: Some(&user_id.to_string()),
                outcome: AuditOutcome::Ok,
                detail: Some(json!({ "name": current.username })),
                at: now,
            },
        )
        .await?;
    }
    let out = load_user(&transaction, user_id, now)
        .await?
        .ok_or_else(|| AuthError::NotFound("User not found".to_owned()))?;
    transaction.commit().await?;
    Ok(out)
}

/// Deletes a User and cascades their sessions and Repos, auditing `user.delete`.
///
/// # Errors
///
/// Returns [`AuthError::NotFound`] or [`AuthError::Conflict`] for the last
/// active admin.
pub async fn delete_user(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), AuthError> {
    let transaction = db.begin().await?;
    let active_admins = lock_active_admins(&transaction).await?;
    let Some(current) = load_user(&transaction, user_id, now).await? else {
        transaction.rollback().await?;
        return Err(AuthError::NotFound("User not found".to_owned()));
    };
    let local = is_local_user(&transaction, user_id).await?;
    guard_last_admin(&active_admins, &current, local)?;
    let ended = oauth::end_grants(&transaction, user_id, now).await?;
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM users WHERE id = $1",
            vec![Value::from(user_id)],
        ))
        .await?;
    audit::record(
        &transaction,
        AuditRecord {
            caller: actor,
            ip,
            action: "user.delete",
            repo: None,
            target: Some(&user_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({ "name": current.username, "mcp_grants_ended": ended })),
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// Removes the provider identity and 2FA data when a User becomes local.
async fn remove_federated_login_state(
    db: &impl ConnectionTrait,
    user_id: i64,
) -> Result<(), AuthError> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "DELETE FROM user_identities WHERE user_id = $1",
        vec![Value::from(user_id)],
    ))
    .await?;
    for table in [
        "user_totp",
        "recovery_codes",
        "totp_failures",
        "login_tickets",
    ] {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!("DELETE FROM {table} WHERE user_id = $1"),
            vec![Value::from(user_id)],
        ))
        .await?;
    }
    Ok(())
}

/// Sets a User's password, ends every session and audits `password.reset`.
///
/// `must_change_password` says whether the User must choose another password at
/// their next login.
///
/// # Errors
///
/// Returns [`AuthError::NotFound`], [`AuthError::Password`] or the database error.
pub async fn set_password(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    password: &str,
    must_change_password: bool,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), AuthError> {
    validate_password(password)?;
    let hash = hash_password_off_thread(password.to_owned()).await?;
    set_password_hash(db, user_id, hash, must_change_password, actor, ip, now).await
}

/// [`set_password`] with a hash already made; the caller checks the policy.
///
/// # Errors
///
/// Returns [`AuthError::NotFound`] or the database error.
pub async fn set_password_hash(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    hash: String,
    must_change_password: bool,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), AuthError> {
    let transaction = db.begin().await?;
    let Some(locked) = one(
        &transaction,
        "SELECT password_hash FROM users WHERE id = $1 FOR UPDATE".to_owned(),
        vec![Value::from(user_id)],
    )
    .await?
    else {
        transaction.rollback().await?;
        return Err(AuthError::NotFound("User not found".to_owned()));
    };
    let federated = get::<Option<String>>(&locked, "password_hash")?.is_none();
    let current = load_user(&transaction, user_id, now)
        .await?
        .ok_or_else(|| AuthError::NotFound("User not found".to_owned()))?;
    if federated {
        remove_federated_login_state(&transaction, user_id).await?;
    }
    let _ = link::cancel_unused(
        &transaction,
        user_id,
        actor,
        ip,
        now,
        Some("password.reset"),
    )
    .await?;
    let ended = oauth::end_grants(&transaction, user_id, now).await?;
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE users SET password_hash = $2, must_change_password = $3 WHERE id = $1",
            vec![
                Value::from(user_id),
                Value::from(hash),
                Value::from(must_change_password),
            ],
        ))
        .await?;
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM sessions WHERE user_id = $1",
            vec![Value::from(user_id)],
        ))
        .await?;
    if federated {
        audit::record(
            &transaction,
            AuditRecord {
                caller: actor,
                ip,
                action: "user.convert",
                repo: None,
                target: Some(&user_id.to_string()),
                outcome: AuditOutcome::Ok,
                detail: Some(
                    json!({ "name": current.username, "from": "federated", "to": "local" }),
                ),
                at: now,
            },
        )
        .await?;
    }
    audit::record(
        &transaction,
        AuditRecord {
            caller: actor,
            ip,
            action: "password.reset",
            repo: None,
            target: Some(&user_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({ "name": current.username, "mcp_grants_ended": ended })),
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// Marks a User's password as changed after they chose their own.
///
/// # Errors
///
/// Returns [`AuthError::Database`] when the update fails.
pub async fn mark_password_changed(
    db: &impl ConnectionTrait,
    user_id: i64,
    password: &str,
) -> Result<(), AuthError> {
    validate_password(password)?;
    let hash = hash_password_off_thread(password.to_owned()).await?;
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE users SET password_hash = $2, must_change_password = FALSE WHERE id = $1",
        vec![Value::from(user_id), Value::from(hash)],
    ))
    .await?;
    Ok(())
}

/// Verifies a username and password for a login attempt.
///
/// The answer is the User when both match and the User is not disabled.
///
/// # Errors
///
/// Returns [`AuthError::Database`] when a query fails, and
/// [`AuthError::Hashing`] when the password work could not run.
pub async fn verify_login(
    db: &impl ConnectionTrait,
    username: &str,
    password: &str,
    now: DateTimeWithTimeZone,
) -> Result<Option<UserOut>, AuthError> {
    let key = username_key(username);
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE username_key = $1");
    let Some(row) = one(db, sql, vec![Value::from(key)]).await? else {
        // Hash a dummy value at the same cost so an unknown username takes about
        // as long as a wrong password.
        let mut end = password.len().min(PASSWORD_MAX_BYTES);
        while !password.is_char_boundary(end) {
            end -= 1;
        }
        let bounded = password.get(..end).unwrap_or_default().to_owned();
        let _ = hash_password_off_thread(bounded).await?;
        return Ok(None);
    };
    let disabled = optional_timestamp(&row, "disabled_at")?.is_some();
    let hash: Option<String> = get(&row, "password_hash")?;
    let matches = match hash {
        Some(hash) => match verify_password_off_thread(password.to_owned(), hash).await {
            // An unusable stored hash opens nothing.
            Err(AuthError::Invalid(_)) => false,
            checked => checked?,
        },
        None => false,
    };
    if !matches || disabled {
        return Ok(None);
    }
    let user_id: i64 = get(&row, "id")?;
    let repos = owner_repos(db, "user_repos", "user_id", user_id).await?;
    Ok(Some(user_out(&row, repos, now)?))
}

/// The Scope of a User response.
fn user_scope(user: &UserOut) -> Result<Scope, AuthError> {
    scope_of(user.all_repos, &user.repos, user.access_level.is_admin())
}

/// Creates a session for `user_id`, returning its id and the raw cookie secret.
///
/// Only the secret's hash is stored.
///
/// # Errors
///
/// Returns [`AuthError::NotFound`] when the User does not exist or is disabled,
/// and the database error when a statement fails.
pub async fn create_session(
    db: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    now: DateTimeWithTimeZone,
    ip: Option<&str>,
    user_agent: Option<&str>,
) -> Result<(i64, String), AuthError> {
    let transaction = db.begin().await?;
    let Some(row) = one(
        &transaction,
        "SELECT disabled_at FROM users WHERE id = $1".to_owned(),
        vec![Value::from(user_id)],
    )
    .await?
    else {
        transaction.rollback().await?;
        return Err(AuthError::NotFound("User not found".to_owned()));
    };
    if optional_timestamp(&row, "disabled_at")?.is_some() {
        transaction.rollback().await?;
        return Err(AuthError::Invalid("User is disabled".to_owned()));
    }
    let secret = random_secret();
    let hash = hash_secret(&secret);
    let agent = user_agent.map(|text| text.chars().take(512).collect::<String>());
    let ip = ip.map(|text| text.chars().take(64).collect::<String>());
    let inserted = transaction
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO sessions (user_id, secret_hash, created_at, last_seen_at, ip, user_agent) \
             VALUES ($1, $2, $3, $3, $4, $5) RETURNING id",
            vec![
                Value::from(user_id),
                Value::from(hash),
                Value::from(now),
                ip.map_or(Value::String(None), Value::from),
                agent.map_or(Value::String(None), Value::from),
            ],
        ))
        .await?
        .ok_or_else(|| {
            AuthError::Database(DbError::Database(sea_orm::DbErr::RecordNotFound(
                "the created session answered no id".to_owned(),
            )))
        })?;
    let session_id: i64 = get(&inserted, "id")?;
    transaction.commit().await?;
    Ok((session_id, secret))
}

/// Resolves a session cookie secret to its User, when the session is live.
///
/// A session is live for at most 30 days total and 7 days idle, and never while
/// its User is disabled.
///
/// # Errors
///
/// Returns [`AuthError::Database`] when a query or lookup fails.
pub async fn resolve_session(
    db: &impl ConnectionTrait,
    secret: &str,
    now: DateTimeWithTimeZone,
    provider_login_max_age: Duration,
) -> Result<Option<ResolvedSession>, AuthError> {
    let hash = hash_secret(secret);
    let created_cutoff = now - Duration::days(SESSION_TOTAL_DAYS);
    let idle_cutoff = now - Duration::days(SESSION_IDLE_DAYS);
    let provider_cutoff = now - provider_login_max_age;
    let sql = format!(
        "SELECT s.id AS session_id, s.last_seen_at AS session_last_seen_at, {USER_COLUMNS_NEW}, \
                COALESCE((SELECT json_agg(repo_name ORDER BY repo_name) FROM user_repos \
                           WHERE user_id = u.id), '[]'::json) AS repos \
           FROM sessions s JOIN users u ON u.id = s.user_id \
          WHERE s.secret_hash = $1 AND s.created_at > $2 AND s.last_seen_at > $3 \
            AND s.user_id = u.id AND u.disabled_at IS NULL \
            AND (u.password_hash IS NOT NULL OR s.created_at > $4)"
    );
    let Some(row) = one(
        db,
        sql,
        vec![
            Value::from(hash),
            Value::from(created_cutoff),
            Value::from(idle_cutoff),
            Value::from(provider_cutoff),
        ],
    )
    .await?
    else {
        return Ok(None);
    };
    let session_id: i64 = get(&row, "session_id")?;
    let stored_repos: serde_json::Value = get(&row, "repos")?;
    let repos = repos_from_json(&stored_repos);
    let user = user_out(&row, repos, now)?;
    let last_seen: DateTimeWithTimeZone = get(&row, "session_last_seen_at")?;
    if last_seen <= now - Duration::minutes(1) {
        let _ = db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE sessions SET last_seen_at = $2 WHERE id = $1",
                vec![Value::from(session_id), Value::from(now)],
            ))
            .await;
    }
    let scope = user_scope(&user)?;
    let access = user.access_level;
    Ok(Some(ResolvedSession {
        session_id,
        user,
        scope,
        access,
    }))
}

/// The User columns with the `u.` alias for joins.
const USER_COLUMNS_NEW: &str = "u.id, u.username, u.password_hash, u.must_change_password, \
    u.access_level, u.all_repos, u.disabled_at, u.created_at, u.created_by_name, u.last_login_at, \
    u.last_provider_login_at, \
    (SELECT i.groups FROM user_identities i WHERE i.user_id = u.id) AS provider_groups, \
    (SELECT l.expires_at FROM user_login_links l \
      WHERE l.user_id = u.id AND l.used_at IS NULL ORDER BY l.id DESC LIMIT 1) AS link_expires_at, \
    EXISTS (SELECT 1 FROM user_totp t WHERE t.user_id = u.id AND t.confirmed_at IS NOT NULL) AS totp_enabled";

/// A token row's columns.
const TOKEN_COLUMNS: &str = "id, name, access_level, all_repos, created_at, \
    created_by_name, expires_at, revoked_at";

/// Builds one token's response from its row, Repos and secrets.
fn token_out(
    row: &sea_orm::QueryResult,
    repos: Vec<String>,
    secrets: Vec<ApiTokenSecretOut>,
    now: DateTimeWithTimeZone,
) -> Result<ApiTokenOut, AuthError> {
    let access_text: String = get(row, "access_level")?;
    let access = AccessLevel::from_wire(&access_text).ok_or_else(|| {
        AuthError::Database(DbError::UnusableStoredValue {
            column: "access_level",
            what: "one of read or write",
            detail: format!("got '{access_text}'"),
        })
    })?;
    let all_repos: bool = get(row, "all_repos")?;
    let expires_at: Option<DateTimeWithTimeZone> = get(row, "expires_at")?;
    let revoked_at: Option<DateTimeWithTimeZone> = get(row, "revoked_at")?;
    let status = if revoked_at.is_some() {
        TokenStatus::Revoked
    } else if expires_at.is_some_and(|at| at <= now) {
        TokenStatus::Expired
    } else if expires_at.is_some_and(|at| at <= now + Duration::days(EXPIRING_SOON_DAYS)) {
        TokenStatus::Expiring
    } else {
        TokenStatus::Active
    };
    Ok(ApiTokenOut {
        id: get(row, "id")?,
        name: get(row, "name")?,
        access_level: access,
        all_repos,
        repos: if all_repos { Vec::new() } else { repos },
        created_at: timestamp(row, "created_at")?,
        created_by: get(row, "created_by_name")?,
        expires_at: expires_at.map(|at| at.with_timezone(&Utc)),
        revoked_at: revoked_at.map(|at| at.with_timezone(&Utc)),
        status,
        secrets,
    })
}

/// The secret rows one token owns, newest first.
async fn token_secrets(
    db: &impl ConnectionTrait,
    token_id: i64,
) -> Result<Vec<ApiTokenSecretOut>, AuthError> {
    let sql = "SELECT id, hint, created_at, valid_until, last_used_at \
               FROM api_token_secrets WHERE token_id = $1 ORDER BY id DESC";
    let mut secrets = Vec::new();
    for row in rows(db, sql, vec![Value::from(token_id)]).await? {
        secrets.push(ApiTokenSecretOut {
            id: get(&row, "id")?,
            hint: get(&row, "hint")?,
            created_at: timestamp(&row, "created_at")?,
            valid_until: optional_timestamp(&row, "valid_until")?,
            last_used_at: optional_timestamp(&row, "last_used_at")?,
        });
    }
    Ok(secrets)
}

/// Loads one token by id, optionally locking its row for a write.
async fn load_token_with(
    db: &impl ConnectionTrait,
    token_id: i64,
    now: DateTimeWithTimeZone,
    lock: bool,
) -> Result<Option<ApiTokenOut>, AuthError> {
    let suffix = if lock { " FOR UPDATE" } else { "" };
    let sql = format!("SELECT {TOKEN_COLUMNS} FROM api_tokens WHERE id = $1{suffix}");
    let Some(row) = one(db, sql, vec![Value::from(token_id)]).await? else {
        return Ok(None);
    };
    let repos = owner_repos(db, "api_token_repos", "token_id", token_id).await?;
    let secrets = token_secrets(db, token_id).await?;
    Ok(Some(token_out(&row, repos, secrets, now)?))
}

/// Creates an API token and its first secret, auditing `token.create`.
///
/// # Errors
///
/// Returns [`AuthError::Invalid`] for a bad name, level or Repo, and the
/// database error when a statement fails.
pub async fn create_token(
    db: &(impl ConnectionTrait + TransactionTrait),
    new: &NewToken,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<ApiTokenCreatedOut, AuthError> {
    let name = validate_token_name(&new.name)?;
    validate_token_access(new.access_level)?;
    let scope = requested_scope(new.all_repos, &new.repos, false)?;
    let repos = scope.repo_names();
    let all_repos = scope.is_all();
    let secret = generate_token_secret();
    let hash = hash_secret(&secret);
    let hint = token_hint(&secret);
    let expires_at: Option<DateTimeWithTimeZone> = new.expires_at.map(|at| at.fixed_offset());
    let transaction = db.begin().await?;
    let inserted = transaction
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO api_tokens \
             (name, access_level, all_repos, created_at, created_by_name, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
            vec![
                Value::from(name),
                Value::from(new.access_level.as_str().to_owned()),
                Value::from(all_repos),
                Value::from(now),
                Value::from(actor.name.clone()),
                Value::ChronoDateTimeWithTimeZone(expires_at),
            ],
        ))
        .await?
        .ok_or_else(|| {
            AuthError::Database(DbError::Database(sea_orm::DbErr::RecordNotFound(
                "the created token answered no id".to_owned(),
            )))
        })?;
    let token_id: i64 = get(&inserted, "id")?;
    for repo in &repos {
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO api_token_repos (token_id, repo_name) VALUES ($1, $2)",
                vec![Value::from(token_id), Value::from(repo.clone())],
            ))
            .await?;
    }
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO api_token_secrets (token_id, secret_hash, hint, created_at) \
             VALUES ($1, $2, $3, $4)",
            vec![
                Value::from(token_id),
                Value::from(hash),
                Value::from(hint),
                Value::from(now),
            ],
        ))
        .await?;
    let token = load_token(&transaction, token_id, now)
        .await?
        .ok_or_else(|| AuthError::NotFound("Token not found".to_owned()))?;
    audit::record(
        &transaction,
        AuditRecord {
            caller: actor,
            ip,
            action: "token.create",
            repo: None,
            target: Some(&token_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(token_facts(&token)),
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(ApiTokenCreatedOut { token, secret })
}

/// Lists API tokens with their total, ordered by id.
///
/// # Errors
///
/// Returns the database error.
pub async fn list_tokens(
    db: &impl ConnectionTrait,
    limit: i64,
    offset: i64,
    now: DateTimeWithTimeZone,
) -> Result<(Vec<ApiTokenOut>, i64), AuthError> {
    let total_row = required_one(
        db,
        "SELECT count(*) AS total FROM api_tokens".to_owned(),
        Vec::new(),
        "API token count",
    )
    .await?;
    let total: i64 = get(&total_row, "total")?;
    let sql = format!("SELECT {TOKEN_COLUMNS} FROM api_tokens ORDER BY id LIMIT $1 OFFSET $2");
    let mut tokens = Vec::new();
    for row in rows(db, sql, vec![Value::from(limit), Value::from(offset)]).await? {
        let token_id: i64 = get(&row, "id")?;
        let repos = owner_repos(db, "api_token_repos", "token_id", token_id).await?;
        let secrets = token_secrets(db, token_id).await?;
        tokens.push(token_out(&row, repos, secrets, now)?);
    }
    Ok((tokens, total))
}

/// Reads one API token by id.
///
/// # Errors
///
/// Returns the database error.
pub async fn get_token(
    db: &impl ConnectionTrait,
    token_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<Option<ApiTokenOut>, AuthError> {
    load_token(db, token_id, now).await
}

/// Loads one token by id.
async fn load_token(
    db: &impl ConnectionTrait,
    token_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<Option<ApiTokenOut>, AuthError> {
    load_token_with(db, token_id, now, false).await
}

/// Loads one token by id, locking its row for the rest of the transaction.
async fn load_token_locked(
    db: &impl ConnectionTrait,
    token_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<Option<ApiTokenOut>, AuthError> {
    load_token_with(db, token_id, now, true).await
}

/// Updates an API token, auditing `token.update`.
///
/// # Errors
///
/// Returns [`AuthError::NotFound`], [`AuthError::Invalid`] or the database error.
pub async fn update_token(
    db: &(impl ConnectionTrait + TransactionTrait),
    token_id: i64,
    patch: &TokenPatch,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<ApiTokenOut, AuthError> {
    let transaction = db.begin().await?;
    let Some(current) = load_token_locked(&transaction, token_id, now).await? else {
        transaction.rollback().await?;
        return Err(AuthError::NotFound("Token not found".to_owned()));
    };
    let name = match &patch.name {
        Some(name) => validate_token_name(name)?,
        None => current.name.clone(),
    };
    let access = patch.access_level.unwrap_or(current.access_level);
    validate_token_access(access)?;
    let new_all = match (patch.all_repos, patch.repos.as_ref()) {
        (Some(all), _) => all,
        (None, Some(_)) => false,
        (None, None) => current.all_repos,
    };
    let source_repos = match &patch.repos {
        Some(repos) => repos.clone(),
        None => current.repos.clone(),
    };
    check_requested_scope(
        patch.all_repos.unwrap_or(false),
        patch.repos.as_deref().unwrap_or_default(),
        false,
    )?;
    let scope = scope_of(new_all, &source_repos, false)?;
    let expires_bind = match patch.expires_at {
        None => Value::String(None),
        Some(None) => Value::ChronoDateTimeWithTimeZone(None),
        Some(Some(at)) => Value::from(at.fixed_offset()),
    };
    let sql = if patch.expires_at.is_some() {
        "UPDATE api_tokens SET name = $2, access_level = $3, all_repos = $4, expires_at = $5 WHERE id = $1"
    } else {
        "UPDATE api_tokens SET name = $2, access_level = $3, all_repos = $4 WHERE id = $1"
    };
    let mut values = vec![
        Value::from(token_id),
        Value::from(name),
        Value::from(access.as_str().to_owned()),
        Value::from(scope.is_all()),
    ];
    if patch.expires_at.is_some() {
        values.push(expires_bind);
    }
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            values,
        ))
        .await?;
    if patch.all_repos.is_some() || patch.repos.is_some() {
        replace_repos(
            &transaction,
            "api_token_repos",
            "token_id",
            token_id,
            &scope.repo_names(),
        )
        .await?;
    }
    let out = load_token(&transaction, token_id, now)
        .await?
        .ok_or_else(|| AuthError::NotFound("Token not found".to_owned()))?;
    audit::record(
        &transaction,
        AuditRecord {
            caller: actor,
            ip,
            action: "token.update",
            repo: None,
            target: Some(&token_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({
                "name": out.name,
                "old": token_facts(&current),
                "new": token_facts(&out),
            })),
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(out)
}

/// Rotates an API token: adds a new secret and gives the current one an end
/// time `overlap_seconds` from `now`, auditing `token.rotate`.
///
/// # Errors
///
/// Returns [`AuthError::NotFound`], [`AuthError::Invalid`] for an overlap out of
/// range, or [`AuthError::Conflict`] for a revoked token.
pub async fn rotate_token(
    db: &(impl ConnectionTrait + TransactionTrait),
    token_id: i64,
    overlap_seconds: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<ApiTokenCreatedOut, AuthError> {
    if !(0..=ROTATION_OVERLAP_MAX_SECONDS).contains(&overlap_seconds) {
        return Err(AuthError::Invalid(format!(
            "overlap_seconds must be between 0 and {ROTATION_OVERLAP_MAX_SECONDS}"
        )));
    }
    let transaction = db.begin().await?;
    let Some(current) = load_token_locked(&transaction, token_id, now).await? else {
        transaction.rollback().await?;
        return Err(AuthError::NotFound("Token not found".to_owned()));
    };
    if current.revoked_at.is_some() {
        transaction.rollback().await?;
        return Err(AuthError::Conflict(
            "a revoked token cannot be rotated".to_owned(),
        ));
    }
    let secret = generate_token_secret();
    let hash = hash_secret(&secret);
    let hint = token_hint(&secret);
    let until = now + Duration::seconds(overlap_seconds);
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE api_token_secrets SET valid_until = LEAST(valid_until, $2) \
             WHERE token_id = $1 AND (valid_until IS NULL OR valid_until > $2)",
            vec![Value::from(token_id), Value::from(until)],
        ))
        .await?;
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO api_token_secrets (token_id, secret_hash, hint, created_at) \
             VALUES ($1, $2, $3, $4)",
            vec![
                Value::from(token_id),
                Value::from(hash),
                Value::from(hint),
                Value::from(now),
            ],
        ))
        .await?;
    audit::record(
        &transaction,
        AuditRecord {
            caller: actor,
            ip,
            action: "token.rotate",
            repo: None,
            target: Some(&token_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({ "name": current.name, "overlap_seconds": overlap_seconds })),
            at: now,
        },
    )
    .await?;
    let token = load_token(&transaction, token_id, now)
        .await?
        .ok_or_else(|| AuthError::NotFound("Token not found".to_owned()))?;
    transaction.commit().await?;
    Ok(ApiTokenCreatedOut { token, secret })
}

/// Revokes an API token permanently, auditing `token.revoke`.
///
/// # Errors
///
/// Returns [`AuthError::NotFound`] when the token does not exist.
pub async fn revoke_token(
    db: &(impl ConnectionTrait + TransactionTrait),
    token_id: i64,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), AuthError> {
    let transaction = db.begin().await?;
    let Some(current) = load_token_locked(&transaction, token_id, now).await? else {
        transaction.rollback().await?;
        return Err(AuthError::NotFound("Token not found".to_owned()));
    };
    if current.revoked_at.is_none() {
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE api_tokens SET revoked_at = $2 WHERE id = $1",
                vec![Value::from(token_id), Value::from(now)],
            ))
            .await?;
        audit::record(
            &transaction,
            AuditRecord {
                caller: actor,
                ip,
                action: "token.revoke",
                repo: None,
                target: Some(&token_id.to_string()),
                outcome: AuditOutcome::Ok,
                detail: Some(json!({ "name": current.name })),
                at: now,
            },
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(())
}

/// Resolves an API token secret to its token, when the token and secret are
/// live at `now`.
///
/// # Errors
///
/// Returns [`AuthError::Database`] when a query fails.
pub async fn resolve_token(
    db: &impl ConnectionTrait,
    secret: &str,
    now: DateTimeWithTimeZone,
) -> Result<Option<ResolvedToken>, AuthError> {
    let hash = hash_secret(secret);
    let sql = "SELECT t.id AS token_id, t.name AS token_name, t.access_level, \
                      t.all_repos, s.id AS secret_id, s.last_used_at, \
                      COALESCE((SELECT json_agg(repo_name ORDER BY repo_name) \
                                  FROM api_token_repos WHERE token_id = t.id), '[]'::json) AS repos \
                 FROM api_token_secrets s JOIN api_tokens t ON t.id = s.token_id \
                WHERE s.secret_hash = $1 \
                  AND t.revoked_at IS NULL \
                  AND (t.expires_at IS NULL OR t.expires_at > $2) \
                  AND (s.valid_until IS NULL OR s.valid_until > $2)";
    let Some(row) = one(
        db,
        sql.to_owned(),
        vec![Value::from(hash), Value::from(now)],
    )
    .await?
    else {
        return Ok(None);
    };
    let token_id: i64 = get(&row, "token_id")?;
    let secret_id: i64 = get(&row, "secret_id")?;
    let access_text: String = get(&row, "access_level")?;
    let access = AccessLevel::from_wire(&access_text).ok_or_else(|| {
        AuthError::Database(DbError::UnusableStoredValue {
            column: "access_level",
            what: "one of read or write",
            detail: format!("got '{access_text}'"),
        })
    })?;
    let all_repos: bool = get(&row, "all_repos")?;
    let stored_repos: serde_json::Value = get(&row, "repos")?;
    let repos = repos_from_json(&stored_repos);
    let scope = scope_of(all_repos, &repos, false)?;
    let last_used: Option<DateTimeWithTimeZone> = get(&row, "last_used_at")?;
    if last_used.is_none_or(|at| at <= now - Duration::minutes(1)) {
        let _ = db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE api_token_secrets SET last_used_at = $2 WHERE id = $1",
                vec![Value::from(secret_id), Value::from(now)],
            ))
            .await;
    }
    Ok(Some(ResolvedToken {
        id: token_id,
        name: get(&row, "token_name")?,
        access,
        scope,
        secret_id,
    }))
}

/// The token a secret belongs to, whether or not it is still accepted.
///
/// Answers the token's id, its name and the secret's id, to name a refused
/// credential in the Audit log.
///
/// # Errors
///
/// Returns [`AuthError::Database`] when the query fails.
pub async fn token_of_secret(
    db: &impl ConnectionTrait,
    secret: &str,
) -> Result<Option<(i64, String, i64)>, AuthError> {
    let sql = "SELECT t.id AS token_id, t.name AS token_name, s.id AS secret_id \
                 FROM api_token_secrets s JOIN api_tokens t ON t.id = s.token_id \
                WHERE s.secret_hash = $1";
    let row = one(db, sql.to_owned(), vec![Value::from(hash_secret(secret))]).await?;
    row.map(|row| {
        Ok((
            get(&row, "token_id")?,
            get(&row, "token_name")?,
            get(&row, "secret_id")?,
        ))
    })
    .transpose()
}

/// The session cookie name for a public URL.
#[must_use]
pub fn session_cookie_name(public_url: &str) -> &'static str {
    let https = url::Url::parse(public_url.trim())
        .is_ok_and(|url| url.scheme() == "https" && url.host().is_some());
    if https {
        SECURE_SESSION_COOKIE
    } else {
        SESSION_COOKIE
    }
}

/// The default account expiry `DEFAULT_TOKEN_DAYS` after `now`.
#[must_use]
pub fn default_token_expiry(now: DateTimeWithTimeZone) -> DateTime<Utc> {
    (now + Duration::days(DEFAULT_TOKEN_DAYS)).with_timezone(&Utc)
}

/// A direct password hash check, for tests and future login routes.
#[must_use]
pub fn password_matches(password: &str, hash: &str) -> bool {
    verify_password(password, hash).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::{
        AuthError, hash_secret, is_local_user, token_hint, user_scope, username_key,
        validate_username,
    };
    use flakeradar_core::auth::{AccessLevel, UserOut};
    use flakeradar_test_support::TestDb;

    #[test]
    fn a_token_hint_is_the_last_four_characters() {
        assert_eq!(token_hint("flkr_abcdefgh"), "efgh");
        assert_eq!(token_hint("ab"), "ab");
    }

    #[test]
    fn a_secret_hash_is_lowercase_hex_sha256() {
        let hash = hash_secret("abc");
        assert_eq!(hash.len(), 64);
        assert_eq!(
            hash,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn an_admin_always_covers_every_repo() {
        let user = UserOut {
            id: 1,
            username: "root".to_owned(),
            access_level: AccessLevel::Admin,
            all_repos: false,
            repos: vec!["acme/app".to_owned()],
            must_change_password: false,
            totp_enabled: false,
            second_factor_blocked: false,
            disabled_at: None,
            created_at: chrono::Utc::now(),
            created_by_name: String::new(),
            last_login_at: None,
            login_method: flakeradar_core::federated::LoginMethod::Local,
            last_provider_login_at: None,
            provider_groups: None,
            link_expires_at: None,
        };
        assert!(user_scope(&user).expect("admin scope").is_all());
    }

    #[test]
    fn a_username_key_is_trimmed_and_lowercased() {
        assert_eq!(username_key("  Alice "), "alice");
        assert_eq!(validate_username("Alice").expect("valid"), "Alice");
        assert!(matches!(validate_username(" "), Err(AuthError::Invalid(_))));
    }

    #[tokio::test]
    async fn the_local_password_check_reports_a_vanished_user_as_not_found() {
        let db = TestDb::new().await.expect("a test database");
        let result = is_local_user(db.connection(), 999_999).await;
        assert!(matches!(result, Err(AuthError::NotFound(_))), "{result:?}");
    }
}
