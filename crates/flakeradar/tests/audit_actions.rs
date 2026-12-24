//! Every PR 1 Audit action and read area is produced and visible in the Audit
//! log, including anonymous read counts.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when an Audit action is missing"
)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_db::audit::{self, AuditFilter};
use flakeradar_db::auth::{self as db_auth, NewToken, NewUser};
use flakeradar_test_support::{
    FixedClock, MCP_PUBLIC_URL, Reply, TestDb, ensure_test_default_tracker, make_job, make_junit,
    make_pipeline, make_project, make_report, make_run, make_test_case, mcp_call, mcp_sign_in,
    post, send, settings,
};
use sea_orm::ConnectionTrait as _;
use serde_json::{Value, json};

const PASSWORD: &str = "correct-horse-1!";

fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("a fixed instant")
}

fn app(db: &TestDb) -> Router {
    app_with(db, &[])
}

fn app_with(db: &TestDb, values: &[(&str, &str)]) -> Router {
    let state = AppState::new(db.connection().clone(), Arc::new(settings(values)))
        .expect("app state")
        .with_clock(Arc::new(FixedClock::new(instant())));
    build_app(state)
}

async fn seed_user(
    db: &TestDb,
    username: &str,
    access: AccessLevel,
    all_repos: bool,
    repos: &[&str],
) -> flakeradar_core::auth::UserOut {
    db_auth::create_user(
        db.connection(),
        &NewUser {
            username: username.to_owned(),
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

async fn seed_session(db: &TestDb, user_id: i64) -> String {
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

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture drives every audited write route in order"
)]
async fn every_write_action_records_an_audit_entry() {
    let db = TestDb::new().await.expect("a test database");
    ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let one = make_project()
        .repo("acme/one")
        .project("default")
        .create(&db)
        .await;
    let test = make_test_case(&one).name("one").create(&db).await;
    let pipeline = make_pipeline()
        .repo("acme/one")
        .name("ci")
        .create(&db)
        .await;
    let job = make_job(&pipeline).name("one").create(&db).await;
    let report_retry = make_report(&one, one.repo_id)
        .commit_sha("retry")
        .status("failed")
        .create(&db)
        .await;
    let report_delete = make_report(&one, one.repo_id)
        .commit_sha("delete")
        .status("failed")
        .create(&db)
        .await;
    let admin = seed_user(&db, "root", AccessLevel::Admin, true, &[]).await;
    let admin_cookie = seed_session(&db, admin.id).await;
    let write_token = seed_token(&db, "write", AccessLevel::Write, &["acme/one"]).await;
    let app = app(&db);
    let admin_headers = [
        ("cookie", admin_cookie.as_str()),
        ("origin", "http://localhost:5173"),
        ("host", "localhost:5173"),
    ];

    // Users.
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &admin_headers,
        Some(json!({"username": "target", "password": PASSWORD, "access_level": "read", "all_repos": true, "repos": []})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let target = reply.json()["id"].as_i64().expect("id");
    for (method, uri, body) in [
        (
            Method::PATCH,
            format!("/api/admin/users/{target}"),
            Some(json!({"repos": ["acme/one"]})),
        ),
        (
            Method::POST,
            format!("/api/admin/users/{target}/disable"),
            None,
        ),
        (
            Method::POST,
            format!("/api/admin/users/{target}/enable"),
            None,
        ),
        (
            Method::POST,
            format!("/api/admin/users/{target}/password"),
            Some(json!({"new_password": PASSWORD})),
        ),
        (Method::DELETE, format!("/api/admin/users/{target}"), None),
    ] {
        let reply = send_json(&app, method, &uri, &admin_headers, body).await;
        assert!(
            !matches!(
                reply.status,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ),
            "{uri}: {} {}",
            reply.status,
            reply.text()
        );
    }

    // Tokens.
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/tokens",
        &admin_headers,
        Some(json!({"name": "managed", "access_level": "read", "all_repos": true, "repos": []})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let token = reply.json()["token"]["id"].as_i64().expect("id");
    for (method, uri, body) in [
        (
            Method::PATCH,
            format!("/api/admin/tokens/{token}"),
            Some(json!({"name": "renamed"})),
        ),
        (
            Method::POST,
            format!("/api/admin/tokens/{token}/rotate"),
            Some(json!({})),
        ),
        (
            Method::POST,
            format!("/api/admin/tokens/{token}/revoke"),
            None,
        ),
        (Method::GET, "/api/admin/audit.csv".to_owned(), None),
    ] {
        let reply = send_json(&app, method, &uri, &admin_headers, body).await;
        assert!(
            !matches!(
                reply.status,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ),
            "{uri}: {} {}",
            reply.status,
            reply.text()
        );
    }

    // Uploads, Report retry and delete.
    let reply = post(
        &app,
        "/api/ingest?repo=acme/one&commit_sha=abc&project=default",
        &[
            ("x-api-key", write_token.as_str()),
            ("content-type", "application/xml"),
        ],
        make_junit(&[("t1", "passed")]),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/reports/{}/retry", report_retry.id),
        &[("x-api-key", write_token.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let reply = send_json(
        &app,
        Method::DELETE,
        &format!("/api/reports/{}", report_delete.id),
        &[("x-api-key", write_token.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());

    // Test and Job decisions, set and cleared.
    for (method_path, body) in [
        (
            format!("/api/tests/{}/quarantine", test.id),
            (true, json!({"quarantined": true, "reason": "owned"})),
        ),
        (
            format!("/api/tests/{}/acknowledge", test.id),
            (true, json!({"acknowledged": true, "days": 3})),
        ),
        (
            format!("/api/jobs/{}/acknowledge", job.id),
            (true, json!({"acknowledged": true, "days": 3})),
        ),
    ] {
        let reply = send_json(
            &app,
            Method::POST,
            &method_path,
            &admin_headers,
            Some(body.1),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::OK,
            "{method_path}: {}",
            reply.text()
        );
        let _ = body.0;
    }
    for (path, body) in [
        (
            format!("/api/tests/{}/quarantine", test.id),
            json!({"quarantined": false}),
        ),
        (
            format!("/api/tests/{}/acknowledge", test.id),
            json!({"acknowledged": false}),
        ),
        (
            format!("/api/jobs/{}/acknowledge", job.id),
            json!({"acknowledged": false}),
        ),
    ] {
        let reply = send_json(&app, Method::POST, &path, &admin_headers, Some(body)).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.text());
    }

    // Issue link and unlink.
    let reply = send_json(
        &app,
        Method::PUT,
        &format!("/api/tests/{}/issue", test.id),
        &[
            ("x-api-key", write_token.as_str()),
            ("content-type", "application/json"),
        ],
        Some(json!({"number": 12})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let reply = send_json(
        &app,
        Method::DELETE,
        &format!("/api/tests/{}/issue", test.id),
        &[("x-api-key", write_token.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());

    // Repo and Project deletes.
    make_project()
        .repo("acme/removable")
        .project("default")
        .create(&db)
        .await;
    let reply = send_json(
        &app,
        Method::DELETE,
        "/api/repos?repo=acme%2Fremovable",
        &admin_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    make_project()
        .repo("acme/projectdel")
        .project("backend")
        .create(&db)
        .await;
    let reply = send_json(
        &app,
        Method::DELETE,
        "/api/repos/projects/backend?repo=acme%2Fprojectdel",
        &admin_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());

    let (events, _) = audit::list_events(db.connection(), &AuditFilter::default(), 500, 0)
        .await
        .expect("audit query");
    for action in [
        "user.create",
        "user.update",
        "user.disable",
        "user.enable",
        "user.delete",
        "password.reset",
        "token.create",
        "token.update",
        "token.rotate",
        "token.revoke",
        "audit.export",
        "report.upload",
        "report.retry",
        "report.delete",
        "test.quarantine",
        "test.unquarantine",
        "test.acknowledge",
        "test.unacknowledge",
        "job.acknowledge",
        "job.unacknowledge",
        "issue.link",
        "issue.unlink",
        "repo.delete",
        "project.delete",
    ] {
        assert!(
            events
                .iter()
                .any(|event| event.action == action && event.outcome.as_str() == "ok"),
            "missing Audit action {action}"
        );
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture drives every read route and the callers its counts name"
)]
async fn every_read_area_records_a_read_count_for_its_caller() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/one")
        .project("default")
        .create(&db)
        .await;
    make_test_case(&project).name("one").create(&db).await;
    make_run(&project).ci_run_id("run-one").create(&db).await;
    let read_token = seed_token(&db, "read", AccessLevel::Read, &["acme/one"]).await;
    let all_token = seed_token(&db, "all", AccessLevel::Read, &[]).await;
    let app = app(&db);
    let headers = [("x-api-key", read_token.as_str())];
    for uri in [
        "/api/repos",
        "/api/tests",
        "/api/summary?repo=acme/one",
        "/api/jobs",
        "/api/reports",
        "/api/reports/summary",
        "/api/ci-runs/run-one/failures?repo=acme/one",
    ] {
        let reply = send_json(&app, Method::GET, uri, &headers, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{uri}: {}", reply.text());
    }
    let reply = send_json(
        &app,
        Method::GET,
        "/api/quarantine?repo=acme/one&project=default",
        &headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    // Metrics records the all-Repos caller's read.
    let reply = send_json(
        &app,
        Method::GET,
        "/metrics",
        &[("x-api-key", all_token.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    // MCP records a read under the signed-in User and client.
    let mcp_app = flakeradar_test_support::app(&db, &[("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL)]);
    let signed = mcp_sign_in(&mcp_app, &db, "agent", AccessLevel::Read, &[]).await;
    let reply = mcp_call(
        &mcp_app,
        &signed.access_token,
        "tools/call",
        Some("list_repos"),
        json!({"name": "list_repos", "arguments": {}}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    // API tokens are not accepted on MCP, so that attempt records no read.
    let reply = mcp_call(
        &app,
        &all_token,
        "tools/call",
        Some("list_repos"),
        json!({"name": "list_repos", "arguments": {}}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);

    let (reads, _) = audit::list_reads(db.connection(), &AuditFilter::default(), 500, 0)
        .await
        .expect("reads query");
    let actions: Vec<&str> = reads.iter().map(|row| row.action.as_str()).collect();
    for action in [
        "read.repos",
        "read.tests",
        "read.jobs",
        "read.reports",
        "read.ci_runs",
        "read.quarantine",
        "read.summary",
        "read.metrics",
        "read.mcp",
    ] {
        assert!(
            actions.contains(&action),
            "missing read action {action}: {actions:?}"
        );
    }
    let metrics = reads
        .iter()
        .find(|row| row.action == "read.metrics")
        .expect("metrics row");
    assert_eq!(metrics.caller_kind.as_str(), "api_token");
    assert_eq!(metrics.caller_name, "all");
    let mcp = reads
        .iter()
        .find(|row| row.action == "read.mcp")
        .expect("mcp row");
    assert_eq!(mcp.caller_kind.as_str(), "user");
    assert_eq!(mcp.caller_name, "agent");
    assert!(
        !reads
            .iter()
            .any(|row| row.caller_kind.as_str() == "anonymous"),
        "no read is recorded under the anonymous Caller"
    );
    let _ = (make_project, &db_url(&db));
}

fn db_url(db: &TestDb) -> String {
    db.url().to_owned()
}

#[tokio::test]
async fn audit_csv_streams_multiple_keyset_pages_without_a_count() {
    let db = TestDb::new().await.expect("a test database");
    let admin = seed_user(&db, "root", AccessLevel::Admin, true, &[]).await;
    let admin_cookie = seed_session(&db, admin.id).await;
    // The export records its own audit.export entry before streaming, so 499
    // pre-existing entries make exactly two pages: 500 then empty.
    db.connection()
        .execute_unprepared(
            "INSERT INTO audit_events (at, caller_kind, caller_name, action, outcome) \
             SELECT now(), 'system', 'system', 'test.csv', 'ok' FROM generate_series(1, 498)",
        )
        .await
        .expect("fixture events");
    let app = app(&db);
    let headers = [
        ("cookie", admin_cookie.as_str()),
        ("origin", "http://localhost:5173"),
        ("host", "localhost:5173"),
    ];
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/audit.csv?limit=1&offset=9",
        &headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(
        reply.text().lines().count(),
        501,
        "header plus all 500 events"
    );
}

#[tokio::test]
async fn an_audit_csv_stream_failure_ends_the_body_with_an_error() {
    use tower::ServiceExt as _;

    let db = TestDb::new().await.expect("a test database");
    let admin = seed_user(&db, "root", AccessLevel::Admin, true, &[]).await;
    let admin_cookie = seed_session(&db, admin.id).await;
    let app = app(&db);
    let request = Request::builder()
        .method(Method::GET)
        .uri("/api/admin/audit.csv")
        .header("cookie", &admin_cookie)
        .header("origin", "http://localhost:5173")
        .header("host", "localhost:5173")
        .body(Body::empty())
        .expect("the request builds");
    let response = app
        .clone()
        .oneshot(request)
        .await
        .expect("the route answers");
    assert_eq!(response.status(), StatusCode::OK);
    db.connection()
        .execute_unprepared("ALTER TABLE audit_events RENAME TO audit_events_hidden")
        .await
        .expect("the Audit table is hidden");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
    assert!(
        body.is_err(),
        "a stream whose next page fails is a body error, not a silent end"
    );
}
