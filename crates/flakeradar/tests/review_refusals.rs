//! Refused credentials are audited through one limit that protects the database.

// Rust guideline compliant 2026-07-21

#![expect(clippy::expect_used, reason = "a test fails loudly")]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, Duration, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_db::auth::{self as db_auth, NewUser};
use flakeradar_test_support::{
    MCP_PUBLIC_URL, SteppedClock, TestDb, mcp_call, request_with_headers, send, settings, sign_in,
};
use sea_orm::{ConnectionTrait as _, TransactionTrait as _};
use serde_json::json;

fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant")
}

fn app(db: &TestDb, clock: &SteppedClock) -> Router {
    let settings = settings(&[("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL)]);
    let state = AppState::new(db.connection().clone(), Arc::new(settings))
        .expect("the app state builds")
        .with_clock(Arc::new(clock.clone()));
    build_app(state)
}

async fn count(db: &TestDb, from: &str) -> i64 {
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!("SELECT count(*) AS total FROM {from}"),
        ))
        .await
        .expect("the count runs")
        .expect("one row");
    row.try_get("", "total").expect("a total")
}

fn denied(reason: &str, suppressed: u8) -> String {
    format!(
        "audit_events WHERE outcome = 'denied' AND detail->>'reason' = '{reason}' \
         AND detail->>'suppressed' = '{suppressed}'"
    )
}

async fn get(app: &Router, uri: &str, header: (&str, &str)) -> StatusCode {
    request_with_headers(app, Method::GET, uri, &[header])
        .await
        .status
}

#[tokio::test]
async fn a_bad_token_or_session_is_audited_once_and_counted() {
    let db = TestDb::new().await.expect("a test database");
    let clock = SteppedClock::new(instant());
    let app = app(&db, &clock);
    let admin = sign_in(&db, AccessLevel::Admin, None);

    let anonymous = request_with_headers(&app, Method::GET, "/api/repos", &[]).await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    assert_eq!(count(&db, "audit_events WHERE outcome = 'denied'").await, 0);

    for _ in 0..3 {
        let token = ("x-api-key", "flkr_unknown");
        assert_eq!(
            get(&app, "/api/repos", token).await,
            StatusCode::UNAUTHORIZED
        );
        let cookie = ("cookie", "__Host-none=1; flakeradar_session=stale");
        assert_eq!(
            get(&app, "/api/repos", cookie).await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(count(&db, &denied("invalid_token", 0)).await, 1);
    assert_eq!(count(&db, &denied("invalid_session", 0)).await, 1);

    // Reading the log adds what was counted since the entry was written.
    let cookie = ("cookie", admin.cookie.as_str());
    assert_eq!(get(&app, "/api/admin/audit", cookie).await, StatusCode::OK);
    assert_eq!(count(&db, &denied("invalid_token", 2)).await, 1);
    assert_eq!(count(&db, &denied("invalid_session", 2)).await, 1);

    // So does the next entry.
    let token = ("x-api-key", "flkr_unknown");
    let _ = get(&app, "/api/repos", token).await;
    clock.advance(Duration::minutes(1));
    let _ = get(&app, "/api/repos", token).await;
    assert_eq!(count(&db, &denied("invalid_token", 3)).await, 1);
    assert_eq!(count(&db, &denied("invalid_token", 0)).await, 1);
}

#[tokio::test]
async fn a_revoked_token_is_named_in_its_refusal() {
    let db = TestDb::new().await.expect("a test database");
    let clock = SteppedClock::new(instant());
    let app = app(&db, &clock);
    let user = sign_in(&db, AccessLevel::Write, None);
    let _ = db
        .connection()
        .execute_unprepared("UPDATE api_tokens SET revoked_at = now()")
        .await
        .expect("revoked");

    let status = get(&app, "/api/repos", ("x-api-key", &user.token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let named = "audit_events WHERE caller_kind = 'api_token' AND caller_id IS NOT NULL \
                 AND secret_id IS NOT NULL AND detail->>'reason' = 'invalid_token'";
    assert_eq!(count(&db, named).await, 1);
}

#[tokio::test]
async fn a_foreign_origin_and_the_password_gate_are_audited() {
    let db = TestDb::new().await.expect("a test database");
    let clock = SteppedClock::new(instant());
    let app = app(&db, &clock);
    let user = sign_in(&db, AccessLevel::Write, None);

    let headers = [
        ("cookie", user.cookie.as_str()),
        ("origin", "http://evil.example"),
    ];
    let reply = request_with_headers(&app, Method::POST, "/api/auth/logout", &headers).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = request_with_headers(&app, Method::POST, "/api/account/totp", &headers).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(
        count(
            &db,
            "audit_events WHERE detail->>'reason' = 'foreign_origin'"
        )
        .await,
        2,
        "one as nobody at logout, one naming the User"
    );

    let new = NewUser {
        username: "fresh".to_owned(),
        password: "correct-horse-1!".to_owned(),
        access_level: AccessLevel::Read,
        all_repos: true,
        repos: Vec::new(),
        must_change_password: true,
        created_by: "test".to_owned(),
    };
    let fresh = db_auth::create_user(db.connection(), &new, &Caller::cli(), None, instant())
        .await
        .expect("the User");
    let (_, secret) = db_auth::create_session(db.connection(), fresh.id, instant(), None, None)
        .await
        .expect("a session");
    let cookie = format!("flakeradar_session={secret}");
    for _ in 0..2 {
        let status = get(&app, "/api/repos", ("cookie", &cookie)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    assert_eq!(
        count(
            &db,
            "audit_events WHERE detail->>'reason' = 'password_change_required' \
             AND caller_name = 'fresh'"
        )
        .await,
        1
    );
}

/// The entry of one refusal is made to wait on a locked Audit log. Were every
/// refusal to reach the database, they would hold the whole pool and the read
/// would never answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flood_of_refusals_leaves_the_pool_to_signed_in_reads() {
    let db = TestDb::new().await.expect("a test database");
    let clock = SteppedClock::new(instant());
    let app = app(&db, &clock);
    let user = sign_in(&db, AccessLevel::Read, None);

    let lock = db.connection().begin().await.expect("a transaction");
    let _ = lock
        .execute_unprepared("LOCK TABLE audit_events IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the lock");
    let mut flood = tokio::task::JoinSet::new();
    for n in 0..300 {
        let app = app.clone();
        let _ = flood.spawn(async move {
            if n % 2 == 0 {
                get(&app, "/api/repos", ("x-api-key", "flkr_unknown")).await
            } else {
                mcp_call(&app, "unknown", "tools/list", None, json!({}))
                    .await
                    .status
            }
        });
    }
    // All but the two that are writing their entry answer while the log is locked.
    let bound = std::time::Duration::from_secs(20);
    for _ in 0..298 {
        let status = tokio::time::timeout(bound, flood.join_next())
            .await
            .expect("a refusal does not wait on the Audit log")
            .expect("298 are left")
            .expect("the request runs");
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let read = get(&app, "/api/repos", ("cookie", &user.cookie));
    let status = tokio::time::timeout(bound, read)
        .await
        .expect("a signed-in read answers during the flood");
    assert_eq!(status, StatusCode::OK);
    lock.rollback().await.expect("unlocked");
    while let Some(status) = flood.join_next().await {
        assert_eq!(status.expect("the request runs"), StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn a_bad_bearer_on_the_bare_mcp_path_is_recorded_with_its_address() {
    let db = TestDb::new().await.expect("a test database");
    let clock = SteppedClock::new(instant());
    let app = app(&db, &clock);

    let mut request = Request::builder()
        .method(Method::POST)
        .uri("/mcp")
        .header("authorization", "Bearer unknown")
        .body(Body::empty())
        .expect("the request builds");
    let peer = SocketAddr::from(([192, 0, 2, 7], 4000));
    let _ = request.extensions_mut().insert(ConnectInfo(peer));
    assert_eq!(send(&app, request).await.status, StatusCode::UNAUTHORIZED);

    let entry = "audit_events WHERE ip = '192.0.2.7' AND detail->>'source' = '192.0.2.7'";
    assert_eq!(count(&db, entry).await, 1);
}
