//! The server-side record of one provider login in progress.
//!
//! A request holds the state hash, the hash of the browser-binding cookie, the
//! nonce, the PKCE verifier, the return page and any link for ten minutes. The
//! first callback claims it atomically; no secret is logged.

// Rust guideline compliant 2026-07-21

use chrono::Duration;
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{
    ConnectionTrait, DbBackend, Statement, TransactionSession as _, TransactionTrait, Value,
};

use crate::error::DbError;
use crate::sql::{get, one};

/// How long one login transaction lives, in minutes.
pub const REQUEST_MINUTES: i64 = 10;

/// The facts stored when a provider login starts.
#[derive(Clone, Copy)]
pub struct NewLoginRequest<'a> {
    /// The SHA-256 hash of the state sent to the provider.
    pub state_hash: &'a str,
    /// The SHA-256 hash of the browser-binding cookie.
    pub browser_hash: &'a str,
    /// The nonce sent in the authorization request.
    pub nonce: &'a str,
    /// The PKCE verifier for the token exchange.
    pub pkce_verifier: &'a str,
    /// The same-install page to return to after login.
    pub return_to: &'a str,
    /// The link row named at start, when signing in through a link.
    pub link_id: Option<i64>,
}

impl std::fmt::Debug for NewLoginRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewLoginRequest").finish_non_exhaustive()
    }
}

/// A claimed login request, with the values the callback needs.
#[derive(Clone, PartialEq, Eq)]
pub struct ClaimedLogin {
    /// The request's id.
    pub id: i64,
    /// The nonce the ID token must carry.
    pub nonce: String,
    /// The PKCE verifier for the token exchange.
    pub pkce_verifier: String,
    /// The same-install page to return to.
    pub return_to: String,
    /// The link row named at start, when signing in through a link.
    pub link_id: Option<i64>,
}

impl std::fmt::Debug for ClaimedLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaimedLogin").finish_non_exhaustive()
    }
}

/// Stores one login transaction, dropping expired rows first.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn store(
    db: &(impl ConnectionTrait + TransactionTrait),
    new: &NewLoginRequest<'_>,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    let transaction = db.begin().await?;
    let _ = transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM oidc_login_requests WHERE expires_at <= $1",
            vec![Value::from(now)],
        ))
        .await?;
    let expires_at = now + Duration::minutes(REQUEST_MINUTES);
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO oidc_login_requests \
             (state_hash, browser_hash, nonce, pkce_verifier, return_to, link_id, \
              created_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            vec![
                Value::from(new.state_hash.to_owned()),
                Value::from(new.browser_hash.to_owned()),
                Value::from(new.nonce.to_owned()),
                Value::from(new.pkce_verifier.to_owned()),
                Value::from(new.return_to.to_owned()),
                new.link_id.map_or(Value::BigInt(None), Value::from),
                Value::from(now),
                Value::from(expires_at),
            ],
        ))
        .await?;
    transaction.commit().await?;
    Ok(())
}

/// Claims a live login transaction for the callback, once.
///
/// Answers `None` for an unknown, already used, expired or wrong-browser
/// request.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn claim(
    db: &impl ConnectionTrait,
    state_hash: &str,
    browser_hash: &str,
    now: DateTimeWithTimeZone,
) -> Result<Option<ClaimedLogin>, DbError> {
    let row = one(
        db,
        "UPDATE oidc_login_requests SET used_at = $3 \
          WHERE state_hash = $1 AND browser_hash = $2 \
            AND used_at IS NULL AND expires_at > $3 \
         RETURNING id, nonce, pkce_verifier, return_to, link_id"
            .to_owned(),
        vec![
            Value::from(state_hash.to_owned()),
            Value::from(browser_hash.to_owned()),
            Value::from(now),
        ],
    )
    .await?;
    row.map(|row| {
        Ok(ClaimedLogin {
            id: get(&row, "id")?,
            nonce: get(&row, "nonce")?,
            pkce_verifier: get(&row, "pkce_verifier")?,
            return_to: get(&row, "return_to")?,
            link_id: get(&row, "link_id")?,
        })
    })
    .transpose()
}
