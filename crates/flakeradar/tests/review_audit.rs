//! What the Audit log says about changes, reads and sign-ins.

// Rust guideline compliant 2026-07-21

#![expect(clippy::expect_used, reason = "a test fails loudly")]

use axum::Router;
use axum::http::{Method, StatusCode};
use flakeradar_core::auth::AccessLevel;
use flakeradar_test_support::{
    MCP_PUBLIC_URL, Reply, TestDb, app, make_project, make_test_case, mcp_call, mcp_sign_in,
    request_with_headers, send, sign_in,
};
use sea_orm::ConnectionTrait as _;
use serde_json::{Value, json};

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

async fn write(app: &Router, method: Method, uri: &str, cookie: &str, body: Value) -> Reply {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "localhost")
        .header("origin", "http://localhost")
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .expect("the request builds");
    let reply = send(app, request).await;
    assert!(reply.status.is_success(), "{uri}: {}", reply.text());
    reply
}

#[tokio::test]
async fn changes_to_users_and_tokens_say_what_changed_and_to_whom() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &[]);
    let admin = sign_in(&db, AccessLevel::Admin, None).cookie;

    let new = json!({"username": "ada", "password": "correct-horse-1!",
        "access_level": "read", "all_repos": false, "repos": ["acme/app"]});
    let user = write(&app, Method::POST, "/api/admin/users", &admin, new).await;
    let user = format!("/api/admin/users/{}", user.json()["id"]);
    let patch = json!({"access_level": "admin"});
    let _ = write(&app, Method::PATCH, &user, &admin, patch).await;
    let _ = write(&app, Method::DELETE, &user, &admin, json!({})).await;

    let token = json!({"name": "ci", "access_level": "read", "all_repos": false,
        "repos": ["acme/app"]});
    let token = write(&app, Method::POST, "/api/admin/tokens", &admin, token).await;
    let token = format!("/api/admin/tokens/{}", token.json()["token"]["id"]);
    let patch = json!({"access_level": "write", "all_repos": true, "name": "ci2",
        "expires_at": "2030-01-02T00:00:00Z"});
    let _ = write(&app, Method::PATCH, &token, &admin, patch).await;
    let rotate = format!("{token}/rotate");
    let _ = write(
        &app,
        Method::POST,
        &rotate,
        &admin,
        json!({"overlap_seconds": 60}),
    )
    .await;
    let _ = write(
        &app,
        Method::POST,
        &format!("{token}/revoke"),
        &admin,
        json!({}),
    )
    .await;

    for (action, holds) in [
        (
            "user.create",
            r#"{"name":"ada","access_level":"read","all_repos":false,"repos":["acme/app"]}"#,
        ),
        (
            "user.update",
            r#"{"name":"ada","old":{"access_level":"read","repos":["acme/app"]},
                "new":{"access_level":"admin","all_repos":true}}"#,
        ),
        ("user.delete", r#"{"name":"ada"}"#),
        (
            "token.create",
            r#"{"name":"ci","access_level":"read","repos":["acme/app"]}"#,
        ),
        (
            "token.update",
            r#"{"name":"ci2","old":{"name":"ci","access_level":"read","all_repos":false},
                "new":{"name":"ci2","access_level":"write","all_repos":true,
                       "expires_at":"2030-01-02T00:00:00Z"}}"#,
        ),
        ("token.rotate", r#"{"name":"ci2","overlap_seconds":60}"#),
        ("token.revoke", r#"{"name":"ci2"}"#),
    ] {
        let entry = format!(
            "audit_events WHERE action = '{action}' AND caller_kind = 'user' \
             AND detail @> '{holds}'::jsonb"
        );
        assert_eq!(count(&db, &entry).await, 1, "{action}");
    }
    assert_eq!(
        count(
            &db,
            "audit_events WHERE detail::text ILIKE '%correct-horse%'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn reads_are_counted_under_the_stored_repo_name() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().repo("acme/app").create(&db).await;
    let test = make_test_case(&project).create(&db).await;
    let _ = make_project().repo("acme/other").create(&db).await;
    let app = app(&db, &[("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL)]);
    let reader = sign_in(&db, AccessLevel::Read, Some(&["acme/app"]));

    for repo in ["ACME/App", "acme/other", "acme/invented", "not%20a%20repo"] {
        for path in ["tests", "summary", "jobs", "jobs/summary", "quarantine"] {
            let uri = format!("/api/{path}?repo={repo}");
            let headers = [("cookie", reader.cookie.as_str())];
            let _ = request_with_headers(&app, Method::GET, &uri, &headers).await;
        }
    }
    assert_eq!(
        count(
            &db,
            "audit_read_counts WHERE repo IS NOT NULL AND repo <> 'acme/app'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &db,
            "audit_read_counts, generate_series(1, count) WHERE repo = 'acme/app'"
        )
        .await,
        5
    );

    let client = mcp_sign_in(&app, &db, "agent", AccessLevel::Write, &[]).await;
    let calls = [
        ("search_tests", json!({"repo": "Acme/APP", "query": "x"})),
        ("get_test", json!({"test_id": test.id})),
        ("top_flaky_tests", json!({"repo": "acme/invented"})),
    ];
    for (name, arguments) in calls {
        let params = json!({"name": name, "arguments": arguments});
        let reply = mcp_call(&app, &client.access_token, "tools/call", Some(name), params).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    }
    let row = "audit_read_counts WHERE action = 'read.mcp' AND repo = 'acme/app' AND count = 2";
    assert_eq!(count(&db, row).await, 1, "both reads of acme/app");
    assert_eq!(
        count(&db, "audit_read_counts WHERE repo = 'acme/invented'").await,
        0
    );
}

#[tokio::test]
async fn a_refused_mcp_write_skips_the_repo_lookup_and_names_the_target() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().repo("acme/app").create(&db).await;
    let test = make_test_case(&project).create(&db).await;
    let app = app(&db, &[("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL)]);
    let client = mcp_sign_in(&app, &db, "agent", AccessLevel::Read, &[]).await;

    let params = json!({"name": "link_issue", "arguments": {"test_id": test.id, "number": 1}});
    let _ = mcp_call(
        &app,
        &client.access_token,
        "tools/call",
        Some("link_issue"),
        params,
    )
    .await;

    let entry = format!(
        "audit_events WHERE action = 'issue.link' AND outcome = 'denied' \
         AND repo IS NULL AND target = 'test:{}'",
        test.id
    );
    assert_eq!(count(&db, &entry).await, 1);
}
