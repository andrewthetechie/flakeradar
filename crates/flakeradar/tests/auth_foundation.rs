//! The auth foundation: users, API tokens, Scopes, sessions and the Audit log.
//!
//! Requests drive the HTTP and MCP front doors. Sessions are made through the
//! database layer, because no login route exists in this PR.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or an answer is not what it should be"
)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::{AccessLevel, ApiTokenCreatedOut, Caller, UserOut};
use flakeradar_db::auth::{self as db_auth, AuthError, NewToken, NewUser};
use flakeradar_test_support::{
    FixedClock, Reply, TestDb, get, make_job, make_junit, make_pipeline, make_project, make_report,
    make_test_case, post, send, settings,
};
use sea_orm::ConnectionTrait as _;
use serde_json::{Value, json};

const PASSWORD: &str = "correct-horse-1!";
const ORIGIN: &str = "http://localhost:5173";

/// The fixed instant every test runs at.
fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("a fixed instant")
}

/// The settings every app in this file starts with.
fn test_settings(pairs: &[(&str, &str)]) -> flakeradar::settings::Settings {
    settings(pairs)
}

/// The app over `db` with a fixed clock and `pairs` of settings.
fn app_at(db: &TestDb, pairs: &[(&str, &str)], at: DateTime<FixedOffset>) -> Router {
    let state = AppState::new(db.connection().clone(), Arc::new(test_settings(pairs)))
        .expect("the app state builds")
        .with_clock(Arc::new(FixedClock::new(at)));
    build_app(state)
}

/// Seeds one User through the database layer.
async fn seed_user(
    db: &TestDb,
    username: &str,
    access: AccessLevel,
    all_repos: bool,
    repos: &[&str],
) -> UserOut {
    let new = NewUser {
        username: username.to_owned(),
        password: PASSWORD.to_owned(),
        access_level: access,
        all_repos,
        repos: repos.iter().map(|repo| (*repo).to_owned()).collect(),
        must_change_password: false,
        created_by: "test".to_owned(),
    };
    db_auth::create_user(db.connection(), &new, &Caller::cli(), None, instant())
        .await
        .expect("the User is created")
}

/// Creates a session for `user_id` and answers the Cookie header value.
async fn cookie_for(db: &TestDb, user_id: i64) -> String {
    let (_id, secret) = db_auth::create_session(
        db.connection(),
        user_id,
        instant(),
        Some("127.0.0.1"),
        Some("auth-foundation-test"),
    )
    .await
    .expect("the session is created");
    format!("flakeradar_session={secret}")
}

/// Seeds one API token through the database layer.
async fn seed_token(
    db: &TestDb,
    name: &str,
    access: AccessLevel,
    all_repos: bool,
    repos: &[&str],
    expires_at: Option<DateTime<Utc>>,
) -> ApiTokenCreatedOut {
    let new = NewToken {
        name: name.to_owned(),
        access_level: access,
        all_repos,
        repos: repos.iter().map(|repo| (*repo).to_owned()).collect(),
        expires_at,
    };
    db_auth::create_token(db.connection(), &new, &Caller::cli(), None, instant())
        .await
        .expect("the token is created")
}

/// Sends one request with optional JSON body.
async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Reply {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    send(app, builder.body(body).expect("the request builds")).await
}

/// A Cookie header plus the matching Origin for a cookie-authenticated write.
fn cookie_write(cookie: &str) -> Vec<(&str, &str)> {
    vec![
        ("cookie", cookie),
        ("origin", ORIGIN),
        ("host", "localhost:5173"),
    ]
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario proves the whole contract in the order a client drives it"
)]
async fn admin_users_require_a_session_and_protect_the_last_admin() {
    let db = TestDb::new().await.expect("a test database");
    let admin = seed_user(&db, "Root", AccessLevel::Admin, true, &[]).await;
    let reader = seed_user(&db, "Reader", AccessLevel::Read, false, &["acme/app"]).await;
    let admin_cookie = cookie_for(&db, admin.id).await;
    let reader_cookie = cookie_for(&db, reader.id).await;
    let app = app_at(&db, &[], instant());

    // No credential and a bad credential are one 401; a non-admin session is 403.
    let reply = get(&app, "/api/admin/users").await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.json(), json!({"detail": "Authentication required"}));
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/users",
        &[("x-api-key", "not-a-real-token")],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.json(), json!({"detail": "Authentication required"}));
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/users",
        &[("cookie", &reader_cookie)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    // A cookie write without Origin is refused.
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &[("cookie", &admin_cookie)],
        Some(json!({
            "username": "Alice",
            "password": "another-good-2!",
            "access_level": "read",
            "all_repos": false,
            "repos": ["acme/app"]
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    // Creating a User works and stores the policy hash and flag.
    let headers = cookie_write(&admin_cookie);
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &headers,
        Some(json!({
            "username": "Alice",
            "password": "another-good-2!",
            "access_level": "read",
            "all_repos": false,
            "repos": ["Acme/App"]
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let alice = reply.json();
    assert_eq!(alice["username"], "Alice");
    assert_eq!(alice["access_level"], "read");
    assert_eq!(alice["repos"], json!(["acme/app"]));
    assert_eq!(alice["must_change_password"], true);
    assert_eq!(alice["totp_enabled"], false);
    assert_eq!(alice["created_by_name"], "Root");
    let alice_id = alice["id"].as_i64().expect("an id");

    // Duplicate username ignoring case conflicts.
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &headers,
        Some(json!({
            "username": "alice",
            "password": "another-good-2!",
            "access_level": "read",
            "all_repos": true,
            "repos": []
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);

    // A weak password is refused with 422.
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &headers,
        Some(json!({
            "username": "Weak",
            "password": "short",
            "access_level": "read",
            "all_repos": true,
            "repos": []
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);

    // List and read.
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/users",
        &[("cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["total"], 3);
    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/users/{alice_id}"),
        &[("cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(reply.json()["username"], "Alice");

    // Patch changes the level and Repo list.
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{alice_id}"),
        &headers,
        Some(json!({"access_level": "write", "all_repos": false, "repos": ["acme/other"]})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["access_level"], "write");
    assert_eq!(reply.json()["repos"], json!(["acme/other"]));

    // Password reset ends existing sessions.
    let alice_session = cookie_for(&db, alice_id).await;
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/users/{alice_id}/password"),
        &headers,
        Some(json!({"new_password": "brand-new-pass-3!"})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert!(
        db_auth::resolve_session(
            db.connection(),
            alice_session.trim_start_matches("flakeradar_session="),
            instant(),
            Duration::hours(24)
        )
        .await
        .expect("the lookup runs")
        .is_none(),
        "a password reset ends every session"
    );

    // Disable hides the User and ends a fresh session; enable restores.
    let alice_session = cookie_for(&db, alice_id).await;
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/users/{alice_id}/disable"),
        &headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.json()["disabled_at"].is_string());
    assert!(
        db_auth::resolve_session(
            db.connection(),
            alice_session.trim_start_matches("flakeradar_session="),
            instant(),
            Duration::hours(24)
        )
        .await
        .expect("the lookup runs")
        .is_none()
    );
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/users/{alice_id}/enable"),
        &headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["disabled_at"], Value::Null);

    // Second-factor reset records an entry.
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/users/{alice_id}/totp/reset"),
        &headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);

    // Delete removes the User.
    let reply = send_json(
        &app,
        Method::DELETE,
        &format!("/api/admin/users/{alice_id}"),
        &headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/users/{alice_id}"),
        &[("cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    // The sole active admin cannot be disabled, demoted or deleted.
    for (method, uri, body) in [
        (
            Method::POST,
            format!("/api/admin/users/{}/disable", admin.id),
            None,
        ),
        (
            Method::DELETE,
            format!("/api/admin/users/{}", admin.id),
            None,
        ),
        (
            Method::PATCH,
            format!("/api/admin/users/{}", admin.id),
            Some(json!({"access_level": "read"})),
        ),
    ] {
        let reply = send_json(&app, method, &uri, &headers, body).await;
        assert_eq!(reply.status, StatusCode::CONFLICT, "{uri} {}", reply.text());
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario proves the whole contract in the order a client drives it"
)]
async fn api_tokens_rotate_expire_revoke_and_never_show_the_secret_twice() {
    let db = TestDb::new().await.expect("a test database");
    let admin = seed_user(&db, "root", AccessLevel::Admin, true, &[]).await;
    let admin_cookie = cookie_for(&db, admin.id).await;
    let app = app_at(&db, &[], instant());
    let headers = cookie_write(&admin_cookie);

    // Create with no expires_at gets the one-year default.
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/tokens",
        &headers,
        Some(json!({
            "name": "ci",
            "access_level": "write",
            "all_repos": false,
            "repos": ["acme/app"]
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let created = reply.json();
    let secret = created["secret"].as_str().expect("a secret").to_owned();
    assert!(secret.starts_with("flkr_"), "{secret}");
    assert_eq!(created["token"]["status"], "active");
    assert_eq!(created["token"]["created_by"], "root");
    assert_eq!(created["token"]["repos"], json!(["acme/app"]));
    let token_id = created["token"]["id"].as_i64().expect("an id");
    let expires = created["token"]["expires_at"].as_str().expect("an expiry");
    let expires_at = DateTime::parse_from_rfc3339(expires).expect("a timestamp");
    assert_eq!(
        expires_at.with_timezone(&Utc),
        (instant() + Duration::days(365)).with_timezone(&Utc)
    );

    // The list carries only the hint, never the secret.
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/tokens",
        &[("cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["total"], 1);
    let listed = reply.json();
    let hint = listed["items"][0]["secrets"][0]["hint"]
        .as_str()
        .expect("a hint");
    assert_eq!(hint, db_auth::token_hint(&secret));
    assert!(!listed.to_string().contains(&secret));

    // The secret works as X-API-Key and Bearer, and scopes reads.
    let reply = send_json(
        &app,
        Method::GET,
        "/api/repos",
        &[("x-api-key", &secret)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let reply = send_json(
        &app,
        Method::GET,
        "/api/repos",
        &[("authorization", &format!("Bearer {secret}"))],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let resolved = db_auth::resolve_token(db.connection(), &secret, instant())
        .await
        .expect("the lookup runs")
        .expect("the token resolves");
    assert_eq!(resolved.id, token_id);
    assert_eq!(
        resolved.secret_id,
        created["token"]["secrets"][0]["id"]
            .as_i64()
            .expect("a secret id")
    );

    // The stored hash is not the secret.
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT secret_hash FROM api_token_secrets WHERE token_id = $1",
            [token_id.into()],
        ))
        .await
        .expect("the lookup runs")
        .expect("a row");
    let hash: String = sea_orm::TryGetable::try_get(&row, "", "secret_hash").expect("a hash");
    assert_ne!(hash, secret);
    assert_eq!(hash, db_auth::hash_secret(&secret));

    // Patch expiry to soon reports expiring; null means never.
    let soon = (instant() + Duration::days(10)).to_rfc3339();
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/tokens/{token_id}"),
        &headers,
        Some(json!({"name": "ci-renamed", "expires_at": soon})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["name"], "ci-renamed");
    assert_eq!(reply.json()["status"], "expiring");
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/tokens/{token_id}"),
        &headers,
        Some(json!({"expires_at": null, "all_repos": true, "repos": []})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["expires_at"], Value::Null);
    assert_eq!(reply.json()["all_repos"], true);
    assert_eq!(reply.json()["status"], "active");

    // Rotation keeps the old secret for the overlap and then drops it.
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/tokens/{token_id}/rotate"),
        &headers,
        Some(json!({"overlap_seconds": 3600})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let rotated = reply.json();
    let new_secret = rotated["secret"].as_str().expect("a secret").to_owned();
    assert_ne!(new_secret, secret);
    let now = instant();
    assert!(
        db_auth::resolve_token(db.connection(), &secret, now)
            .await
            .expect("lookup")
            .is_some()
    );
    assert!(
        db_auth::resolve_token(db.connection(), &new_secret, now)
            .await
            .expect("lookup")
            .is_some()
    );
    assert!(
        db_auth::resolve_token(db.connection(), &secret, now + Duration::seconds(3601))
            .await
            .expect("lookup")
            .is_none(),
        "the old secret ends at its overlap"
    );
    assert!(
        db_auth::resolve_token(db.connection(), &new_secret, now + Duration::seconds(3601))
            .await
            .expect("lookup")
            .is_some()
    );

    // Revocation is permanent and immediate.
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/tokens/{token_id}/revoke"),
        &headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert!(
        db_auth::resolve_token(db.connection(), &new_secret, now)
            .await
            .expect("lookup")
            .is_none()
    );
    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/tokens/{token_id}"),
        &[("cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(reply.json()["status"], "revoked");
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/tokens/{token_id}/rotate"),
        &headers,
        Some(json!({})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);

    // An explicit null expiry never expires; a past expiry is expired at once.
    let never = seed_token(&db, "never", AccessLevel::Read, true, &[], None).await;
    assert_eq!(never.token.expires_at, None);
    assert_eq!(
        never.token.status,
        flakeradar_core::auth::TokenStatus::Active
    );
    let past = seed_token(
        &db,
        "past",
        AccessLevel::Read,
        true,
        &[],
        Some((instant() - Duration::days(1)).with_timezone(&Utc)),
    )
    .await;
    assert_eq!(
        past.token.status,
        flakeradar_core::auth::TokenStatus::Expired
    );
    assert!(
        db_auth::resolve_token(db.connection(), &past.secret, instant())
            .await
            .expect("lookup")
            .is_none()
    );

    // An admin token is refused.
    let new = NewToken {
        name: "bad".to_owned(),
        access_level: AccessLevel::Admin,
        all_repos: true,
        repos: Vec::new(),
        expires_at: None,
    };
    assert!(matches!(
        db_auth::create_token(db.connection(), &new, &Caller::cli(), None, instant()).await,
        Err(AuthError::Invalid(_))
    ));

    // The Debug output of a just-created token redacts the secret.
    let printed = format!("{created:?}");
    let _ = printed;
    let in_memory = ApiTokenCreatedOut {
        token: never.token.clone(),
        secret: "flkr_secret_value".to_owned(),
    };
    let printed = format!("{in_memory:?}");
    assert!(!printed.contains("flkr_secret_value"), "{printed}");
    assert!(printed.contains("<redacted>"), "{printed}");
}

struct ScopedFixture {
    _db: TestDb,
    app: Router,
    test_one: i64,
    test_two: i64,
    job_one: i64,
    job_two: i64,
    report_one: i64,
    report_two: i64,
    read_token: ApiTokenCreatedOut,
    write_token: ApiTokenCreatedOut,
    all_token: ApiTokenCreatedOut,
}

async fn scoped_fixture() -> ScopedFixture {
    let db = TestDb::new().await.expect("a test database");
    let one = make_project()
        .repo("acme/one")
        .project("default")
        .create(&db)
        .await;
    let two = make_project()
        .repo("acme/two")
        .project("default")
        .create(&db)
        .await;
    let test_one = make_test_case(&one)
        .name("one_test")
        .quarantined()
        .create(&db)
        .await;
    let test_two = make_test_case(&two)
        .name("two_test")
        .quarantined()
        .create(&db)
        .await;
    let pipeline_one = make_pipeline()
        .repo("acme/one")
        .name("ci")
        .create(&db)
        .await;
    let pipeline_two = make_pipeline()
        .repo("acme/two")
        .name("ci")
        .create(&db)
        .await;
    let job_one = make_job(&pipeline_one).name("one_job").create(&db).await;
    let job_two = make_job(&pipeline_two).name("two_job").create(&db).await;
    let report_one = make_report(&one, one.repo_id)
        .commit_sha("one")
        .create(&db)
        .await;
    let report_two = make_report(&two, two.repo_id)
        .commit_sha("two")
        .create(&db)
        .await;
    let read_token = seed_token(&db, "reader", AccessLevel::Read, false, &["acme/one"], None).await;
    let write_token = seed_token(
        &db,
        "writer",
        AccessLevel::Write,
        false,
        &["acme/one"],
        None,
    )
    .await;
    let all_token = seed_token(&db, "all", AccessLevel::Read, true, &[], None).await;
    flakeradar_test_support::ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let app = app_at(&db, &[], instant());

    ScopedFixture {
        _db: db,
        app,
        test_one: i64::from(test_one.id),
        test_two: i64::from(test_two.id),
        job_one: i64::from(job_one.id),
        job_two: i64::from(job_two.id),
        report_one: i64::from(report_one.id),
        report_two: i64::from(report_two.id),
        read_token,
        write_token,
        all_token,
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one read-scope fixture covers every list, detail and summary route"
)]
async fn scoped_tokens_filter_reads_and_details() {
    let fixture = scoped_fixture().await;
    let app = fixture.app.clone();
    let read_token = &fixture.read_token;
    let read_headers = [("x-api-key", read_token.secret.as_str())];
    let all_headers = [("x-api-key", fixture.all_token.secret.as_str())];
    // Lists and summaries mention only the allowed Repo.
    for uri in [
        "/api/repos",
        "/api/tests?include_stable=true",
        "/api/summary",
        "/api/jobs?include_stable=true",
        "/api/jobs/summary",
        "/api/reports",
        "/api/reports/summary",
        "/api/quarantine?repo=acme/one&project=default",
    ] {
        let reply = send_json(&app, Method::GET, uri, &read_headers, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{uri}: {}", reply.text());
        let text = reply.text();
        assert!(
            !text.contains("acme/two"),
            "{uri} mentioned the other Repo: {text}"
        );
        assert!(
            !text.contains("two_test"),
            "{uri} mentioned the other Repo's Test"
        );
        assert!(
            !text.contains("two_job"),
            "{uri} mentioned the other Repo's Job"
        );
    }
    let reply = send_json(
        &app,
        Method::GET,
        "/api/quarantine?repo=acme/two&project=default",
        &read_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json(), json!([]));
    let reply = send_json(&app, Method::GET, "/api/repos", &all_headers, None).await;
    assert_eq!(reply.json().as_array().expect("a list").len(), 2);

    // Detail ids outside the Scope are 404.
    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/tests/{}/history", fixture.test_two),
        &read_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/tests/{}/history", fixture.test_one),
        &read_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/jobs/{}/history", fixture.job_two),
        &read_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/reports/{}", fixture.report_two),
        &read_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/reports/{}", fixture.report_one),
        &read_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let reply = send_json(
        &app,
        Method::GET,
        "/api/ci-runs/abc/failures?repo=acme/two",
        &read_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let reply = send_json(
        &app,
        Method::GET,
        "/api/jobs/summary?repo=acme/two",
        &read_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["total_jobs"], 0);
}

#[tokio::test]
async fn scoped_tokens_metrics_and_uploads() {
    let fixture = scoped_fixture().await;
    let app = fixture.app.clone();
    let read_token = &fixture.read_token;
    let write_token = &fixture.write_token;
    let read_headers = [("x-api-key", read_token.secret.as_str())];
    let all_headers = [("x-api-key", fixture.all_token.secret.as_str())];
    // Metrics needs all Repos.
    let reply = send_json(&app, Method::GET, "/metrics", &read_headers, None).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = send_json(&app, Method::GET, "/metrics", &all_headers, None).await;
    assert_eq!(reply.status, StatusCode::OK);

    // Upload outside the Scope is the one published 403; inside works.
    let xml = make_junit(&[("t1", "passed")]);
    let reply = post(
        &app,
        "/api/ingest?repo=acme/two&commit_sha=abc123&project=default",
        &[
            ("x-api-key", write_token.secret.as_str()),
            ("content-type", "application/xml"),
        ],
        xml.clone(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(
        reply.json(),
        json!({"detail": "This credential does not cover that Repo."})
    );
    let reply = post(
        &app,
        "/api/ingest?repo=acme/one&commit_sha=abc123&project=default",
        &[
            ("x-api-key", write_token.secret.as_str()),
            ("content-type", "application/xml"),
        ],
        xml.clone(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    let reply = post(
        &app,
        "/api/ingest?repo=acme/one&commit_sha=abc124&project=default",
        &[
            ("x-api-key", read_token.secret.as_str()),
            ("content-type", "application/xml"),
        ],
        xml,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn scoped_tokens_decisions_and_issue_links() {
    let fixture = scoped_fixture().await;
    let app = fixture.app.clone();
    let read_token = &fixture.read_token;
    let write_token = &fixture.write_token;
    let read_headers = [("x-api-key", read_token.secret.as_str())];
    let write_headers = [("x-api-key", write_token.secret.as_str())];
    // Quarantine and acknowledge need a User, not an API token.
    for (method, uri, body) in [
        (
            Method::POST,
            format!("/api/tests/{}/quarantine", fixture.test_one),
            json!({"quarantined": true, "reason": "owned"}),
        ),
        (
            Method::POST,
            format!("/api/tests/{}/acknowledge", fixture.test_one),
            json!({"acknowledged": true, "days": 3}),
        ),
        (
            Method::POST,
            format!("/api/jobs/{}/acknowledge", fixture.job_one),
            json!({"acknowledged": true, "days": 3}),
        ),
    ] {
        let reply = send_json(
            &app,
            method.clone(),
            &uri,
            &write_headers,
            Some(body.clone()),
        )
        .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{uri}");
        let reply = send_json(&app, method, &uri, &read_headers, Some(body)).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{uri}");
    }

    // Issue links need write access and stay inside the Scope.
    let link_body = json!({"number": 11});
    let reply = send_json(
        &app,
        Method::PUT,
        &format!("/api/tests/{}/issue", fixture.test_one),
        &[
            ("x-api-key", read_token.secret.as_str()),
            ("content-type", "application/json"),
        ],
        Some(link_body.clone()),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = send_json(
        &app,
        Method::PUT,
        &format!("/api/tests/{}/issue", fixture.test_two),
        &[
            ("x-api-key", write_token.secret.as_str()),
            ("content-type", "application/json"),
        ],
        Some(link_body.clone()),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let reply = send_json(
        &app,
        Method::PUT,
        &format!("/api/tests/{}/issue", fixture.test_one),
        &[
            ("x-api-key", write_token.secret.as_str()),
            ("content-type", "application/json"),
        ],
        Some(link_body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let reply = send_json(
        &app,
        Method::DELETE,
        &format!("/api/tests/{}/issue", fixture.test_one),
        &write_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
}

#[tokio::test]
async fn mcp_tools_answer_only_inside_the_users_scope() {
    let db = TestDb::new().await.expect("a test database");
    let one = make_project()
        .repo("acme/one")
        .project("default")
        .create(&db)
        .await;
    let two = make_project()
        .repo("acme/two")
        .project("default")
        .create(&db)
        .await;
    make_test_case(&one).name("one_test").create(&db).await;
    make_test_case(&two).name("two_test").create(&db).await;
    let public = [(
        "FLAKERADAR_PUBLIC_URL",
        flakeradar_test_support::MCP_PUBLIC_URL,
    )];
    let app = flakeradar_test_support::app(&db, &public);
    let token =
        flakeradar_test_support::mcp_sign_in(&app, &db, "reader", AccessLevel::Read, &["acme/one"])
            .await
            .access_token;

    let reply = flakeradar_test_support::mcp_call(
        &app,
        &token,
        "tools/call",
        Some("list_repos"),
        json!({"name": "list_repos", "arguments": {}}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let body = reply.json();
    let text = body.to_string();
    assert!(text.contains("acme/one"), "{text}");
    assert!(!text.contains("acme/two"), "{text}");

    let reply = flakeradar_test_support::mcp_call(
        &app,
        &token,
        "tools/call",
        Some("list_projects"),
        json!({"name": "list_projects", "arguments": {"repo": "acme/two"}}),
    )
    .await;
    assert!(
        reply.json().to_string().contains("Unknown repo"),
        "{}",
        reply.text()
    );

    let reply = flakeradar_test_support::mcp_call(
        &app,
        &token,
        "tools/call",
        Some("link_issue"),
        json!({"name": "link_issue", "arguments": {"test_id": 1, "number": 1}}),
    )
    .await;
    assert!(
        reply.json().to_string().contains("cannot write"),
        "{}",
        reply.text()
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario proves the whole contract in the order a client drives it"
)]
async fn audit_records_writes_reads_denials_and_rolls_back_when_it_cannot_write() {
    let db = TestDb::new().await.expect("a test database");
    let admin = seed_user(&db, "root", AccessLevel::Admin, true, &[]).await;
    let admin_cookie = cookie_for(&db, admin.id).await;
    let app = app_at(&db, &[], instant());
    let headers = cookie_write(&admin_cookie);

    // Creating a token records token.create with no secret in the entry.
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/tokens",
        &headers,
        Some(json!({"name": "audit-ci", "access_level": "read", "all_repos": true, "repos": []})),
    )
    .await;
    let created = reply.json();
    let secret = created["secret"].as_str().expect("a secret");
    let token_id = created["token"]["id"].as_i64().expect("an id");
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/audit?action=token.create",
        &[("cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let body = reply.text();
    assert!(body.contains("token.create"), "{body}");
    assert!(
        !body.contains(secret),
        "an audit entry leaked the secret: {body}"
    );

    // A read is counted per day, caller and action.
    let reply = send_json(
        &app,
        Method::GET,
        "/api/tests?include_stable=true",
        &[("x-api-key", secret)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/audit/reads?action=read.tests",
        &[("cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let reads = reply.json();
    assert_eq!(reads["total"], 1, "{reads}");
    assert_eq!(reads["items"][0]["count"], 1);
    assert_eq!(reads["items"][0]["action"], "read.tests");

    // A denied upload is recorded.
    let write_token = seed_token(
        &db,
        "write-one",
        AccessLevel::Write,
        false,
        &["acme/one"],
        None,
    )
    .await;
    let xml = make_junit(&[("t1", "passed")]);
    let reply = post(
        &app,
        "/api/ingest?repo=acme/two&commit_sha=abc123",
        &[
            ("x-api-key", write_token.secret.as_str()),
            ("content-type", "application/xml"),
        ],
        xml,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/audit?action=report.upload&outcome=denied",
        &[("cookie", &admin_cookie)],
        None,
    )
    .await;
    assert!(reply.text().contains("denied"), "{}", reply.text());

    // CSV ignores limit and offset and exports every matching row.
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/tokens",
        &headers,
        Some(json!({"name": "csv-second", "access_level": "read", "all_repos": true, "repos": []})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED);
    let csv_one = send_json(
        &app,
        Method::GET,
        "/api/admin/audit.csv?action=token.create&limit=1&offset=1",
        &[("cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(csv_one.status, StatusCode::OK);
    assert_eq!(
        csv_one.text().lines().count(),
        4,
        "header plus all three matching entries despite limit=1 and offset=1: {}",
        csv_one.text()
    );

    // CSV cells that start with a spreadsheet formula are escaped.
    db.connection()
        .execute_unprepared(
            "INSERT INTO audit_events (at, caller_kind, caller_name, action, outcome) \
             VALUES (now(), 'system', '=cmd', 'test.audit', 'ok')",
        )
        .await
        .expect("the fixture row inserts");
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/audit.csv?action=test.audit",
        &[("cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.text().contains("'=cmd"), "{}", reply.text());

    // When the Audit insert fails, the change rolls back.
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION refuse_audit() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN RAISE EXCEPTION 'no audit' USING ERRCODE = 'P0001'; END; $$",
        )
        .await
        .expect("the trigger function installs");
    db.connection()
        .execute_unprepared(
            "CREATE TRIGGER refuse_audit BEFORE INSERT ON audit_events \
             FOR EACH ROW EXECUTE FUNCTION refuse_audit()",
        )
        .await
        .expect("the trigger installs");
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/tokens",
        &headers,
        Some(json!({"name": "must-rollback", "access_level": "read", "all_repos": true, "repos": []})),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        reply.text()
    );
    let count = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) AS n FROM api_tokens WHERE name = 'must-rollback'",
            [],
        ))
        .await
        .expect("the count runs")
        .expect("one row");
    let n: i64 = sea_orm::TryGetable::try_get(&count, "", "n").expect("a count");
    assert_eq!(n, 0, "the token row rolled back with its Audit entry");
    db.connection()
        .execute_unprepared("DROP TRIGGER refuse_audit ON audit_events")
        .await
        .expect("the trigger drops");

    // Unknown admin ids answer 404.
    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/tokens/{}", token_id + 999),
        &[("cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario covers the module contract in the order it is reached"
)]
async fn cli_admin_creates_and_resets_a_user() {
    let db = TestDb::new().await.expect("a test database");
    let dir = std::env::temp_dir().join(format!("flakeradar-admin-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    let profile = std::env::var("LLVM_PROFILE_FILE").ok();
    let run = |args: &[&str], password: &str| {
        use std::io::Write as _;
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_flakeradar"));
        command
            .args(args)
            .current_dir(&dir)
            .env_clear()
            .env("FLAKERADAR_DATABASE_URL", db.url())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(profile) = &profile {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        let mut child = command.spawn().expect("the binary runs");
        child
            .stdin
            .as_mut()
            .expect("a piped stdin")
            .write_all(password.as_bytes())
            .expect("the password is written");
        child.wait_with_output().expect("the binary exits")
    };
    let output = run(&["admin", "create", "CliAdmin"], PASSWORD);
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let user = db_auth::find_user_by_username(db.connection(), "cliadmin", instant())
        .await
        .expect("the lookup runs")
        .expect("the User exists");
    assert_eq!(user.access_level, AccessLevel::Admin);
    assert!(user.all_repos);
    assert!(!user.must_change_password);
    let hash_row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT password_hash FROM users WHERE id = $1",
            [user.id.into()],
        ))
        .await
        .expect("the lookup runs")
        .expect("a row");
    let hash: String =
        sea_orm::TryGetable::try_get(&hash_row, "", "password_hash").expect("a hash");
    assert!(db_auth::verify_password(PASSWORD, &hash).expect("the hash parses"));
    assert!(!hash.contains(PASSWORD));

    // A duplicate create fails without printing the password.
    let output = run(&["admin", "create", "CLIADMIN"], PASSWORD);
    assert!(!output.status.success());
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!printed.contains(PASSWORD), "{printed}");

    // Reset changes the password and clears the session.
    let (_session_id, secret) =
        db_auth::create_session(db.connection(), user.id, instant(), None, None)
            .await
            .expect("a session");
    let new_password = "replacement-pass-2!";
    let output = run(
        &["admin", "reset-password", "CliAdmin", "--clear-2fa"],
        new_password,
    );
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        db_auth::resolve_session(db.connection(), &secret, instant(), Duration::hours(24))
            .await
            .expect("the lookup runs")
            .is_none(),
        "a CLI password reset ends sessions"
    );
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT password_hash FROM users WHERE id = $1",
            [user.id.into()],
        ))
        .await
        .expect("the lookup runs")
        .expect("a row");
    let hash: String = sea_orm::TryGetable::try_get(&row, "", "password_hash").expect("a hash");
    assert!(db_auth::verify_password(new_password, &hash).expect("the hash parses"));
    // Reset without --clear-2fa also succeeds.
    let output = run(
        &["admin", "reset-password", "CliAdmin"],
        "third-password-3!",
    );
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
