//! One helper that gives a test a caller of a chosen level and Scope.
//!
//! The server has no anonymous or shared-token path, so every test that drives a
//! closed route needs a real User session or API token. [`sign_in`] creates both
//! for the same User, with the requested Access level and Scope, and returns the
//! headers a test presents.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test helper fails loudly when the fixture cannot be created"
)]

use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_db::auth::{self as db_auth, NewToken, NewUser};

use crate::{TestDb, TestError, block_on_db};

/// The password every User [`sign_in`] creates.
pub const TEST_PASSWORD: &str = "correct-horse-1!";

/// A signed-in test caller: a User session and an API token of the same level.
///
/// An Admin User's token is a Write token, because an API token is never an
/// admin; use [`SignedIn::cookie`] for the admin routes.
#[derive(Debug, Clone)]
pub struct SignedIn {
    /// The User's id.
    pub user_id: i64,
    /// The User's generated username.
    pub username: String,
    /// The `Cookie` header value for the User's session.
    pub cookie: String,
    /// The API token secret, valid in `X-API-Key` or `Authorization: Bearer`.
    pub token: String,
}

/// Creates a User of `access` and Scope `repos`, with a session and an API token.
///
/// `repos` of `None` means all Repos; `Some(repos)` limits the Scope to those
/// Repo names. Each call creates a unique username, so a test can call it as
/// often as it needs.
///
/// # Panics
///
/// Panics when the User, session or token cannot be created.
pub fn sign_in(db: &TestDb, access: AccessLevel, repos: Option<&[&str]>) -> SignedIn {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let sequence = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let username = format!("test-{}-{sequence}", access.as_str());
    let names: Vec<String> = repos
        .unwrap_or(&[])
        .iter()
        .map(|repo| (*repo).to_owned())
        .collect();
    let all_repos = repos.is_none();
    let token_level = if access == AccessLevel::Admin {
        AccessLevel::Write
    } else {
        access
    };
    let new_user = NewUser {
        username: username.clone(),
        password: TEST_PASSWORD.to_owned(),
        access_level: access,
        all_repos,
        repos: names.clone(),
        must_change_password: false,
        created_by: "test".to_owned(),
    };
    let new_token = NewToken {
        name: format!("test-token-{sequence}"),
        access_level: token_level,
        all_repos,
        repos: names,
        expires_at: None,
    };
    let (user_id, secret, token_secret) = block_on_db(db.url(), move |connection| async move {
        let now = Utc::now().fixed_offset();
        let user = db_auth::create_user(&connection, &new_user, &Caller::cli(), None, now)
            .await
            .map_err(|error| TestError::Fixture(error.to_string()))?;
        let (_session_id, secret) = db_auth::create_session(&connection, user.id, now, None, None)
            .await
            .map_err(|error| TestError::Fixture(error.to_string()))?;
        let token = db_auth::create_token(&connection, &new_token, &Caller::cli(), None, now)
            .await
            .map_err(|error| TestError::Fixture(error.to_string()))?;
        Ok((user.id, secret, token.secret))
    })
    .expect("the test caller is created");
    SignedIn {
        user_id,
        username,
        cookie: format!("flakeradar_session={secret}"),
        token: token_secret,
    }
}
