//! The link store and login-request store: single use, replacement, expiry and
//! the browser binding.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when a store refuses or accepts the wrong link"
)]

use chrono::Duration;
use flakeradar_core::auth::Caller;
use flakeradar_db::auth::{self as db_auth, AuthError};
use flakeradar_db::link::{self, LinkClaim};
use flakeradar_db::oidc_login::{self, NewLoginRequest};
use flakeradar_db::totp::{self, Confirmation, StoredTotp};
use flakeradar_test_support::{FIXTURE_INSTANT, TestDb};
use sea_orm::ConnectionTrait as _;
use sea_orm::TransactionTrait as _;

async fn pending_user(db: &TestDb) -> i64 {
    db.connection()
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, created_by_name) \
             VALUES ('pending', 'pending', NULL, 'read', true, now(), 'test')",
        )
        .await
        .expect("a pending User");
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT id FROM users WHERE username_key = 'pending'".to_owned(),
        ))
        .await
        .expect("the User is read")
        .expect("one row");
    row.try_get("", "id").expect("an id")
}

#[tokio::test]
async fn a_link_previews_cancels_and_is_replaced_without_leaking_use() {
    let db = TestDb::new().await.expect("a test database");
    let user_id = pending_user(&db).await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let cli = Caller::cli();

    let first = link::create(db.connection(), user_id, "secret-one", &cli, None, now)
        .await
        .expect("the first link");
    assert!(!first.replaced);
    let preview = link::preview(db.connection(), "secret-one", now)
        .await
        .expect("preview")
        .expect("a live link");
    assert_eq!(preview.username, "pending");
    let first_link_id = preview.link_id;
    assert!(first_link_id > 0);
    assert_eq!(
        link::active_expiry(db.connection(), user_id, now)
            .await
            .expect("expiry"),
        Some(first.expires_at)
    );

    let second = link::create(db.connection(), user_id, "secret-two", &cli, None, now)
        .await
        .expect("the replacement");
    assert!(second.replaced);
    assert_eq!(
        link::preview(db.connection(), "secret-one", now)
            .await
            .expect("old preview"),
        None
    );
    assert!(
        link::preview(db.connection(), "secret-two", now)
            .await
            .expect("new preview")
            .is_some()
    );

    assert!(
        link::cancel(db.connection(), user_id, &cli, None, now)
            .await
            .expect("cancel")
    );
    assert!(
        !link::cancel(db.connection(), user_id, &cli, None, now)
            .await
            .expect("second cancel")
    );
    assert_eq!(
        link::preview(db.connection(), "secret-two", now)
            .await
            .expect("cancelled preview"),
        None
    );
}

#[tokio::test]
async fn cancel_waits_for_the_user_row_lock() {
    let db = TestDb::new().await.expect("a test database");
    let user_id = pending_user(&db).await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let cli = Caller::cli();
    link::create(db.connection(), user_id, "locked-secret", &cli, None, now)
        .await
        .expect("the link");
    let blocker = db.connection().begin().await.expect("a transaction");
    blocker
        .execute_unprepared(&format!(
            "SELECT id FROM users WHERE id = {user_id} FOR UPDATE"
        ))
        .await
        .expect("the User row is locked");
    let pending = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        link::cancel(db.connection(), user_id, &cli, None, now),
    )
    .await;
    assert!(pending.is_err(), "cancel must wait for the User lock");
    blocker.rollback().await.expect("the blocker rolls back");
    assert!(
        link::cancel(db.connection(), user_id, &cli, None, now)
            .await
            .expect("cancel after the lock")
    );
}

#[tokio::test]
async fn a_unique_violation_while_creating_a_link_is_a_conflict() {
    let db = TestDb::new().await.expect("a test database");
    let user_id = pending_user(&db).await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let cli = Caller::cli();
    link::create(db.connection(), user_id, "old-secret", &cli, None, now)
        .await
        .expect("the first link");
    let refused_hash = db_auth::hash_secret("conflict-secret");
    db.connection()
        .execute_unprepared(&format!(
            "CREATE FUNCTION refuse_conflict_link() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
               IF NEW.secret_hash = '{refused_hash}' THEN \
                 RAISE EXCEPTION 'duplicate key value violates unique constraint' \
                   USING ERRCODE = '23505'; \
               END IF; \
               RETURN NEW; END $$; \
             CREATE TRIGGER refuse_conflict_link BEFORE INSERT ON user_login_links \
               FOR EACH ROW EXECUTE FUNCTION refuse_conflict_link();"
        ))
        .await
        .expect("the unique violation trigger installs");
    let result = link::create(db.connection(), user_id, "conflict-secret", &cli, None, now).await;
    let Err(AuthError::Conflict(message)) = result else {
        panic!("expected a conflict, got {result:?}");
    };
    assert_eq!(
        message,
        "Another admin just created a link for this User. Reload."
    );
    assert!(
        link::preview(db.connection(), "old-secret", now)
            .await
            .expect("preview")
            .is_some(),
        "the refused replace leaves the previous link in place"
    );
    assert!(
        link::preview(db.connection(), "conflict-secret", now)
            .await
            .expect("preview")
            .is_none()
    );
}

#[tokio::test]
async fn a_claim_locks_without_stamping_and_only_mark_used_spends_it() {
    let db = TestDb::new().await.expect("a test database");
    let user_id = pending_user(&db).await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let cli = Caller::cli();
    link::create(db.connection(), user_id, "secret", &cli, None, now)
        .await
        .expect("the link");
    let link_id = link::preview(db.connection(), "secret", now)
        .await
        .expect("preview")
        .expect("a live link")
        .link_id;

    let claim = link::claim(db.connection(), link_id, now)
        .await
        .expect("claim");
    let LinkClaim::Claimed(row) = claim else {
        panic!("expected a claimed link, got {claim:?}");
    };
    assert_eq!(row.user_id, user_id);
    assert!(
        link::preview(db.connection(), "secret", now)
            .await
            .expect("preview after claim")
            .is_some(),
        "claiming must not spend the link"
    );
    assert!(
        link::mark_used(db.connection(), row.id, now)
            .await
            .expect("mark used")
    );
    assert!(
        !link::mark_used(db.connection(), row.id, now)
            .await
            .expect("second use")
    );
    assert_eq!(
        link::preview(db.connection(), "secret", now)
            .await
            .expect("preview after use"),
        None
    );
    assert_eq!(
        link::claim(db.connection(), link_id, now)
            .await
            .expect("claim after use"),
        LinkClaim::Used
    );
}

#[tokio::test]
async fn an_expired_link_is_refused_and_an_unknown_link_is_unknown() {
    let db = TestDb::new().await.expect("a test database");
    let user_id = pending_user(&db).await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let cli = Caller::cli();
    link::create(db.connection(), user_id, "expired", &cli, None, now)
        .await
        .expect("the link");
    let expired_id = link::preview(db.connection(), "expired", now)
        .await
        .expect("preview")
        .expect("a live link")
        .link_id;
    let later = now + Duration::days(8);
    assert_eq!(
        link::claim(db.connection(), expired_id, later)
            .await
            .expect("claim expired"),
        LinkClaim::Expired
    );
    assert_eq!(
        link::claim(db.connection(), 999_999, later)
            .await
            .expect("claim unknown"),
        LinkClaim::Unknown
    );
    assert_eq!(
        link::preview(db.connection(), "expired", later)
            .await
            .expect("preview expired"),
        None
    );
}

#[tokio::test]
async fn a_login_request_answers_once_for_the_bound_browser_only() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let new = NewLoginRequest {
        state_hash: "state-hash",
        browser_hash: "browser-hash",
        nonce: "nonce",
        pkce_verifier: "verifier",
        return_to: "/account?tab=1",
        link_id: None,
    };
    oidc_login::store(db.connection(), &new, now)
        .await
        .expect("stored");
    assert_eq!(
        oidc_login::claim(db.connection(), "state-hash", "other-browser", now)
            .await
            .expect("wrong browser"),
        None
    );
    let claimed = oidc_login::claim(db.connection(), "state-hash", "browser-hash", now)
        .await
        .expect("claim")
        .expect("one claim");
    assert_eq!(claimed.nonce, "nonce");
    assert_eq!(claimed.pkce_verifier, "verifier");
    assert_eq!(claimed.return_to, "/account?tab=1");
    assert_eq!(
        oidc_login::claim(db.connection(), "state-hash", "browser-hash", now)
            .await
            .expect("second claim"),
        None
    );
    let later = now + Duration::minutes(11);
    let expired = NewLoginRequest {
        state_hash: "old-state",
        ..new
    };
    oidc_login::store(db.connection(), &expired, now)
        .await
        .expect("stored old");
    assert_eq!(
        oidc_login::claim(db.connection(), "old-state", "browser-hash", later)
            .await
            .expect("expired claim"),
        None
    );
}

#[test]
fn login_secrets_do_not_appear_in_debug_output() {
    let new = NewLoginRequest {
        state_hash: "secret-state-hash",
        browser_hash: "secret-browser-hash",
        nonce: "secret-nonce",
        pkce_verifier: "secret-verifier",
        return_to: "/account",
        link_id: Some(7),
    };
    let debug = format!("{new:?}");
    assert!(!debug.contains("secret-nonce"), "{debug}");
    assert!(!debug.contains("secret-verifier"), "{debug}");
    let claimed = oidc_login::ClaimedLogin {
        id: 1,
        nonce: "secret-nonce".to_owned(),
        pkce_verifier: "secret-verifier".to_owned(),
        return_to: "/account".to_owned(),
        link_id: Some(7),
    };
    let debug = format!("{claimed:?}");
    assert!(!debug.contains("secret-nonce"), "{debug}");
    assert!(!debug.contains("secret-verifier"), "{debug}");
}

#[tokio::test]
async fn creating_a_link_for_a_missing_user_is_not_found() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let result = link::create(
        db.connection(),
        999_999,
        "secret",
        &Caller::cli(),
        None,
        now,
    )
    .await;
    assert!(matches!(result, Err(AuthError::NotFound(_))), "{result:?}");
}

#[tokio::test]
async fn a_other_database_error_while_creating_a_link_is_not_a_conflict() {
    let db = TestDb::new().await.expect("a test database");
    let user_id = pending_user(&db).await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let cli = Caller::cli();
    link::create(db.connection(), user_id, "old-secret", &cli, None, now)
        .await
        .expect("the first link");
    let refused_hash = db_auth::hash_secret("check-secret");
    db.connection()
        .execute_unprepared(&format!(
            "CREATE FUNCTION refuse_check_link() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
               IF NEW.secret_hash = '{refused_hash}' THEN \
                 RAISE EXCEPTION 'check violation' USING ERRCODE = '23514'; \
               END IF; \
               RETURN NEW; END $$; \
             CREATE TRIGGER refuse_check_link BEFORE INSERT ON user_login_links \
               FOR EACH ROW EXECUTE FUNCTION refuse_check_link();"
        ))
        .await
        .expect("the check violation trigger installs");
    let result = link::create(db.connection(), user_id, "check-secret", &cli, None, now).await;
    assert!(
        matches!(result, Err(AuthError::Database(_))),
        "another database error stays a database error: {result:?}"
    );
    assert!(
        link::preview(db.connection(), "old-secret", now)
            .await
            .expect("preview")
            .is_some()
    );
}

#[tokio::test]
async fn a_user_enabling_or_disabling_2fa_cancels_a_live_link() {
    let db = TestDb::new().await.expect("a test database");
    let user_id = pending_user(&db).await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let cli = Caller::cli();
    let sealed = StoredTotp {
        user_id,
        key_id: "key".to_owned(),
        nonce: vec![1],
        ciphertext: vec![2],
        confirmed: false,
    };
    totp::start(db.connection(), &sealed, now)
        .await
        .expect("a pending secret");
    link::create(db.connection(), user_id, "enable-link", &cli, None, now)
        .await
        .expect("the link");
    assert!(
        totp::confirm(
            db.connection(),
            &sealed,
            Confirmation {
                step: 1,
                code_hashes: &[],
                keep_secret: "",
            },
            &cli,
            None,
            now,
        )
        .await
        .expect("2FA turns on")
    );
    assert!(
        link::preview(db.connection(), "enable-link", now)
            .await
            .expect("preview")
            .is_none()
    );
    let enable_reason = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT detail ->> 'reason' AS reason FROM audit_events \
                  WHERE action = 'link.cancel' AND target = '{user_id}' ORDER BY id DESC LIMIT 1"
            ),
        ))
        .await
        .expect("audit read")
        .expect("one row")
        .try_get::<String>("", "reason")
        .expect("a reason");
    assert_eq!(enable_reason, "totp.enable");

    link::create(db.connection(), user_id, "disable-link", &cli, None, now)
        .await
        .expect("the replacement link");
    totp::disable(db.connection(), user_id, &cli, None, now)
        .await
        .expect("2FA turns off");
    assert!(
        link::preview(db.connection(), "disable-link", now)
            .await
            .expect("preview")
            .is_none()
    );
    let disable_reason = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT detail ->> 'reason' AS reason FROM audit_events \
                  WHERE action = 'link.cancel' AND target = '{user_id}' ORDER BY id DESC LIMIT 1"
            ),
        ))
        .await
        .expect("audit read")
        .expect("one row")
        .try_get::<String>("", "reason")
        .expect("a reason");
    assert_eq!(disable_reason, "totp.disable");
}
