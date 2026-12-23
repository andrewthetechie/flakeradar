//! Scope requests: naming Repos narrows a User or token, and contradictions are
//! refused instead of ignored.

// Rust guideline compliant 2026-07-21

#![expect(clippy::expect_used, reason = "a test fails loudly")]

use axum::Router;
use axum::http::{Method, StatusCode};
use flakeradar_core::auth::AccessLevel;
use flakeradar_test_support::{Reply, TestDb, app, send, sign_in};
use sea_orm::ConnectionTrait as _;
use serde_json::{Value, json};

async fn count(db: &TestDb, filter: &str) -> i64 {
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!("SELECT count(*) AS total FROM audit_events WHERE {filter}"),
        ))
        .await
        .expect("the count runs")
        .expect("one row");
    row.try_get("", "total").expect("a total")
}

async fn send_json(app: &Router, method: Method, uri: &str, cookie: &str, body: Value) -> Reply {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "localhost")
        .header("origin", "http://localhost")
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .expect("the request builds");
    send(app, request).await
}

fn assert_contradiction(reply: &Reply) {
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    let detail = reply
        .json()
        .get("detail")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert!(
        detail.contains("all_repos") && detail.contains("repos"),
        "the message names the fields: {detail}"
    );
}

#[tokio::test]
async fn a_repo_list_without_all_repos_limits_a_user_and_token_on_create() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &[]);
    let admin = sign_in(&db, AccessLevel::Admin, None).cookie;

    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &admin,
        json!({
            "username": "narrow-user",
            "password": "correct-horse-1!",
            "access_level": "read",
            "repos": ["acme/app"]
        }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    assert_eq!(reply.json()["all_repos"], false);
    assert_eq!(reply.json()["repos"], json!(["acme/app"]));

    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/tokens",
        &admin,
        json!({
            "name": "narrow-token",
            "access_level": "read",
            "repos": ["acme/app"],
            "expires_at": null
        }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    assert_eq!(reply.json()["token"]["all_repos"], false);
    assert_eq!(reply.json()["token"]["repos"], json!(["acme/app"]));

    for (action, holds) in [
        (
            "user.create",
            r#"{"name":"narrow-user","access_level":"read","all_repos":false,"repos":["acme/app"]}"#,
        ),
        (
            "token.create",
            r#"{"name":"narrow-token","access_level":"read","all_repos":false,"repos":["acme/app"]}"#,
        ),
    ] {
        let filter = format!("action = '{action}' AND detail @> '{holds}'::jsonb");
        assert_eq!(count(&db, &filter).await, 1, "{action} {holds}");
    }
}

#[tokio::test]
async fn a_repo_list_without_all_repos_narrows_on_user_token_and_admin_patch() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &[]);
    let admin = sign_in(&db, AccessLevel::Admin, None).cookie;

    let wide_user = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &admin,
        json!({
            "username": "wide-user",
            "password": "correct-horse-1!",
            "access_level": "read",
            "all_repos": true,
            "repos": []
        }),
    )
    .await
    .json();
    let wide_user_id = wide_user["id"].as_i64().expect("an id");
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{wide_user_id}"),
        &admin,
        json!({"repos": ["acme/other"]}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["all_repos"], false);
    assert_eq!(reply.json()["repos"], json!(["acme/other"]));

    let wide_token = send_json(
        &app,
        Method::POST,
        "/api/admin/tokens",
        &admin,
        json!({
            "name": "wide-token",
            "access_level": "read",
            "all_repos": true,
            "repos": [],
            "expires_at": null
        }),
    )
    .await
    .json();
    let wide_token_id = wide_token["token"]["id"].as_i64().expect("an id");
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/tokens/{wide_token_id}"),
        &admin,
        json!({"repos": ["acme/other"]}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["all_repos"], false);
    assert_eq!(reply.json()["repos"], json!(["acme/other"]));

    for (action, holds) in [
        (
            "user.update",
            r#"{"name":"wide-user","new":{"access_level":"read","all_repos":false,"repos":["acme/other"]}}"#,
        ),
        (
            "token.update",
            r#"{"name":"wide-token","new":{"name":"wide-token","access_level":"read","all_repos":false,"repos":["acme/other"]}}"#,
        ),
    ] {
        let filter = format!("action = '{action}' AND detail @> '{holds}'::jsonb");
        assert_eq!(count(&db, &filter).await, 1, "{action} {holds}");
    }
}

#[tokio::test]
async fn demoting_an_admin_with_only_repos_narrows_it_and_is_audited() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &[]);
    let admin = sign_in(&db, AccessLevel::Admin, None).cookie;

    let root = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &admin,
        json!({
            "username": "root2",
            "password": "correct-horse-1!",
            "access_level": "admin",
            "all_repos": true,
            "repos": []
        }),
    )
    .await
    .json();
    let root_id = root["id"].as_i64().expect("an id");
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{root_id}"),
        &admin,
        json!({"access_level": "read", "repos": ["acme/app"]}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["access_level"], "read");
    assert_eq!(reply.json()["all_repos"], false);
    assert_eq!(reply.json()["repos"], json!(["acme/app"]));

    let holds =
        r#"{"name":"root2","new":{"access_level":"read","all_repos":false,"repos":["acme/app"]}}"#;
    let filter = format!("action = 'user.update' AND detail @> '{holds}'::jsonb");
    assert_eq!(count(&db, &filter).await, 1);
}

#[tokio::test]
async fn all_repos_with_a_repo_list_is_refused_on_create() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &[]);
    let admin = sign_in(&db, AccessLevel::Admin, None).cookie;

    for body in [
        json!({
            "username": "contradiction",
            "password": "correct-horse-1!",
            "access_level": "read",
            "all_repos": true,
            "repos": ["acme/app"]
        }),
        json!({
            "username": "admin-with-repos",
            "password": "correct-horse-1!",
            "access_level": "admin",
            "all_repos": true,
            "repos": ["acme/app"]
        }),
        json!({
            "username": "admin-limited",
            "password": "correct-horse-1!",
            "access_level": "admin",
            "repos": ["acme/app"]
        }),
    ] {
        let reply = send_json(&app, Method::POST, "/api/admin/users", &admin, body).await;
        assert_contradiction(&reply);
    }

    for body in [
        json!({
            "name": "contradiction",
            "access_level": "read",
            "all_repos": true,
            "repos": ["acme/app"]
        }),
        json!({
            "name": "also-contradiction",
            "access_level": "write",
            "all_repos": true,
            "repos": ["acme/app"]
        }),
    ] {
        let reply = send_json(&app, Method::POST, "/api/admin/tokens", &admin, body).await;
        assert_contradiction(&reply);
    }
}

#[tokio::test]
async fn all_repos_with_a_repo_list_is_refused_on_update() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &[]);
    let admin = sign_in(&db, AccessLevel::Admin, None).cookie;

    let user = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &admin,
        json!({
            "username": "stays-wide",
            "password": "correct-horse-1!",
            "access_level": "read",
            "all_repos": true,
            "repos": []
        }),
    )
    .await
    .json();
    let user_id = user["id"].as_i64().expect("an id");
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{user_id}"),
        &admin,
        json!({"all_repos": true, "repos": ["acme/app"]}),
    )
    .await;
    assert_contradiction(&reply);

    let token = send_json(
        &app,
        Method::POST,
        "/api/admin/tokens",
        &admin,
        json!({
            "name": "stays-wide",
            "access_level": "read",
            "all_repos": true,
            "repos": [],
            "expires_at": null
        }),
    )
    .await
    .json();
    let token_id = token["token"]["id"].as_i64().expect("an id");
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/tokens/{token_id}"),
        &admin,
        json!({"all_repos": true, "repos": ["acme/app"]}),
    )
    .await;
    assert_contradiction(&reply);

    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/users/{user_id}"),
        &admin,
        json!({}),
    )
    .await;
    assert_eq!(reply.json()["all_repos"], true);
    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/tokens/{token_id}"),
        &admin,
        json!({}),
    )
    .await;
    assert_eq!(reply.json()["all_repos"], true);
}

#[tokio::test]
async fn switching_to_all_repos_or_admin_clears_the_old_repo_list() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &[]);
    let admin = sign_in(&db, AccessLevel::Admin, None).cookie;

    let user = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &admin,
        json!({
            "username": "scoped-user",
            "password": "correct-horse-1!",
            "access_level": "read",
            "repos": ["acme/app"]
        }),
    )
    .await
    .json();
    let user_id = user["id"].as_i64().expect("an id");
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{user_id}"),
        &admin,
        json!({"all_repos": true}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["all_repos"], true);
    assert_eq!(reply.json()["repos"], json!([]));

    let promoted = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &admin,
        json!({
            "username": "scoped-admin",
            "password": "correct-horse-1!",
            "access_level": "write",
            "repos": ["acme/app"]
        }),
    )
    .await
    .json();
    let promoted_id = promoted["id"].as_i64().expect("an id");
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{promoted_id}"),
        &admin,
        json!({"access_level": "admin"}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["access_level"], "admin");
    assert_eq!(reply.json()["all_repos"], true);
    assert_eq!(reply.json()["repos"], json!([]));

    let token = send_json(
        &app,
        Method::POST,
        "/api/admin/tokens",
        &admin,
        json!({
            "name": "scoped-token",
            "access_level": "read",
            "repos": ["acme/app"],
            "expires_at": null
        }),
    )
    .await
    .json();
    let token_id = token["token"]["id"].as_i64().expect("an id");
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/tokens/{token_id}"),
        &admin,
        json!({"all_repos": true}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["all_repos"], true);
    assert_eq!(reply.json()["repos"], json!([]));
}

#[tokio::test]
async fn a_token_request_with_a_misspelled_field_is_refused() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &[]);
    let admin = sign_in(&db, AccessLevel::Admin, None).cookie;
    let body = json!({"name": "ci", "access_level": "read", "all_repos": true});
    let created = send_json(&app, Method::POST, "/api/admin/tokens", &admin, body).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let id = created.json()["token"]["id"].as_i64().expect("an id");

    let body = json!({"repo": ["acme/app"]});
    let patched = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/tokens/{id}"),
        &admin,
        body,
    )
    .await;
    assert_eq!(
        patched.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        patched.text()
    );

    let body = json!({"name": "two", "access_level": "read", "all_repos": true, "repo": []});
    let second = send_json(&app, Method::POST, "/api/admin/tokens", &admin, body).await;
    assert_eq!(
        second.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        second.text()
    );
}
