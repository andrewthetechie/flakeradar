//! Provider-login age on MCP access tokens and refresh tokens.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the stale check refuses or consumes wrongly"
)]

use chrono::Duration;
use flakeradar_db::auth::hash_secret;
use flakeradar_db::oauth::{self, Refresh, Refusal};
use flakeradar_test_support::{FIXTURE_INSTANT, TestDb};
use sea_orm::{ConnectionTrait, Statement};

const RESOURCE: &str = "https://flake.example/mcp/";

async fn count(db: &TestDb, sql: &str) -> i64 {
    db.connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!("SELECT count(*) AS total FROM {sql}"),
        ))
        .await
        .expect("count runs")
        .expect("one row")
        .try_get("", "total")
        .expect("a total")
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers the federated access, refresh and login-again rules"
)]
async fn a_federated_user_access_and_refresh_stop_at_the_provider_login_age() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let later = now + Duration::hours(25);
    let access = "access-secret";
    let refresh_token = "refresh-secret";
    db.connection()
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, \
              created_by_name, last_provider_login_at) \
             VALUES ('fed', 'fed', NULL, 'read', true, now(), 'test', to_timestamp(1600000000))",
        )
        .await
        .expect("federated User");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO oauth_grants \
             (user_id, client_id, client_name, resource, read_only, created_at) \
             SELECT id, 'client-1', 'Client', '{RESOURCE}', false, now() FROM users LIMIT 1"
        ))
        .await
        .expect("grant");
    for (secret, kind, expires) in [
        (access, "access", "to_timestamp(1600000000 + 86400 * 30)"),
        (
            refresh_token,
            "refresh",
            "to_timestamp(1600000000 + 86400 * 30)",
        ),
    ] {
        db.connection()
            .execute_unprepared(&format!(
                "INSERT INTO oauth_tokens \
                 (secret_hash, grant_id, kind, read_only, expires_at) \
                 SELECT '{}', id, '{kind}', false, {expires} FROM oauth_grants LIMIT 1",
                hash_secret(secret)
            ))
            .await
            .expect("token");
    }

    let found = oauth::authenticate(db.connection(), access, RESOURCE, now, Duration::hours(24))
        .await
        .expect("auth")
        .expect("token");
    assert!(!found.provider_login_stale);
    let stale = oauth::authenticate(
        db.connection(),
        access,
        RESOURCE,
        later,
        Duration::hours(24),
    )
    .await
    .expect("auth")
    .expect("token");
    assert!(stale.provider_login_stale);

    let refused = oauth::refresh(
        db.connection(),
        Refresh {
            token: refresh_token,
            client_id: "client-1",
            write: None,
            resource: RESOURCE,
            ip: None,
        },
        later,
        Duration::hours(24),
    )
    .await
    .expect("refresh");
    assert!(
        matches!(refused, Err(Refusal::ProviderLoginStale)),
        "{refused:?}"
    );
    assert_eq!(
        count(
            &db,
            "oauth_tokens WHERE secret_hash = 'bad' OR (used_at IS NOT NULL)"
        )
        .await,
        0,
        "a stale refresh consumes nothing"
    );
    assert_eq!(count(&db, "oauth_grants").await, 1);
    let audit = count(
        &db,
        "audit_events WHERE detail ->> 'reason' = 'refresh_reuse'",
    )
    .await;
    assert_eq!(audit, 0, "a stale refresh is not token reuse");

    db.connection()
        .execute_unprepared(
            "UPDATE users SET last_provider_login_at = to_timestamp(1600000000 + 25 * 3600)",
        )
        .await
        .expect("fresh provider login");
    let works = oauth::refresh(
        db.connection(),
        Refresh {
            token: refresh_token,
            client_id: "client-1",
            write: None,
            resource: RESOURCE,
            ip: None,
        },
        later,
        Duration::hours(24),
    )
    .await
    .expect("refresh");
    assert!(works.is_ok(), "{works:?}");
}
