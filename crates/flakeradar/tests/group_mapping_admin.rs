//! Admin Group mapping API: access, validation, preview, save, audit and PATCH lock.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the admin API answers the wrong shape"
)]

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use chrono::Utc;
use flakeradar_core::auth::AccessLevel;
use flakeradar_db::auth as db_auth;
use flakeradar_test_support::{Reply, TestDb, send, sign_in};
use sea_orm::ConnectionTrait as _;
use serde_json::{Value, json};

const ORIGIN: &str = "http://localhost";

fn headers(cookie: &str) -> Vec<(&'static str, &str)> {
    vec![
        ("host", "localhost"),
        ("origin", ORIGIN),
        ("cookie", cookie),
    ]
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

async fn count(db: &TestDb, filter: &str) -> i64 {
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!("SELECT count(*)::bigint AS value FROM {filter}"),
        ))
        .await
        .expect("count runs")
        .expect("one row");
    row.try_get("", "value").expect("a count")
}

fn preview_body(rules: &Value) -> Value {
    json!({"rules": rules})
}

fn rule(group: &str, level: &str, all_repos: bool, repos: &[&str]) -> Value {
    json!({
        "group": group,
        "access_level": level,
        "all_repos": all_repos,
        "repos": repos,
    })
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers access, all validation rules and the preview audit rule"
)]
async fn admin_routes_require_an_admin_session_and_validate_rules() {
    let db = TestDb::new().await.expect("a test database");
    let app = flakeradar_test_support::app(&db, &[]);
    let admin = sign_in(&db, AccessLevel::Admin, None);
    let writer = sign_in(&db, AccessLevel::Write, None);

    for (method, uri, body) in [
        (Method::GET, "/api/admin/group-mappings", None),
        (
            Method::POST,
            "/api/admin/group-mappings/preview",
            Some(preview_body(&json!([]))),
        ),
        (
            Method::PUT,
            "/api/admin/group-mappings",
            Some(json!({
                "rules": [],
                "expected": {
                    "gain": 0, "lose": 0, "change": 0, "unknown_groups": 0,
                    "admins_local": 1, "admins_after": 1, "admins_unknown_groups": 0,
                    "actor_loses_access": false
                },
                "expected_before": []
            })),
        ),
    ] {
        let reply = send_json(
            &app,
            method.clone(),
            uri,
            &headers(&writer.cookie),
            body.clone(),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::FORBIDDEN,
            "{method} {uri}: {}",
            reply.text()
        );
        let reply = send_json(
            &app,
            method.clone(),
            uri,
            &[("host", "localhost"), ("x-api-key", writer.token.as_str())],
            body.clone(),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::FORBIDDEN,
            "token {method} {uri}: {}",
            reply.text()
        );
        let reply = send_json(&app, method, uri, &[("host", "localhost")], body).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }

    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/group-mappings",
        &headers(&admin.cookie),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json(), json!({"rules": []}));

    let invalid_cases = [
        (preview_body(&json!([rule("", "read", true, &[])])), "empty"),
        (
            preview_body(&json!([rule("   ", "read", true, &[])])),
            "blank",
        ),
        (
            preview_body(&json!([rule(" team", "read", true, &[])])),
            "leading space",
        ),
        (
            preview_body(&json!([rule("team ", "read", true, &[])])),
            "trailing space",
        ),
        (
            preview_body(&json!([rule("team\n", "read", true, &[])])),
            "control",
        ),
        (
            preview_body(&json!([rule("team\u{0007}x", "read", true, &[])])),
            "control inside",
        ),
        (
            preview_body(&json!([rule(&"g".repeat(256), "read", true, &[])])),
            "long",
        ),
        (
            preview_body(&json!([
                rule("team", "read", true, &[]),
                rule("team", "write", true, &[])
            ])),
            "duplicate",
        ),
        (
            preview_body(&json!([rule("team", "admin", false, &[])])),
            "admin not all repos",
        ),
        (
            preview_body(&json!([rule("team", "admin", true, &["acme/x"])])),
            "admin with repos",
        ),
        (
            preview_body(&json!([rule("team", "write", true, &["acme/x"])])),
            "contradiction",
        ),
        (
            preview_body(&json!([rule("team", "write", false, &["not-a-repo"])])),
            "bad repo",
        ),
        (
            preview_body(&json!([rule("team", "write", false, &["group/./app"])])),
            "dot part",
        ),
        (
            preview_body(&json!([rule("team", "write", false, &["group/../app"])])),
            "dot-dot part",
        ),
    ];
    for (body, label) in invalid_cases {
        let reply = send_json(
            &app,
            Method::POST,
            "/api/admin/group-mappings/preview",
            &headers(&admin.cookie),
            Some(body),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{label}: {}",
            reply.text()
        );
    }

    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/group-mappings/preview",
        &headers(&admin.cookie),
        Some(preview_body(&json!([rule(
            "team",
            "write",
            false,
            &["acme/x"]
        )]))),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let preview = reply.json();
    assert_eq!(preview["admins_after"], 1);
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action LIKE 'group_mapping%' AND outcome = 'ok'"
        )
        .await,
        0,
        "preview writes no Audit entry"
    );

    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/group-mappings/preview",
        &headers(&admin.cookie),
        Some(preview_body(&json!([rule("boss", "admin", true, &[])]))),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());

    let reply = send_json(
        &app,
        Method::PUT,
        "/api/admin/group-mappings",
        &headers(&admin.cookie),
        Some(json!({
            "rules": [],
            "expected": preview,
            "expected_before": [
                rule("team", "read", true, &[]),
                rule("team", "write", true, &[])
            ]
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(reply.json()["detail"], "group names must be unique");
}

async fn create_federated(
    db: &TestDb,
    app: &Router,
    admin_cookie: &str,
    name: &str,
    groups: &[&str],
) -> i64 {
    let reply = send_json(
        app,
        Method::POST,
        "/api/admin/users",
        &headers(admin_cookie),
        Some(json!({
            "username": name,
            "access_level": "write",
            "all_repos": false,
            "repos": ["acme/old"]
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let id = reply
        .json()
        .get("id")
        .and_then(Value::as_i64)
        .expect("an id");
    let groups_json = serde_json::to_string(groups).expect("json");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO user_identities \
             (user_id, issuer, subject, groups, created_at, updated_at) \
             VALUES ({id}, 'https://issuer.example', '{name}', '{groups_json}'::jsonb, now(), now())"
        ))
        .await
        .expect("an identity");
    id
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario saves rules, checks the audit and then exercises read-only PATCH"
)]
async fn a_save_reports_counts_audits_and_locks_federated_user_access() {
    let db = TestDb::new().await.expect("a test database");
    let app = flakeradar_test_support::app(&db, &[]);
    let admin = sign_in(&db, AccessLevel::Admin, None);
    let fed = create_federated(&db, &app, &admin.cookie, "fed", &["team"]).await;

    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/group-mappings/preview",
        &headers(&admin.cookie),
        Some(preview_body(&json!([rule(
            "team",
            "write",
            false,
            &["acme/x"]
        )]))),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let preview = reply.json();
    assert_eq!(preview["change"], 1);
    assert_eq!(preview["lose"], 0);
    assert_eq!(preview["admins_after"], 1);

    let reply = send_json(
        &app,
        Method::PUT,
        "/api/admin/group-mappings",
        &headers(&admin.cookie),
        Some(json!({
            "rules": [rule("team", "write", false, &["acme/x"])],
            "expected": preview,
            "expected_before": []
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let saved = reply.json();
    assert_eq!(saved["gain"], 0);
    assert_eq!(saved["lose"], 0);
    assert_eq!(saved["change"], 1);
    assert_eq!(saved["unknown_groups"], 0);
    assert_eq!(
        saved["rules"],
        json!([rule("team", "write", false, &["acme/x"])])
    );

    let audit = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT detail FROM audit_events WHERE action = 'group_mapping.update'".to_owned(),
        ))
        .await
        .expect("audit read")
        .expect("one audit row");
    let detail: Value = audit.try_get("", "detail").expect("detail");
    assert_eq!(detail["before"], json!([]));
    assert_eq!(detail["after"][0]["group"], "team");
    assert_eq!(detail["after"][0]["access_level"], "write");
    assert_eq!(detail["after"][0]["repos"], json!(["acme/x"]));
    assert_eq!(detail["gain"], 0);
    assert_eq!(detail["change"], 1);
    assert_eq!(detail["lose"], 0);
    assert_eq!(detail["unknown_groups"], 0);

    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/group-mappings",
        &headers(&admin.cookie),
        None,
    )
    .await;
    assert_eq!(
        reply.json(),
        json!({"rules": [rule("team", "write", false, &["acme/x"])]})
    );

    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/users/{fed}"),
        &headers(&admin.cookie),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let user = reply.json();
    assert_eq!(user["access_level"], "write");
    assert_eq!(user["all_repos"], false);
    assert_eq!(user["repos"], json!(["acme/x"]));

    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{fed}"),
        &headers(&admin.cookie),
        Some(json!({"access_level": "read", "all_repos": true})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.text());
    assert_eq!(
        reply.json()["detail"],
        "This User's access is set by the Group mapping"
    );

    // A local User stays editable under rules.
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &headers(&admin.cookie),
        Some(json!({
            "username": "local-user",
            "password": "correct-horse-1!",
            "access_level": "read",
            "all_repos": true,
            "repos": []
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let local_id = reply.json()["id"].as_i64().expect("id");
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{local_id}"),
        &headers(&admin.cookie),
        Some(json!({"access_level": "write", "repos": ["acme/x"]})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());

    // A federated User created under rules gets the safe placeholder.
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/users",
        &headers(&admin.cookie),
        Some(json!({
            "username": "pending-under-rules",
            "access_level": "admin",
            "all_repos": true,
            "repos": []
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let pending = reply.json();
    assert_eq!(pending["access_level"], "read");
    assert_eq!(pending["all_repos"], false);
    assert_eq!(pending["repos"], json!([]));

    // A stale preview or old rule list answers 409.
    let reply = send_json(
        &app,
        Method::PUT,
        "/api/admin/group-mappings",
        &headers(&admin.cookie),
        Some(json!({
            "rules": [rule("team", "read", true, &[])],
            "expected": {
                "gain": 0, "lose": 0, "change": 99, "unknown_groups": 0,
                "admins_local": 1, "admins_after": 1, "admins_unknown_groups": 0,
                "actor_loses_access": false
            },
            "expected_before": [rule("team", "write", false, &["acme/x"])]
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert_eq!(
        reply.json()["detail"],
        "The Users changed since the preview. Preview again."
    );
    let reply = send_json(
        &app,
        Method::PUT,
        "/api/admin/group-mappings",
        &headers(&admin.cookie),
        Some(json!({
            "rules": [rule("team", "read", true, &[])],
            "expected": {
                "gain": 0, "lose": 0, "change": 0, "unknown_groups": 1,
                "admins_local": 1, "admins_after": 1, "admins_unknown_groups": 0,
                "actor_loses_access": false
            },
            "expected_before": []
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert_eq!(
        reply.json()["detail"],
        "The Group mapping changed since the preview. Preview again."
    );
}

async fn federated_admin(db: &TestDb, name: &str, access: &str, all_repos: bool) -> (i64, String) {
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "INSERT INTO users \
                 (username, username_key, password_hash, access_level, all_repos, \
                  created_at, created_by_name) \
                 VALUES ('{name}', '{name}', NULL, '{access}', {all_repos}, now(), 'test') \
                 RETURNING id"
            ),
        ))
        .await
        .expect("the federated User inserts")
        .expect("one id");
    let id: i64 = row.try_get("", "id").expect("id");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO user_identities \
             (user_id, issuer, subject, groups, created_at, updated_at) \
             VALUES ({id}, 'https://issuer.example', '{name}', '[\"boss\"]'::jsonb, now(), now())"
        ))
        .await
        .expect("identity");
    let now = Utc::now().fixed_offset();
    let (_session, secret) = db_auth::create_session(db.connection(), id, now, None, None)
        .await
        .expect("session");
    (id, format!("flakeradar_session={secret}"))
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers refusing the last admin and allowing self-removal with a local admin"
)]
async fn a_federated_admin_can_remove_own_access_but_not_the_last_admin() {
    let db = TestDb::new().await.expect("a test database");
    let app = flakeradar_test_support::app(&db, &[]);
    let (boss, boss_cookie) = federated_admin(&db, "boss", "admin", true).await;
    let rules = json!([rule("team", "read", true, &[])]);
    let expected = json!({
        "gain": 0, "lose": 1, "change": 0, "unknown_groups": 0,
        "admins_local": 0, "admins_after": 0, "admins_unknown_groups": 0,
        "actor_loses_access": true
    });
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/group-mappings/preview",
        &headers(&boss_cookie),
        Some(preview_body(&rules)),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json(), expected);

    let reply = send_json(
        &app,
        Method::PUT,
        "/api/admin/group-mappings",
        &headers(&boss_cookie),
        Some(json!({
            "rules": rules,
            "expected": expected,
            "expected_before": []
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.text());
    assert_eq!(
        reply.json()["detail"],
        "This save leaves no admin who can sign in. Add an admin rule or a local admin first."
    );
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/group-mappings",
        &headers(&boss_cookie),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "the session still works");
    let _ = boss;

    // With a local admin present, the self-removal save succeeds and ends the session.
    let db2 = TestDb::new().await.expect("a test database");
    let app2 = flakeradar_test_support::app(&db2, &[]);
    let admin = sign_in(&db2, AccessLevel::Admin, None);
    let (boss, boss_cookie) = federated_admin(&db2, "boss", "admin", true).await;
    let expected = json!({
        "gain": 0, "lose": 1, "change": 0, "unknown_groups": 0,
        "admins_local": 1, "admins_after": 1, "admins_unknown_groups": 0,
        "actor_loses_access": true
    });
    let reply = send_json(
        &app2,
        Method::PUT,
        "/api/admin/group-mappings",
        &headers(&boss_cookie),
        Some(json!({
            "rules": [rule("team", "read", true, &[])],
            "expected": expected,
            "expected_before": []
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["lose"], 1);
    let reply = send_json(
        &app2,
        Method::GET,
        "/api/admin/group-mappings",
        &headers(&boss_cookie),
        None,
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNAUTHORIZED,
        "the self-removal ended the session"
    );
    let reply = send_json(
        &app2,
        Method::GET,
        "/api/admin/group-mappings",
        &headers(&admin.cookie),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        count(
            &db2,
            &format!(
                "audit_events WHERE action = 'user.update' AND target = '{boss}' \
                 AND detail->>'source' = 'group_mapping'"
            )
        )
        .await,
        1
    );
    assert_eq!(
        count(&db2, "audit_events WHERE action = 'group_mapping.update'").await,
        1
    );
}

#[tokio::test]
async fn a_nested_repo_rule_is_normalized_and_survives_the_delete_by_query() {
    let db = TestDb::new().await.expect("a test database");
    let app = flakeradar_test_support::app(&db, &[]);
    let admin = sign_in(&db, AccessLevel::Admin, None);
    db.connection()
        .execute_unprepared("INSERT INTO repos (name, created_at) VALUES ('group/sub/app', now())")
        .await
        .expect("a nested Repo inserts");

    let nested = rule("team", "write", false, &["Group/Sub/App"]);
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/group-mappings/preview",
        &headers(&admin.cookie),
        Some(preview_body(&json!([nested.clone()]))),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let preview = reply.json();
    let reply = send_json(
        &app,
        Method::PUT,
        "/api/admin/group-mappings",
        &headers(&admin.cookie),
        Some(json!({
            "rules": [nested],
            "expected": preview,
            "expected_before": []
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(
        reply.json()["rules"],
        json!([rule("team", "write", false, &["group/sub/app"])]),
        "the Repo path is lowercased like every Scope"
    );

    let reply = send_json(
        &app,
        Method::DELETE,
        "/api/repos?repo=group%2Fsub%2Fapp",
        &headers(&admin.cookie),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["repo"], "group/sub/app");
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/group-mappings",
        &headers(&admin.cookie),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(
        reply.json()["rules"],
        json!([rule("team", "write", false, &["group/sub/app"])]),
        "deleting the Repo keeps the rule that names it"
    );
}

#[tokio::test]
async fn the_rule_limit_is_500_and_a_full_save_round_trips() {
    let db = TestDb::new().await.expect("a test database");
    let app = flakeradar_test_support::app(&db, &[]);
    let admin = sign_in(&db, AccessLevel::Admin, None);
    let full: Vec<Value> = (0..500)
        .map(|index| rule(&format!("g{index}"), "read", false, &["acme/x"]))
        .collect();
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/group-mappings/preview",
        &headers(&admin.cookie),
        Some(preview_body(&json!(full))),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let preview = reply.json();
    assert_eq!(preview["admins_after"], 1);
    let reply = send_json(
        &app,
        Method::PUT,
        "/api/admin/group-mappings",
        &headers(&admin.cookie),
        Some(json!({
            "rules": full,
            "expected": preview,
            "expected_before": []
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(
        reply
            .json()
            .get("rules")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(500)
    );
    assert_eq!(count(&db, "group_mappings").await, 500);
    assert_eq!(count(&db, "group_mapping_repos").await, 500);
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/group-mappings",
        &headers(&admin.cookie),
        None,
    )
    .await;
    assert_eq!(
        reply
            .json()
            .get("rules")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(500)
    );

    let over: Vec<Value> = (0..501)
        .map(|index| rule(&format!("h{index}"), "read", true, &[]))
        .collect();
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/group-mappings/preview",
        &headers(&admin.cookie),
        Some(preview_body(&json!(over))),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        reply.json()["detail"],
        "at most 500 Group mapping rules are allowed"
    );
}
