//! Security regressions: denied Audit entries, Origin checks, redaction,
//! credential precedence and the last-admin race.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a security rule is not enforced"
)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar::routes::accounts::{CreateUserBody, ResetPasswordBody};
use flakeradar_core::auth::{AccessLevel, AuditOutcome, Caller};
use flakeradar_db::audit::{self, AuditFilter};
use flakeradar_db::auth::{self as db_auth, AuthError, NewToken, NewUser};
use flakeradar_test_support::{
    FixedClock, MCP_PUBLIC_URL, Reply, TestDb, make_junit, make_project, make_report,
    make_test_case, mcp_meta, mcp_post, post, send, settings, wait_until,
};
use sea_orm::ConnectionTrait as _;
use serde_json::{Value, json};

const PASSWORD: &str = "correct-horse-1!";

fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("a fixed instant")
}

fn app_at(db: &TestDb) -> Router {
    let state = AppState::new(db.connection().clone(), Arc::new(settings(&[])))
        .expect("app state")
        .with_clock(Arc::new(FixedClock::new(instant())));
    build_app(state)
}

async fn seed_user(
    db: &TestDb,
    name: &str,
    access: AccessLevel,
    all_repos: bool,
    repos: &[&str],
) -> flakeradar_core::auth::UserOut {
    db_auth::create_user(
        db.connection(),
        &NewUser {
            username: name.to_owned(),
            password: PASSWORD.to_owned(),
            access_level: access,
            all_repos,
            repos: repos.iter().map(|repo| (*repo).to_owned()).collect(),
            must_change_password: false,
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("user")
}

async fn seed_token(db: &TestDb, name: &str, access: AccessLevel, repos: &[&str]) -> String {
    db_auth::create_token(
        db.connection(),
        &NewToken {
            name: name.to_owned(),
            access_level: access,
            all_repos: repos.is_empty(),
            repos: repos.iter().map(|repo| (*repo).to_owned()).collect(),
            expires_at: None,
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("token")
    .secret
}

async fn cookie(db: &TestDb, user_id: i64) -> String {
    let (_id, secret) = db_auth::create_session(db.connection(), user_id, instant(), None, None)
        .await
        .expect("session");
    format!("flakeradar_session={secret}")
}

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
    send(app, builder.body(body).expect("request")).await
}

async fn denied_entries(db: &TestDb, action: &str) -> i64 {
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT count(*) AS total FROM audit_events \
                 WHERE action = '{action}' AND outcome = 'denied'"
            ),
        ))
        .await
        .expect("the count runs")
        .expect("one row");
    row.try_get("", "total").expect("a total")
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test drives every denial path and checks the Audit entries it produces"
)]
async fn denied_requests_are_audited_everywhere() {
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
    let test_two = make_test_case(&two).name("two").create(&db).await;
    let failed = make_report(&two, two.repo_id)
        .commit_sha("outside")
        .status("failed")
        .create(&db)
        .await;
    let admin = seed_user(&db, "root", AccessLevel::Admin, true, &[]).await;
    let reader = seed_user(&db, "reader", AccessLevel::Read, false, &["acme/one"]).await;
    let writer = seed_user(&db, "writer", AccessLevel::Write, false, &["acme/one"]).await;
    let admin_cookie = cookie(&db, admin.id).await;
    let reader_cookie = cookie(&db, reader.id).await;
    let writer_cookie = cookie(&db, writer.id).await;
    let read_token = seed_token(&db, "read", AccessLevel::Read, &["acme/one"]).await;
    let write_token = seed_token(&db, "write", AccessLevel::Write, &["acme/one"]).await;
    let app = app_at(&db);

    // Metrics with a limited token.
    let reply = send_json(
        &app,
        Method::GET,
        "/metrics",
        &[("x-api-key", read_token.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    // A new API token cannot quarantine, even inside its Scope.
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/tests/{}/quarantine", test_two.id),
        &[
            ("x-api-key", write_token.as_str()),
            ("content-type", "application/json"),
        ],
        Some(json!({"quarantined": true})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    // A limited Write User quarantining outside Scope gets 404 and an entry.
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/tests/{}/quarantine", test_two.id),
        &[
            ("cookie", writer_cookie.as_str()),
            ("origin", "http://localhost:5173"),
            ("host", "localhost:5173"),
        ],
        Some(json!({"quarantined": true})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    // Retry and delete outside Scope answer 404 and audit denied.
    for method in [Method::POST, Method::DELETE] {
        let uri = if method == Method::POST {
            format!("/api/reports/{}/retry", failed.id)
        } else {
            format!("/api/reports/{}", failed.id)
        };
        let reply = send_json(
            &app,
            method,
            &uri,
            &[("x-api-key", write_token.as_str())],
            None,
        )
        .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }

    // Link outside Scope answers 404 and audits denied.
    let reply = send_json(
        &app,
        Method::PUT,
        &format!("/api/tests/{}/issue", test_two.id),
        &[
            ("x-api-key", write_token.as_str()),
            ("content-type", "application/json"),
        ],
        Some(json!({"number": 9})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    // Upload outside Scope answers 403 and audits denied.
    let reply = post(
        &app,
        "/api/ingest?repo=acme/two&commit_sha=abc&project=default",
        &[
            ("x-api-key", write_token.as_str()),
            ("content-type", "application/xml"),
        ],
        make_junit(&[("t1", "passed")]),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    // A non-admin session on admin routes is audited.
    let admin_get = [("cookie", reader_cookie.as_str())];
    let reply = send_json(&app, Method::GET, "/api/admin/users", &admin_get, None).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &[
            ("cookie", reader_cookie.as_str()),
            ("origin", "http://localhost:5173"),
            ("host", "localhost:5173"),
        ],
        Some(json!({"username": "nope", "password": PASSWORD, "access_level": "read", "all_repos": true, "repos": []})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    // An admin delete with a new API token is audited.
    let reply = send_json(
        &app,
        Method::DELETE,
        "/api/repos?repo=acme%2Fapp",
        &[("x-api-key", write_token.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    for action in [
        "test.quarantine",
        "report.retry",
        "report.delete",
        "issue.link",
    ] {
        let db_ref = &db;
        wait_until("the outside-Scope write denial is audited", || async move {
            denied_entries(db_ref, action).await >= 1
        })
        .await;
    }

    let entries = audit::list_events(
        db.connection(),
        &AuditFilter {
            outcome: Some(AuditOutcome::Denied),
            ..AuditFilter::default()
        },
        200,
        0,
    )
    .await
    .expect("audit query")
    .0;
    for action in [
        "read.metrics",
        "test.quarantine",
        "report.retry",
        "report.delete",
        "issue.link",
        "report.upload",
        "user.update",
        "user.create",
        "repo.delete",
    ] {
        assert!(
            entries.iter().any(|entry| entry.action == action),
            "no denied Audit entry for {action}: {:?}",
            entries
                .iter()
                .map(|e| (&e.action, &e.repo))
                .collect::<Vec<_>>()
        );
    }
    let scoped = entries
        .iter()
        .find(|entry| entry.action == "report.retry")
        .expect("report.retry denial");
    assert_eq!(scoped.repo.as_deref(), Some("acme/two"));
    assert_eq!(
        scoped.caller_kind,
        flakeradar_core::auth::CallerKind::ApiToken
    );
    let admin_denial = entries
        .iter()
        .find(|entry| entry.action == "user.create")
        .expect("user.create denial");
    assert_eq!(
        admin_denial.caller_kind,
        flakeradar_core::auth::CallerKind::User
    );
    let _ = (admin_cookie, one);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test drives Origin, MCP errors and credential precedence together"
)]
async fn cookie_origin_mcp_error_and_credential_precedence_rules() {
    let db = TestDb::new().await.expect("a test database");
    let admin = seed_user(&db, "root", AccessLevel::Admin, true, &[]).await;
    let admin_cookie = cookie(&db, admin.id).await;
    let read_token = seed_token(&db, "read", AccessLevel::Read, &["acme/one"]).await;
    let all_token = seed_token(&db, "all", AccessLevel::Read, &[]).await;
    let app = app_at(&db);
    let create_body = json!({"username": "made", "password": PASSWORD, "access_level": "read", "all_repos": true, "repos": []});

    // A cross-origin or mismatched-Host cookie write is refused.
    for headers in [
        vec![
            ("cookie", admin_cookie.as_str()),
            ("origin", "http://evil.example"),
            ("host", "localhost:5173"),
        ],
        vec![
            ("cookie", admin_cookie.as_str()),
            ("origin", "http://localhost:5173"),
            ("host", "other.example"),
        ],
    ] {
        let reply = send_json(
            &app,
            Method::POST,
            "/api/admin/users",
            &headers,
            Some(create_body.clone()),
        )
        .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{headers:?}");
    }
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &[
            ("cookie", admin_cookie.as_str()),
            ("origin", "http://localhost:5173"),
            ("host", "localhost:5173"),
        ],
        Some(create_body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());

    // MCP takes only OAuth access tokens: a session cookie opens nothing there,
    // whatever its Origin says.
    let meta = mcp_meta();
    let body =
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"_meta": meta}});
    for origin in ["http://evil.example", "http://localhost:5173"] {
        let reply = mcp_post(
            &app,
            &body,
            &[("cookie", admin_cookie.as_str()), ("origin", origin)],
        )
        .await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text());
        assert_eq!(reply.header("www-authenticate").as_deref(), Some("Bearer"));
    }

    // A bad or empty API key never falls back to a valid cookie.
    for key in ["wrong", ""] {
        let reply = send_json(
            &app,
            Method::GET,
            "/api/admin/users",
            &[("x-api-key", key), ("cookie", admin_cookie.as_str())],
            None,
        )
        .await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "key={key:?}");
    }
    // When two tokens are sent the API-key token wins (least privilege).
    let one = make_project().repo("acme/one").create(&db).await;
    let _ = one;
    let reply = send_json(
        &app,
        Method::GET,
        "/api/repos",
        &[
            ("x-api-key", read_token.as_str()),
            ("authorization", &format!("Bearer {all_token}")),
        ],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(!reply.text().contains("acme/two"));

    // Closed database on MCP returns 500, not a masked 401.
    let pool = db.connection().clone();
    let state = AppState::new(
        pool.clone(),
        Arc::new(settings(&[("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL)])),
    )
    .expect("state");
    let closed = build_app(state);
    pool.close().await.expect("pool closes");
    let reply = mcp_post(
        &closed,
        &body,
        &[("authorization", &format!("Bearer {all_token}"))],
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        reply.text()
    );
}

#[test]
fn password_and_request_debug_output_never_prints_the_password() {
    let new = NewUser {
        username: "alice".to_owned(),
        password: "super-secret-pw-1!".to_owned(),
        access_level: AccessLevel::Read,
        all_repos: true,
        repos: Vec::new(),
        must_change_password: false,
        created_by: "test".to_owned(),
    };
    let printed = format!("{new:?}");
    assert!(!printed.contains("super-secret-pw-1!"), "{printed}");
    assert!(printed.contains("<redacted>"), "{printed}");
    let create = CreateUserBody {
        username: "alice".to_owned(),
        password: Some("super-secret-pw-1!".to_owned()),
        access_level: AccessLevel::Read,
        all_repos: true,
        repos: Vec::new(),
    };
    let printed = format!("{create:?}");
    assert!(!printed.contains("super-secret-pw-1!"), "{printed}");
    assert!(printed.contains("<redacted>"), "{printed}");
    let reset = ResetPasswordBody {
        new_password: "super-secret-pw-1!".to_owned(),
    };
    let printed = format!("{reset:?}");
    assert!(!printed.contains("super-secret-pw-1!"), "{printed}");
    assert!(printed.contains("<redacted>"), "{printed}");
    // The password policy bounds the input Argon2 sees.
    assert_eq!(
        flakeradar_core::auth::validate_password(&"a".repeat(1025)),
        Err(flakeradar_core::auth::PasswordError::TooLong)
    );
}

#[tokio::test]
async fn concurrent_admin_demotions_leave_one_active_admin() {
    let db = TestDb::new().await.expect("a test database");
    let one = seed_user(&db, "admin-one", AccessLevel::Admin, true, &[]).await;
    let two = seed_user(&db, "admin-two", AccessLevel::Admin, true, &[]).await;
    let patch = flakeradar_db::auth::UserPatch {
        access_level: Some(AccessLevel::Read),
        all_repos: Some(false),
        repos: Some(vec!["acme/one".to_owned()]),
    };
    let caller = Caller::cli();
    let now = instant();
    let (left, right) = tokio::join!(
        db_auth::update_user(db.connection(), one.id, &patch, &caller, None, now),
        db_auth::update_user(db.connection(), two.id, &patch, &caller, None, now)
    );
    let successes = usize::from(left.is_ok()) + usize::from(right.is_ok());
    let conflicts = [left.as_ref(), right.as_ref()]
        .into_iter()
        .filter(|result| matches!(result, Err(AuthError::Conflict(_))))
        .count();
    assert_eq!(successes, 1, "left={left:?} right={right:?}");
    assert_eq!(conflicts, 1, "left={left:?} right={right:?}");
    let (users, _) = db_auth::list_users(db.connection(), 10, 0, instant())
        .await
        .expect("users");
    let active_admins = users
        .iter()
        .filter(|user| user.access_level == AccessLevel::Admin && user.disabled_at.is_none())
        .count();
    assert_eq!(active_admins, 1);
}

#[tokio::test]
async fn rotating_an_expired_token_issues_a_secret_that_stays_expired() {
    let db = TestDb::new().await.expect("a test database");
    let created = db_auth::create_token(
        db.connection(),
        &NewToken {
            name: "expired".to_owned(),
            access_level: AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
            expires_at: Some((instant() - chrono::Duration::days(1)).with_timezone(&chrono::Utc)),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("expired token");
    assert_eq!(
        created.token.status,
        flakeradar_core::auth::TokenStatus::Expired
    );
    let rotated = db_auth::rotate_token(
        db.connection(),
        created.token.id,
        0,
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("an expired token rotates, and its expiry still applies");
    assert_eq!(
        rotated.token.status,
        flakeradar_core::auth::TokenStatus::Expired
    );
    assert!(
        db_auth::resolve_token(db.connection(), &rotated.secret, instant())
            .await
            .expect("lookup")
            .is_none(),
        "an expired token's rotated secret is still expired"
    );
}

#[tokio::test]
async fn rotating_with_no_overlap_ends_every_earlier_secret() {
    let db = TestDb::new().await.expect("a test database");
    let created = db_auth::create_token(
        db.connection(),
        &NewToken {
            name: "ci".to_owned(),
            access_level: AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
            expires_at: None,
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("the token is created");
    let first = created.secret;
    let second = db_auth::rotate_token(
        db.connection(),
        created.token.id,
        7 * 24 * 60 * 60,
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("the first rotation runs")
    .secret;
    let third = db_auth::rotate_token(
        db.connection(),
        created.token.id,
        0,
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("the second rotation runs")
    .secret;
    for (label, secret) in [("first", &first), ("second", &second)] {
        assert!(
            db_auth::resolve_token(db.connection(), secret, instant())
                .await
                .expect("the lookup runs")
                .is_none(),
            "the {label} secret is ended by the no-overlap rotation"
        );
    }
    let app = app_at(&db);
    for secret in [&first, &second] {
        let reply = send_json(
            &app,
            Method::GET,
            "/api/repos",
            &[("x-api-key", secret)],
            None,
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::UNAUTHORIZED,
            "an ended secret answers 401: {}",
            reply.text()
        );
    }
    let reply = send_json(
        &app,
        Method::GET,
        "/api/repos",
        &[("x-api-key", &third)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
}

#[tokio::test]
async fn a_session_cookie_works_behind_a_basic_auth_proxy_but_a_wrong_bearer_fails() {
    let db = TestDb::new().await.expect("a test database");
    let user = seed_user(&db, "ada", AccessLevel::Read, true, &[]).await;
    let session = cookie(&db, user.id).await;
    let app = app_at(&db);

    let reply = send_json(
        &app,
        Method::GET,
        "/api/repos",
        &[
            ("cookie", session.as_str()),
            ("authorization", "Basic dXNlcjpwYXNz"),
        ],
        None,
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::OK,
        "non-Bearer schemes are ignored: {}",
        reply.text()
    );

    for scheme in ["Basic dXNlcjpwYXNz", "Digest username=\"ada\"", "Basic"] {
        let reply = send_json(
            &app,
            Method::GET,
            "/api/repos",
            &[("cookie", session.as_str()), ("authorization", scheme)],
            None,
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{scheme}");
    }

    let reply = send_json(
        &app,
        Method::GET,
        "/api/repos",
        &[
            ("cookie", session.as_str()),
            ("authorization", "Bearer wrong-token"),
        ],
        None,
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNAUTHORIZED,
        "a wrong Bearer still fails: {}",
        reply.text()
    );
    let reply = send_json(
        &app,
        Method::GET,
        "/api/repos",
        &[("cookie", session.as_str()), ("authorization", "Bearer")],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text());

    // A non-Bearer Authorization header must not turn a cookie request into a
    // token request and skip the forced-password-change gate.
    let forced = db_auth::create_user(
        db.connection(),
        &NewUser {
            username: "forced".to_owned(),
            password: PASSWORD.to_owned(),
            access_level: AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
            must_change_password: true,
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("the forced User is created");
    let forced_cookie = cookie(&db, forced.id).await;
    let reply = send_json(
        &app,
        Method::GET,
        "/api/tests",
        &[
            ("cookie", forced_cookie.as_str()),
            ("authorization", "Basic dXNlcjpwYXNz"),
        ],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text());
    assert_eq!(reply.json()["code"], "password_change_required");
}

#[tokio::test]
async fn a_password_over_the_byte_maximum_is_refused_when_created() {
    let db = TestDb::new().await.expect("a test database");
    let admin = seed_user(&db, "root", AccessLevel::Admin, true, &[]).await;
    let admin_cookie = cookie(&db, admin.id).await;
    let app = app_at(&db);
    let headers = [
        ("cookie", admin_cookie.as_str()),
        ("origin", "http://localhost:5173"),
        ("host", "localhost:5173"),
    ];
    let over = format!("{}1!", "é".repeat(512));
    assert!(over.chars().count() <= 1024 && over.len() > 1024);
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &headers,
        Some(json!({
            "username": "bob",
            "password": over,
            "access_level": "read",
            "all_repos": true,
            "repos": []
        })),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );

    let exact = format!("{}1!", "é".repeat(511));
    assert_eq!(exact.len(), 1024);
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &headers,
        Some(json!({
            "username": "carol",
            "password": exact,
            "access_level": "read",
            "all_repos": true,
            "repos": []
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
}

#[tokio::test]
async fn demoting_an_admin_without_a_scope_answers_400_with_a_clear_message() {
    let db = TestDb::new().await.expect("a test database");
    let root = seed_user(&db, "root", AccessLevel::Admin, true, &[]).await;
    let target = seed_user(&db, "target", AccessLevel::Admin, true, &[]).await;
    let root_cookie = cookie(&db, root.id).await;
    let app = app_at(&db);
    let headers = [
        ("cookie", root_cookie.as_str()),
        ("origin", "http://localhost:5173"),
        ("host", "localhost:5173"),
    ];
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{}", target.id),
        &headers,
        Some(json!({"access_level": "read"})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text());
    let detail = reply.json()["detail"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(detail.contains("Scope"), "{detail}");
    assert!(
        detail.contains("all_repos") && detail.contains("repos"),
        "the message names the fields that carry a Scope: {detail}"
    );
    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/users/{}", target.id),
        &[("cookie", root_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.json()["access_level"], "admin");

    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{}", target.id),
        &headers,
        Some(json!({"access_level": "read", "all_repos": false, "repos": ["acme/app"]})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["access_level"], "read");
    assert_eq!(reply.json()["all_repos"], false);
    assert_eq!(reply.json()["repos"], json!(["acme/app"]));
}

#[tokio::test]
async fn a_cookie_write_with_no_usable_origin_or_session_is_refused() {
    let db = TestDb::new().await.expect("a test database");
    let admin = seed_user(&db, "root", AccessLevel::Admin, true, &[]).await;
    let admin_cookie = cookie(&db, admin.id).await;
    let (cookie_name, _) = admin_cookie.split_once('=').expect("a name and a value");
    let empty_cookie = format!("{cookie_name}=");
    let app = app_at(&db);
    let body = json!({"username": "made", "password": PASSWORD, "access_level": "read", "all_repos": true, "repos": []});

    // A sandboxed or privacy-stripped page sends `null`; neither it nor a blank
    // Origin names this server, whatever the Host says.
    for origin in ["null", ""] {
        let headers = [
            ("cookie", admin_cookie.as_str()),
            ("origin", origin),
            ("host", "localhost:5173"),
        ];
        let reply = send_json(
            &app,
            Method::POST,
            "/api/admin/users",
            &headers,
            Some(body.clone()),
        )
        .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "origin={origin:?}");
    }

    // A session cookie with no value is no credential.
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/users",
        &[("cookie", empty_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text());

    let users = send_json(
        &app,
        Method::GET,
        "/api/admin/users",
        &[("cookie", admin_cookie.as_str())],
        None,
    )
    .await;
    assert!(
        !users.text().contains("made"),
        "no refused write made a User"
    );
}
