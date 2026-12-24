//! Admin Tracker routes: validation, credentials, health, Audit and deletion.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or an answer does not behave"
)]

use std::sync::Arc;

use axum::Router;
use axum::http::{Method, StatusCode};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::AccessLevel;
use flakeradar_core::model::EntityKind;
use flakeradar_db::trackers;
use flakeradar_test_support::{
    FIXTURE_INSTANT, TEST_KEY, TestDb, make_project, make_test_case, request_with_headers, send,
    settings, sign_in, stamp, stamp_link,
};
use sea_orm::ConnectionTrait as _;
use sea_orm::{Database, DbBackend, EntityTrait as _, Statement};
use serde_json::{Value as Json, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn json_id(value: &Json) -> i32 {
    i32::try_from(value["id"].as_i64().expect("an id")).expect("the Tracker id fits i32")
}

struct AdminApp {
    app: Router,
    cookie: String,
}

fn app_with(db: &TestDb, values: &[(&str, &str)]) -> AdminApp {
    let router = build_app(
        AppState::new(db.connection().clone(), Arc::new(settings(values))).expect("app state"),
    );
    let caller = sign_in(db, AccessLevel::Admin, None);
    AdminApp {
        app: router,
        cookie: caller.cookie,
    }
}

fn app(db: &TestDb) -> AdminApp {
    app_with(db, &[("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY)])
}

async fn send_json(
    app: &AdminApp,
    method: Method,
    uri: &str,
    body: Option<Json>,
) -> flakeradar_test_support::Reply {
    let headers = [
        ("cookie", app.cookie.as_str()),
        ("origin", "http://localhost:5173"),
        ("host", "localhost:5173"),
    ];
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    let body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            axum::body::Body::from(value.to_string())
        }
        None => axum::body::Body::empty(),
    };
    send(&app.app, builder.body(body).expect("request")).await
}

async fn create_tracker(app: &AdminApp, body: Json) -> Json {
    let reply = send_json(app, Method::POST, "/api/admin/trackers", Some(body)).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    reply.json()
}

async fn audit_detail(db: &TestDb, action: &str) -> Option<Json> {
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT detail::text AS detail FROM audit_events WHERE action = $1 ORDER BY id DESC LIMIT 1",
            [sea_orm::Value::from(action.to_owned())],
        ))
        .await
        .expect("the audit row reads")
        .expect("an audit row exists");
    let detail: Option<String> = row.try_get("", "detail").expect("a detail");
    detail.map(|text| serde_json::from_str(&text).expect("JSON detail"))
}

async fn audit_actions(db: &TestDb) -> Vec<String> {
    let rows = db
        .connection()
        .query_all_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT action, detail::text AS detail FROM audit_events ORDER BY id".to_owned(),
        ))
        .await
        .expect("the audit rows read");
    rows.into_iter()
        .map(|row| {
            let action: String = row.try_get("", "action").expect("an action");
            let detail: Option<String> = row.try_get("", "detail").expect("a detail");
            if let Some(detail) = detail {
                assert!(!detail.contains("ghs_secret"), "{detail}");
                assert!(!detail.contains("credential_key_id"), "{detail}");
                assert!(!detail.contains("credential_nonce"), "{detail}");
                assert!(!detail.contains("credential_ciphertext"), "{detail}");
            }
            action
        })
        .collect()
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test walks every admin Tracker write, its Audit entry and its scrubbed answer"
)]
async fn a_tracker_round_trip_scrubs_credentials_and_audits_every_write() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);

    let empty = send_json(&app, Method::GET, "/api/admin/trackers", None).await;
    assert_eq!(empty.status, StatusCode::OK);
    assert_eq!(empty.json(), json!({"items": [], "total": 0}));

    let created = create_tracker(
        &app,
        json!({
            "name": "Docs",
            "kind": "github",
            "address": "https://github.com/",
            "issue_label": "flakeradar",
            "declined_label": "wontfix",
            "credential": "ghs_secret_token"
        }),
    )
    .await;
    let id = json_id(&created);
    assert_eq!(created["name"], json!("Docs"));
    assert_eq!(created["address"], json!("https://github.com"));
    assert_eq!(created["has_credential"], json!(true));
    assert_eq!(created["credential_state"], json!("ready"));
    assert_eq!(created["link_count"], json!(0));
    assert_eq!(created["assigned_repos"], json!(0));
    assert!(!created.to_string().contains("ghs_secret_token"));

    let duplicate = send_json(
        &app,
        Method::POST,
        "/api/admin/trackers",
        Some(json!({"name": "Docs", "kind": "github", "address": "https://github.com"})),
    )
    .await;
    assert_eq!(duplicate.status, StatusCode::CONFLICT);

    for (body, needle) in [
        (
            json!({"name": "", "kind": "github", "address": "https://github.com"}),
            "name",
        ),
        (
            json!({"name": "Bad", "kind": "bogus", "address": "https://github.com"}),
            "documented fields",
        ),
        (
            json!({"name": "Bad", "kind": "github", "address": "ftp://example.com"}),
            "address",
        ),
        (
            json!({"name": "Bad", "kind": "github", "address": "https://github.com", "credential": ""}),
            "credential",
        ),
        (
            json!({"name": "Bad", "kind": "github", "address": "https://github.com", "credential": " ghs_secret"}),
            "without spaces",
        ),
        (
            json!({"name": "Bad", "kind": "github", "address": "https://github.com", "credential": "   "}),
            "without spaces",
        ),
    ] {
        let reply = send_json(&app, Method::POST, "/api/admin/trackers", Some(body)).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(reply.text().contains(needle), "{}", reply.text());
    }
    for (credential, needle) in [(" ghs_secret", "without spaces"), ("   ", "without spaces")] {
        let reply = send_json(
            &app,
            Method::PUT,
            &format!("/api/admin/trackers/{id}/credential"),
            Some(json!({"credential": credential})),
        )
        .await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(reply.text().contains(needle), "{}", reply.text());
    }

    let list = send_json(&app, Method::GET, "/api/admin/trackers", None).await;
    assert_eq!(list.json()["total"], json!(1));
    assert_eq!(list.json()["items"][0]["has_credential"], json!(true));

    let fetched = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/trackers/{id}"),
        None,
    )
    .await;
    assert_eq!(fetched.status, StatusCode::OK);
    assert_eq!(fetched.json()["name"], json!("Docs"));
    let missing = send_json(&app, Method::GET, "/api/admin/trackers/99999", None).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let patched = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"name": "Renamed", "issue_label": "flaky"})),
    )
    .await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.text());
    assert_eq!(patched.json()["name"], json!("Renamed"));
    assert_eq!(patched.json()["issue_label"], json!("flaky"));
    assert_eq!(patched.json()["has_credential"], json!(true));

    let path_changed = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"address": "https://example.test/github"})),
    )
    .await;
    assert_eq!(
        path_changed.status,
        StatusCode::OK,
        "{}",
        path_changed.text()
    );
    assert_eq!(path_changed.json()["has_credential"], json!(false));
    assert_eq!(path_changed.json()["credential_state"], json!("none"));

    let detail = audit_detail(&db, "tracker.update")
        .await
        .expect("the update is audited");
    assert_eq!(detail, json!({"credential_cleared": true}));

    let credential = send_json(
        &app,
        Method::PUT,
        &format!("/api/admin/trackers/{id}/credential"),
        Some(json!({"credential": "ghs_secret_token_two"})),
    )
    .await;
    assert_eq!(credential.status, StatusCode::OK, "{}", credential.text());
    assert_eq!(credential.json()["has_credential"], json!(true));
    assert_eq!(credential.json()["credential_state"], json!("ready"));
    assert!(!credential.text().contains("ghs_secret_token_two"));
    let sealed = trackers::tracker_credential(db.connection(), id)
        .await
        .expect("the credential reads")
        .expect("a sealed credential");
    let keys = settings(&[("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY)]).totp_keys;
    let opened =
        flakeradar::trackers::credential::open(&keys, id, &sealed).expect("the credential opens");
    assert_eq!(opened.expose(), "ghs_secret_token_two");

    let second = create_tracker(
        &app,
        json!({"name": "Second", "kind": "github", "address": "https://github.com", "is_default": true}),
    )
    .await;
    let second_id = json_id(&second);
    let first_after = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/trackers/{id}"),
        None,
    )
    .await;
    assert_eq!(first_after.json()["is_default"], json!(false));
    let first_default = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"is_default": true})),
    )
    .await;
    assert_eq!(
        first_default.status,
        StatusCode::OK,
        "{}",
        first_default.text()
    );
    assert_eq!(first_default.json()["is_default"], json!(true));
    let second_after = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/trackers/{second_id}"),
        None,
    )
    .await;
    assert_eq!(second_after.json()["is_default"], json!(false));
    let deleted_second = send_json(
        &app,
        Method::DELETE,
        &format!("/api/admin/trackers/{second_id}"),
        None,
    )
    .await;
    assert_eq!(deleted_second.status, StatusCode::NO_CONTENT);

    let disabled = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/trackers/{id}/disable"),
        None,
    )
    .await;
    assert_eq!(disabled.status, StatusCode::OK);
    assert_eq!(disabled.json()["enabled"], json!(false));
    let enabled = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/trackers/{id}/enable"),
        None,
    )
    .await;
    assert_eq!(enabled.status, StatusCode::OK);
    assert_eq!(enabled.json()["enabled"], json!(true));

    let deleted = send_json(
        &app,
        Method::DELETE,
        &format!("/api/admin/trackers/{id}"),
        None,
    )
    .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    let gone = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/trackers/{id}"),
        None,
    )
    .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);

    let actions = audit_actions(&db).await;
    for action in [
        "tracker.create",
        "tracker.update",
        "tracker.credential",
        "tracker.disable",
        "tracker.enable",
        "tracker.delete",
    ] {
        assert!(actions.iter().any(|found| found == action), "{actions:?}");
    }
    assert_eq!(
        actions
            .iter()
            .filter(|action| action.as_str() == "tracker.update")
            .count(),
        3,
        "one update per successful PATCH"
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers every validation branch and missing Tracker refusal"
)]
async fn tracker_validation_missing_ids_and_empty_credentials_are_refused_or_unreadable() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    let tracker = create_tracker(
        &app,
        json!({
            "name": "Docs",
            "kind": "github",
            "address": "https://github.com",
            "credential": "ghs_secret_token"
        }),
    )
    .await;
    let id = json_id(&tracker);
    for (body, needle) in [
        (
            json!({"name": "x".repeat(101), "kind": "github", "address": "https://github.com"}),
            "name",
        ),
        (
            json!({"name": "bad\u{1}", "kind": "github", "address": "https://github.com"}),
            "printable",
        ),
        (
            json!({"name": "Bad", "kind": "github", "address": "https://github.com", "credential": "x".repeat(4097)}),
            "at most",
        ),
        (
            json!({"name": "Bad", "kind": "github", "address": "https://github.com", "credential": "bad\ncred"}),
            "visible ASCII",
        ),
        (
            json!({"name": "Bad", "kind": "github", "address": "https://github.com", "credential": "ghs_t\u{f6}ken"}),
            "visible ASCII",
        ),
        (
            json!({"name": "Bad", "kind": "github", "address": "https://github.com", "credential": "ghs token"}),
            "visible ASCII",
        ),
        (
            json!({"name": "Bad", "kind": "github", "address": "ftp://example.com"}),
            "must start with http:// or https://",
        ),
    ] {
        let reply = send_json(&app, Method::POST, "/api/admin/trackers", Some(body)).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(reply.text().contains(needle), "{}", reply.text());
    }
    let patched = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({
            "kind": "github",
            "declined_label": "other",
            "default_destination": "acme/triage"
        })),
    )
    .await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.text());
    assert_eq!(patched.json()["declined_label"], json!("other"));
    assert_eq!(patched.json()["default_destination"], json!("acme/triage"));
    let cleared = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"default_destination": null})),
    )
    .await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.text());
    assert_eq!(cleared.json()["default_destination"], json!(null));
    let replaced = send_json(
        &app,
        Method::PUT,
        &format!("/api/admin/trackers/{id}/credential"),
        Some(json!({"credential": "ghs_new_token"})),
    )
    .await;
    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.text());
    for (method, uri, body, status) in [
        (
            Method::PATCH,
            format!("/api/admin/trackers/{id}"),
            Some(json!({"name": "Renamed"})),
            StatusCode::OK,
        ),
        (
            Method::PATCH,
            "/api/admin/trackers/999999".to_owned(),
            Some(json!({"name": "Nope"})),
            StatusCode::NOT_FOUND,
        ),
        (
            Method::PUT,
            "/api/admin/trackers/999999/credential".to_owned(),
            Some(json!({"credential": "ghs_new_token"})),
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/api/admin/trackers/999999/test".to_owned(),
            None,
            StatusCode::NOT_FOUND,
        ),
        (
            Method::DELETE,
            "/api/admin/trackers/999999".to_owned(),
            None,
            StatusCode::NOT_FOUND,
        ),
        (
            Method::GET,
            "/api/admin/trackers/3000000000".to_owned(),
            None,
            StatusCode::NOT_FOUND,
        ),
    ] {
        let reply = send_json(&app, method, &uri, body).await;
        assert_eq!(reply.status, status, "{uri}: {}", reply.text());
    }
    let key = flakeradar::totp_key::TotpKey::from_base64(TEST_KEY).expect("the key");
    let empty_sealed = flakeradar::trackers::credential::seal(
        &key,
        id,
        &flakeradar::trackers::credential::TrackerToken::new(""),
    )
    .expect("seals");
    trackers::replace_tracker_credential(db.connection(), id, &empty_sealed, FIXTURE_INSTANT)
        .await
        .expect("the empty credential stores");
    let fetched = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/trackers/{id}"),
        None,
    )
    .await;
    assert_eq!(fetched.status, StatusCode::OK);
    assert_eq!(fetched.json()["has_credential"], json!(true));
    assert_eq!(fetched.json()["credential_state"], json!("unreadable"));
}

#[tokio::test]
async fn a_credential_sent_without_the_json_type_is_not_repeated() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    let tracker = create_tracker(
        &app,
        json!({"name": "Docs", "kind": "github", "address": "https://github.com"}),
    )
    .await;
    let id = json_id(&tracker);
    for (method, uri) in [
        (Method::POST, "/api/admin/trackers".to_owned()),
        (Method::PUT, format!("/api/admin/trackers/{id}/credential")),
    ] {
        for (content_type, body, status) in [
            (
                "text/plain",
                r#"{"credential":"ghs_secret_value"}"#,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ),
            (
                "application/json",
                r#""ghs_secret_value""#,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            let request = axum::http::Request::builder()
                .method(method.clone())
                .uri(&uri)
                .header("cookie", app.cookie.as_str())
                .header("origin", "http://localhost:5173")
                .header("host", "localhost:5173")
                .header("content-type", content_type)
                .body(axum::body::Body::from(body))
                .expect("a request");
            let reply = send(&app.app, request).await;
            assert_eq!(reply.status, status, "{uri}: {}", reply.text());
            assert!(
                !reply.text().contains("ghs_secret_value"),
                "{}",
                reply.text()
            );
        }
    }
}

#[tokio::test]
async fn a_credential_needs_the_encryption_key() {
    let db = TestDb::new().await.expect("a test database");
    let no_key = app_with(&db, &[]);
    let created = send_json(
        &no_key,
        Method::POST,
        "/api/admin/trackers",
        Some(json!({
            "name": "NoKey",
            "kind": "github",
            "address": "https://github.com",
            "credential": "ghs_secret_token"
        })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CONFLICT);
    assert!(
        created.text().contains("FLAKERADAR_ENCRYPTION_KEY"),
        "{}",
        created.text()
    );

    let tracker = create_tracker(
        &no_key,
        json!({"name": "Plain", "kind": "github", "address": "https://github.com"}),
    )
    .await;
    let id = json_id(&tracker);
    assert_eq!(tracker["has_credential"], json!(false));
    let refused = send_json(
        &no_key,
        Method::PUT,
        &format!("/api/admin/trackers/{id}/credential"),
        Some(json!({"credential": "ghs_secret_token"})),
    )
    .await;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert!(
        refused.text().contains("FLAKERADAR_ENCRYPTION_KEY"),
        "{}",
        refused.text()
    );
}

#[tokio::test]
async fn changing_the_address_with_live_links_needs_confirm_and_keeps_the_link() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    let tracker = create_tracker(
        &app,
        json!({
            "name": "Docs",
            "kind": "github",
            "address": "https://github.com",
            "credential": "ghs_secret_token"
        }),
    )
    .await;
    let id = json_id(&tracker);
    let project = make_project().repo("acme/app").create(&db).await;
    let test = make_test_case(&project).create(&db).await;
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test.id,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(id),
            destination: Some("acme/app".to_owned()),
            issue_id: "12".to_owned(),
            key: "12".to_owned(),
            url: "https://github.com/acme/app/issues/12".to_owned(),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");

    let replaced = send_json(
        &app,
        Method::PUT,
        &format!("/api/admin/trackers/{id}/credential"),
        Some(json!({"credential": "ghs_newer_token"})),
    )
    .await;
    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.text());
    let kept = flakeradar_test_support::link_of(&db, EntityKind::Test, test.id).await;
    assert_eq!(
        kept.number,
        Some(12),
        "replacing the credential keeps the link"
    );

    let unchanged = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"address": "https://github.com/"})),
    )
    .await;
    assert_eq!(unchanged.status, StatusCode::OK, "{}", unchanged.text());
    assert_eq!(unchanged.json()["has_credential"], json!(true));
    let unchanged = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"address": "https://github.com/"})),
    )
    .await;
    assert_eq!(unchanged.status, StatusCode::OK, "{}", unchanged.text());
    assert_eq!(unchanged.json()["has_credential"], json!(true));
    let refused = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"address": "https://forge.example"})),
    )
    .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.text());
    assert!(
        refused.text().contains("1 live links"),
        "{}",
        refused.text()
    );

    let confirmed = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}?confirm=true"),
        Some(json!({"address": "https://forge.example"})),
    )
    .await;
    assert_eq!(confirmed.status, StatusCode::OK, "{}", confirmed.text());
    assert_eq!(confirmed.json()["address"], json!("https://forge.example"));
    assert_eq!(confirmed.json()["has_credential"], json!(false));
    assert_eq!(confirmed.json()["link_count"], json!(1));
    let link = flakeradar_test_support::link_of(&db, EntityKind::Test, test.id).await;
    assert_eq!(link.number, Some(12));
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers the test route outcomes and health timestamps"
)]
async fn a_test_route_writes_health_and_never_an_audit_entry() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(include_str!("fixtures/github/get_authenticated_user.json")),
        )
        .mount(&server)
        .await;
    let app = app(&db);
    let tracker = create_tracker(
        &app,
        json!({
            "name": "Docs",
            "kind": "github",
            "address": server.uri(),
            "credential": "ghs_secret_token"
        }),
    )
    .await;
    let id = json_id(&tracker);
    let tested = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/trackers/{id}/test"),
        None,
    )
    .await;
    assert_eq!(tested.status, StatusCode::OK, "{}", tested.text());
    assert_eq!(
        tested.json(),
        json!({"ok": true, "detail": "Signed in as octocat"})
    );
    assert!(
        !audit_actions(&db)
            .await
            .iter()
            .any(|action| action.starts_with("tracker.test")),
        "the Test route writes no Audit entry"
    );
    let row = trackers::tracker_row(db.connection(), id)
        .await
        .expect("reads")
        .expect("exists");
    assert!(row.last_success_at.is_some());
    assert!(row.last_error.is_none());

    let failed_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(json!({"message": "Bad credentials"})),
        )
        .mount(&failed_server)
        .await;
    send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"address": failed_server.uri()})),
    )
    .await;
    let restored = send_json(
        &app,
        Method::PUT,
        &format!("/api/admin/trackers/{id}/credential"),
        Some(json!({"credential": "ghs_secret_token"})),
    )
    .await;
    assert_eq!(restored.status, StatusCode::OK, "{}", restored.text());
    let failed = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/trackers/{id}/test"),
        None,
    )
    .await;
    assert_eq!(failed.status, StatusCode::OK);
    assert_eq!(failed.json()["ok"], json!(false));
    assert!(failed.text().contains("401"), "{}", failed.text());
    let row = trackers::tracker_row(db.connection(), id)
        .await
        .expect("reads")
        .expect("exists");
    assert!(row.last_error.is_some());
    assert!(row.last_error_at.is_some());

    let disabled = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/trackers/{id}/disable"),
        None,
    )
    .await;
    assert_eq!(disabled.status, StatusCode::OK);
    let tested_off = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/trackers/{id}/test"),
        None,
    )
    .await;
    assert_eq!(tested_off.status, StatusCode::CONFLICT);
    assert!(
        tested_off.text().contains("disabled"),
        "{}",
        tested_off.text()
    );
    send_json(
        &app,
        Method::POST,
        &format!("/api/admin/trackers/{id}/enable"),
        None,
    )
    .await;

    let plain = create_tracker(
        &app,
        json!({"name": "Plain", "kind": "github", "address": failed_server.uri()}),
    )
    .await;
    let plain_id = json_id(&plain);
    let no_credential = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/trackers/{plain_id}/test"),
        None,
    )
    .await;
    assert_eq!(no_credential.status, StatusCode::CONFLICT);

    let other_app = app_with(
        &db,
        &[(
            "FLAKERADAR_ENCRYPTION_KEY",
            "MjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjI=",
        )],
    );
    let unreadable = send_json(
        &other_app,
        Method::POST,
        &format!("/api/admin/trackers/{id}/test"),
        None,
    )
    .await;
    assert_eq!(
        unreadable.status,
        StatusCode::CONFLICT,
        "{}",
        unreadable.text()
    );
    assert!(
        unreadable.text().contains("cannot be decrypted"),
        "{}",
        unreadable.text()
    );
    let listed = send_json(&other_app, Method::GET, "/api/admin/trackers", None).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());
    let items = listed.json();
    assert_eq!(items["items"][0]["has_credential"], json!(true));
    assert_eq!(items["items"][0]["credential_state"], json!("unreadable"));
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers the confirm refusal and the delete cascade"
)]
async fn deleting_a_tracker_with_links_needs_confirm_and_clears_closes_and_assignments() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    let tracker = create_tracker(
        &app,
        json!({"name": "Docs", "kind": "github", "address": "https://github.com", "is_default": true}),
    )
    .await;
    let id = json_id(&tracker);
    let project = make_project().repo("acme/app").create(&db).await;
    let live = make_test_case(&project).name("live").create(&db).await;
    let closed = make_test_case(&project).name("closed").create(&db).await;
    trackers::assign_repo(
        db.connection(),
        "acme/app",
        &trackers::RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(id),
            destination: None,
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the assignment stores");
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: live.id,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(id),
            destination: Some("acme/app".to_owned()),
            issue_id: "12".to_owned(),
            key: "12".to_owned(),
            url: "https://github.com/acme/app/issues/12".to_owned(),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");
    stamp_link(
        &db,
        EntityKind::Test,
        closed.id,
        stamp().last_closed(9, FIXTURE_INSTANT.fixed_offset()),
    )
    .await;
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE issue_links SET tracker_id = {id} WHERE test_case_id = {}",
            closed.id
        ))
        .await
        .expect("the close moves to the Tracker");

    let refused = send_json(
        &app,
        Method::DELETE,
        &format!("/api/admin/trackers/{id}"),
        None,
    )
    .await;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    let text = refused.text();
    assert!(
        text.contains("1 live links") && text.contains("1 assigned Repos"),
        "{text}"
    );
    assert!(
        text.contains("This is the default Tracker")
            && text.contains("has no Tracker after the delete"),
        "{text}"
    );

    let deleted = send_json(
        &app,
        Method::DELETE,
        &format!("/api/admin/trackers/{id}?confirm=true"),
        None,
    )
    .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    let rows = db
        .connection()
        .query_all_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT 1 FROM issue_links".to_owned(),
        ))
        .await
        .expect("links read");
    assert!(rows.is_empty(), "links and remembered closes cascade");
    let repo = flakeradar_db::entities::repos::Entity::find()
        .one(db.connection())
        .await
        .expect("reads")
        .expect("exists");
    assert_eq!(repo.tracker_id, None);
    assert!(!repo.use_default_tracker);

    // A Tracker with only a remembered close deletes without confirm.
    let other = create_tracker(
        &app,
        json!({"name": "Other", "kind": "github", "address": "https://github.com"}),
    )
    .await;
    let other_id = json_id(&other);
    let closed2 = make_test_case(&project).name("closed2").create(&db).await;
    stamp_link(
        &db,
        EntityKind::Test,
        closed2.id,
        stamp().last_closed(8, FIXTURE_INSTANT.fixed_offset()),
    )
    .await;
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE issue_links SET tracker_id = {other_id} WHERE test_case_id = {}",
            closed2.id
        ))
        .await
        .expect("the close moves");
    let deleted = send_json(
        &app,
        Method::DELETE,
        &format!("/api/admin/trackers/{other_id}"),
        None,
    )
    .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.text());

    // A non-default Tracker with live links refuses without the default warning.
    let live_other = create_tracker(
        &app,
        json!({"name": "OtherLive", "kind": "github", "address": "https://github.com"}),
    )
    .await;
    let live_other_id = json_id(&live_other);
    let live2 = make_test_case(&project).name("live2").create(&db).await;
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: live2.id,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(live_other_id),
            destination: Some("acme/app".to_owned()),
            issue_id: "21".to_owned(),
            key: "21".to_owned(),
            url: "https://github.com/acme/app/issues/21".to_owned(),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the second link stores");
    let refused_other = send_json(
        &app,
        Method::DELETE,
        &format!("/api/admin/trackers/{live_other_id}"),
        None,
    )
    .await;
    assert_eq!(refused_other.status, StatusCode::CONFLICT);
    let text = refused_other.text();
    assert!(text.contains("1 live links"), "{text}");
    assert!(
        !text.contains("This is the default Tracker"),
        "a non-default Tracker is not called the default: {text}"
    );
}

#[tokio::test]
async fn only_an_admin_session_reaches_the_tracker_routes_and_denials_are_audited() {
    let db = TestDb::new().await.expect("a test database");
    let router = build_app(
        AppState::new(
            db.connection().clone(),
            Arc::new(settings(&[("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY)])),
        )
        .expect("app state"),
    );
    let anonymous = request_with_headers(&router, Method::GET, "/api/admin/trackers", &[]).await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);

    let writer = sign_in(&db, AccessLevel::Write, None);
    let forbidden = request_with_headers(
        &router,
        Method::GET,
        "/api/admin/trackers",
        &[("x-api-key", &writer.token)],
    )
    .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);
    let denied_repos = request_with_headers(
        &router,
        Method::GET,
        "/api/admin/repos",
        &[("x-api-key", &writer.token)],
    )
    .await;
    assert_eq!(denied_repos.status, StatusCode::FORBIDDEN);
    let actions = audit_actions(&db).await;
    assert!(
        actions.iter().any(|action| action == "tracker.read"),
        "a denial is audited: {actions:?}"
    );
    assert!(
        actions.iter().any(|action| action == "repo.read"),
        "the Repos denial is audited as repo.read: {actions:?}"
    );
    let writer_cookie = sign_in(&db, AccessLevel::Write, None).cookie;
    let request = axum::http::Request::builder()
        .method(Method::PATCH)
        .uri("/api/admin/trackers/99999")
        .header("cookie", &writer_cookie)
        .header("origin", "http://localhost:5173")
        .header("host", "localhost:5173")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(json!({"name": "Nope"}).to_string()))
        .expect("request");
    let reply = send(&router, request).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let denied = db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT count(*) AS value FROM audit_events WHERE action = 'tracker.update' AND outcome = 'denied'".to_owned(),
        ))
        .await
        .expect("reads")
        .expect("row");
    let denied_count: i64 = denied.try_get("", "value").expect("count");
    assert_eq!(denied_count, 1, "the non-admin PATCH denial is audited");
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers the Repo assignment routes and every refusal"
)]
async fn repo_assignment_routes_list_and_store_choices() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    let one = make_project().repo("acme/one").create(&db).await;
    make_project().repo("acme/two").create(&db).await;
    let tracker = create_tracker(
        &app,
        json!({
            "name": "Docs",
            "kind": "github",
            "address": "https://github.com",
            "issue_label": "flakeradar",
            "default_destination": Some("acme/triage"),
            "is_default": true
        }),
    )
    .await;
    let tracker_id = json_id(&tracker);
    let plugin = flakeradar_test_support::make_tracker()
        .name("Triage")
        .kind("plugin")
        .address("https://triage.example")
        .is_default(false)
        .create(&db)
        .await;
    let plugin_default = flakeradar_test_support::make_tracker()
        .name("TriageDefault")
        .kind("plugin")
        .address("https://triage.example")
        .default_destination("QA")
        .is_default(false)
        .create(&db)
        .await;

    let listed = send_json(&app, Method::GET, "/api/admin/repos", None).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());
    let body = listed.json();
    assert_eq!(body["total"], json!(2));
    assert_eq!(body["items"][0]["repo"], json!("acme/one"));
    assert_eq!(body["items"][0]["use_default_tracker"], json!(true));
    assert_eq!(body["items"][0]["effective_tracker_id"], json!(tracker_id));
    assert_eq!(
        body["items"][0]["effective_destination"],
        json!("acme/triage")
    );
    assert_eq!(body["items"][1]["repo"], json!("acme/two"));

    let assigned = send_json(
        &app,
        Method::PUT,
        "/api/admin/repos/assignment?repo=acme%2Fone",
        Some(json!({
            "use_default_tracker": false,
            "tracker_id": tracker_id,
            "destination": "acme/custom"
        })),
    )
    .await;
    assert_eq!(assigned.status, StatusCode::OK, "{}", assigned.text());
    let body = assigned.json();
    assert_eq!(body["repo"], json!("acme/one"));
    assert_eq!(body["use_default_tracker"], json!(false));
    assert_eq!(body["tracker_id"], json!(tracker_id));
    assert_eq!(body["tracker_name"], json!("Docs"));
    assert_eq!(body["destination"], json!("acme/custom"));
    assert_eq!(body["effective_destination"], json!("acme/custom"));
    let actions = audit_actions(&db).await;
    assert!(actions.iter().any(|action| action == "repo.assign"));
    let trackers_list = send_json(&app, Method::GET, "/api/admin/trackers", None).await;
    assert_eq!(trackers_list.json()["items"][0]["assigned_repos"], json!(1));

    for (uri, payload, status) in [
        (
            "/api/admin/repos/assignment?repo=acme%2Fone",
            json!({"use_default_tracker": true, "tracker_id": tracker_id}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "/api/admin/repos/assignment?repo=acme%2Fone",
            json!({"use_default_tracker": false, "tracker_id": tracker_id, "destination": ""}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "/api/admin/repos/assignment?repo=acme%2Fone",
            json!({"use_default_tracker": false, "tracker_id": plugin.id, "destination": "x".repeat(256)}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "/api/admin/repos/assignment?repo=acme%2Fone",
            json!({"use_default_tracker": false, "tracker_id": plugin.id, "destination": "bad\u{1}"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "/api/admin/repos/assignment?repo=acme%2Fone",
            json!({"use_default_tracker": false, "tracker_id": plugin.id}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "/api/admin/repos/assignment?repo=acme%2Fone",
            json!({"use_default_tracker": false, "tracker_id": 99999}),
            StatusCode::NOT_FOUND,
        ),
        (
            "/api/admin/repos/assignment?repo=acme%2Fmissing",
            json!({"use_default_tracker": true}),
            StatusCode::NOT_FOUND,
        ),
        (
            "/api/admin/repos/assignment?repo=bad",
            json!({"use_default_tracker": true}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let reply = send_json(&app, Method::PUT, uri, Some(payload)).await;
        assert_eq!(reply.status, status, "{uri}: {}", reply.text());
    }
    let wrong_type = send_json(
        &app,
        Method::PUT,
        "/api/admin/repos/assignment?repo=acme%2Fone",
        Some(json!({"use_default_tracker": "yes"})),
    )
    .await;
    assert_eq!(wrong_type.status, StatusCode::UNPROCESSABLE_ENTITY);
    let issue = &wrong_type.json()["detail"][0];
    assert_eq!(issue["type"], json!("value_error"), "{issue}");
    assert_eq!(issue["loc"], json!(["body"]), "{issue}");
    for (tracker_id, destination) in [
        (plugin.id, Some(json!("acme/custom"))),
        (plugin_default.id, None),
    ] {
        let mut body = json!({"use_default_tracker": false, "tracker_id": tracker_id});
        if let Some(destination) = destination {
            body["destination"] = destination;
        }
        let accepted = send_json(
            &app,
            Method::PUT,
            "/api/admin/repos/assignment?repo=acme%2Fone",
            Some(body),
        )
        .await;
        assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.text());
    }
    let refused_plugin = send_json(
        &app,
        Method::PUT,
        "/api/admin/repos/assignment?repo=acme%2Fone",
        Some(json!({"use_default_tracker": false, "tracker_id": plugin.id})),
    )
    .await;
    assert_eq!(refused_plugin.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        refused_plugin
            .text()
            .contains("the plugin Tracker needs a Destination for this Repo"),
        "{}",
        refused_plugin.text()
    );
    let _ = one;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test walks setting, keeping, clearing and auditing a manual Forge"
)]
async fn a_manual_forge_is_set_kept_cleared_audited_and_canonicalized() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    make_project().repo("acme/one").create(&db).await;
    let uri = "/api/admin/repos/assignment?repo=acme%2Fone";

    let set = send_json(
        &app,
        Method::PUT,
        uri,
        Some(json!({
            "forge_kind": "gitlab",
            "forge_address": "https://gitlab.example/"
        })),
    )
    .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.text());
    let body = set.json();
    assert_eq!(body["use_default_tracker"], json!(false));
    assert_eq!(body["tracker_id"], json!(null));
    assert_eq!(body["effective_tracker_id"], json!(null));
    assert_eq!(body["forge_kind"], json!("gitlab"));
    assert_eq!(body["forge_address"], json!("https://gitlab.example"));
    assert_eq!(body["upload_forge_kind"], json!(null));
    assert_eq!(body["upload_forge_address"], json!(null));
    assert_eq!(body["effective_forge_kind"], json!("gitlab"));
    assert_eq!(
        body["effective_forge_address"],
        json!("https://gitlab.example")
    );
    assert_eq!(body["effective_forge_source"], json!("manual"));
    assert_eq!(
        audit_detail(&db, "repo.assign").await,
        Some(json!({
            "use_default_tracker": false,
            "tracker_id": null,
            "destination": null,
            "forge": {"change": "set", "kind": "gitlab", "address": "https://gitlab.example"},
            "upload_forge": {"change": "unchanged"}
        }))
    );

    let kept = send_json(
        &app,
        Method::PUT,
        uri,
        Some(json!({
            "use_default_tracker": false,
            "tracker_id": null,
            "destination": "acme/triage"
        })),
    )
    .await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.text());
    let body = kept.json();
    assert_eq!(body["destination"], json!("acme/triage"));
    assert_eq!(body["forge_kind"], json!("gitlab"));
    assert_eq!(body["forge_address"], json!("https://gitlab.example"));
    assert_eq!(
        body["effective_forge_address"],
        json!("https://gitlab.example")
    );
    assert_eq!(
        audit_detail(&db, "repo.assign").await,
        Some(json!({
            "use_default_tracker": false,
            "tracker_id": null,
            "destination": "acme/triage",
            "forge": {"change": "unchanged"},
            "upload_forge": {"change": "unchanged"}
        }))
    );

    let cleared = send_json(
        &app,
        Method::PUT,
        uri,
        Some(json!({
            "use_default_tracker": false,
            "tracker_id": null,
            "destination": null,
            "forge_kind": null,
            "forge_address": null
        })),
    )
    .await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.text());
    let body = cleared.json();
    assert_eq!(body["forge_kind"], json!(null));
    assert_eq!(body["forge_address"], json!(null));
    assert_eq!(body["effective_forge_kind"], json!(null));
    assert_eq!(body["effective_forge_address"], json!(null));
    assert_eq!(body["effective_forge_source"], json!(null));
    assert_eq!(
        audit_detail(&db, "repo.assign").await,
        Some(json!({
            "use_default_tracker": false,
            "tracker_id": null,
            "destination": null,
            "forge": {"change": "cleared"},
            "upload_forge": {"change": "unchanged"}
        }))
    );

    for payload in [
        json!({"use_default_tracker": false, "forge_kind": "gitlab"}),
        json!({"use_default_tracker": false, "forge_address": "https://gitlab.example"}),
        json!({"forge_kind": null, "forge_address": "https://gitlab.example"}),
        json!({"forge_kind": "gitlab", "forge_address": null}),
    ] {
        let refused = send_json(&app, Method::PUT, uri, Some(payload.clone())).await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{payload}: {}",
            refused.text()
        );
        assert!(
            refused
                .text()
                .contains("forge_kind and forge_address must be set or cleared together"),
            "{payload}: {}",
            refused.text()
        );
    }
    let bad_address = send_json(
        &app,
        Method::PUT,
        uri,
        Some(json!({
            "forge_kind": "gitlab",
            "forge_address": "gitlab.example"
        })),
    )
    .await;
    assert_eq!(bad_address.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        bad_address.text().contains("address must be an absolute"),
        "{}",
        bad_address.text()
    );

    db.connection()
        .execute_unprepared(
            "UPDATE repos SET forge_kind = 'github', forge_address = 'github.com' \
             WHERE name = 'acme/one'",
        )
        .await
        .expect("the legacy Forge row writes");
    let listed = send_json(&app, Method::GET, "/api/admin/repos", None).await;
    let body = listed.json();
    assert_eq!(body["items"][0]["forge_kind"], json!("github"));
    assert_eq!(
        body["items"][0]["forge_address"],
        json!("https://github.com")
    );
    assert_eq!(body["items"][0]["effective_forge_kind"], json!("github"));
    assert_eq!(
        body["items"][0]["effective_forge_address"],
        json!("https://github.com")
    );

    let missing = send_json(
        &app,
        Method::PUT,
        "/api/admin/repos/assignment?repo=acme%2Fmissing",
        Some(json!({
            "use_default_tracker": false,
            "forge_kind": "gitlab",
            "forge_address": "https://gitlab.example"
        })),
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_admin_repo_list_shows_the_upload_forge_and_the_effective_forge_source() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    make_project()
        .repo("acme/upload")
        .upload_forge("gitlab", "https://gitlab.example")
        .create(&db)
        .await;
    make_project()
        .repo("acme/manual")
        .forge("github", "https://github.com")
        .upload_forge("gitlab", "https://gitlab.example")
        .create(&db)
        .await;
    let listed = send_json(&app, Method::GET, "/api/admin/repos", None).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());
    let body = listed.json();
    let items = body["items"].as_array().expect("the items array");
    let upload = items
        .iter()
        .find(|item| item["repo"] == json!("acme/upload"))
        .expect("the upload Repo");
    assert_eq!(upload["upload_forge_kind"], json!("gitlab"));
    assert_eq!(
        upload["upload_forge_address"],
        json!("https://gitlab.example")
    );
    assert_eq!(upload["effective_forge_kind"], json!("gitlab"));
    assert_eq!(
        upload["effective_forge_address"],
        json!("https://gitlab.example")
    );
    assert_eq!(upload["effective_forge_source"], json!("upload"));
    assert_eq!(upload["forge_kind"], json!(null));
    let manual = items
        .iter()
        .find(|item| item["repo"] == json!("acme/manual"))
        .expect("the manual Repo");
    assert_eq!(manual["upload_forge_kind"], json!("gitlab"));
    assert_eq!(manual["forge_kind"], json!("github"));
    assert_eq!(manual["effective_forge_kind"], json!("github"));
    assert_eq!(manual["effective_forge_source"], json!("manual"));
}

#[tokio::test]
async fn an_admin_clears_the_upload_forge_and_the_next_upload_sets_it_again() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    make_project()
        .repo("acme/upload")
        .upload_forge("gitlab", "https://gitlab.example")
        .create(&db)
        .await;
    let uri = "/api/admin/repos/assignment?repo=acme%2Fupload";

    let kept = send_json(
        &app,
        Method::PUT,
        uri,
        Some(json!({
            "use_default_tracker": false,
            "tracker_id": null,
            "destination": null
        })),
    )
    .await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.text());
    let body = kept.json();
    assert_eq!(body["upload_forge_kind"], json!("gitlab"));
    assert_eq!(
        body["upload_forge_address"],
        json!("https://gitlab.example")
    );
    assert_eq!(body["effective_forge_source"], json!("upload"));
    assert_eq!(
        audit_detail(&db, "repo.assign").await,
        Some(json!({
            "use_default_tracker": false,
            "tracker_id": null,
            "destination": null,
            "forge": {"change": "unchanged"},
            "upload_forge": {"change": "unchanged"}
        }))
    );

    let cleared = send_json(
        &app,
        Method::PUT,
        uri,
        Some(json!({
            "use_default_tracker": false,
            "tracker_id": null,
            "destination": null,
            "clear_upload_forge": true
        })),
    )
    .await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.text());
    let body = cleared.json();
    assert_eq!(body["upload_forge_kind"], json!(null));
    assert_eq!(body["upload_forge_address"], json!(null));
    assert_eq!(body["effective_forge_kind"], json!(null));
    assert_eq!(body["effective_forge_address"], json!(null));
    assert_eq!(body["effective_forge_source"], json!(null));
    assert_eq!(
        audit_detail(&db, "repo.assign").await,
        Some(json!({
            "use_default_tracker": false,
            "tracker_id": null,
            "destination": null,
            "forge": {"change": "unchanged"},
            "upload_forge": {"change": "cleared"}
        }))
    );
}

#[tokio::test]
async fn a_destination_with_dot_parts_is_refused_on_assignments_and_trackers() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    make_project().repo("acme/one").create(&db).await;
    for bad in [
        "..",
        "../..",
        "owner/../repo",
        "owner/./repo",
        "owner/app/",
        "owner//app",
    ] {
        let reply = send_json(
            &app,
            Method::PUT,
            "/api/admin/repos/assignment?repo=acme%2Fone",
            Some(json!({"use_default_tracker": true, "destination": bad})),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{bad}: {}",
            reply.text()
        );
        assert!(
            reply
                .text()
                .contains("destination must not contain a '.', '..' or empty path part"),
            "{bad}: {}",
            reply.text()
        );
        let created = send_json(
            &app,
            Method::POST,
            "/api/admin/trackers",
            Some(json!({
                "name": format!("Bad {bad}"),
                "kind": "github",
                "address": "https://github.com",
                "default_destination": bad
            })),
        )
        .await;
        assert_eq!(
            created.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{bad}: {}",
            created.text()
        );
        assert!(
            created
                .text()
                .contains("destination must not contain a '.', '..' or empty path part"),
            "{bad}: {}",
            created.text()
        );
    }
    let tracker = create_tracker(
        &app,
        json!({
            "name": "Docs",
            "kind": "github",
            "address": "https://github.com"
        }),
    )
    .await;
    let tracker_id = json_id(&tracker);
    let patched = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{tracker_id}"),
        Some(json!({"default_destination": "owner/../repo"})),
    )
    .await;
    assert_eq!(patched.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        patched
            .text()
            .contains("destination must not contain a '.', '..' or empty path part"),
        "{}",
        patched.text()
    );

    let nested = send_json(
        &app,
        Method::PUT,
        "/api/admin/repos/assignment?repo=acme%2Fone",
        Some(json!({"use_default_tracker": true, "destination": "group/sub/triage"})),
    )
    .await;
    assert_eq!(nested.status, StatusCode::OK, "{}", nested.text());
    assert_eq!(nested.json()["destination"], json!("group/sub/triage"));
}

#[tokio::test]
async fn a_credential_replace_whose_tracker_vanishes_before_the_update_is_not_found() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    let tracker = create_tracker(
        &app,
        json!({
            "name": "Docs",
            "kind": "github",
            "address": "https://github.com",
            "credential": "ghs_secret_token"
        }),
    )
    .await;
    let id = json_id(&tracker);
    for statement in [
        "CREATE FUNCTION skip_tracker_update() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN RETURN NULL; END; $$",
        "CREATE TRIGGER skip_tracker_update BEFORE UPDATE ON trackers \
         FOR EACH ROW EXECUTE FUNCTION skip_tracker_update()",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the suppressing trigger installs");
    }
    let reply = send_json(
        &app,
        Method::PUT,
        &format!("/api/admin/trackers/{id}/credential"),
        Some(json!({"credential": "ghs_new_token"})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
    assert_eq!(reply.json()["detail"], json!("Tracker not found"));
    let fetched = send_json(
        &app,
        Method::GET,
        &format!("/api/admin/trackers/{id}"),
        None,
    )
    .await;
    assert_eq!(fetched.status, StatusCode::OK, "{}", fetched.text());
    assert_eq!(fetched.json()["has_credential"], json!(true));
    assert_eq!(fetched.json()["credential_state"], json!("ready"));
    assert!(
        !audit_actions(&db)
            .await
            .iter()
            .any(|action| action == "tracker.credential"),
        "the refused replace writes no Audit entry"
    );
}

#[tokio::test]
async fn a_delete_whose_tracker_vanishes_between_statements_is_not_found() {
    let db = TestDb::new().await.expect("a test database");
    let base = app(&db);
    let tracker = create_tracker(
        &base,
        json!({
            "name": "Docs",
            "kind": "github",
            "address": "https://github.com"
        }),
    )
    .await;
    let id = json_id(&tracker);
    for statement in [
        "CREATE SCHEMA shadow",
        "CREATE SEQUENCE shadow.tracker_selects",
        "CREATE FUNCTION shadow.tracker_visible() RETURNS boolean LANGUAGE sql VOLATILE \
         AS $$ SELECT nextval('shadow.tracker_selects') <= 2 $$",
        "CREATE VIEW shadow.trackers AS SELECT * FROM public.trackers \
         WHERE shadow.tracker_visible()",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the vanishing view installs");
    }
    let url = format!("{}?options=-c%20search_path%3Dshadow%2Cpublic", db.url());
    let shadow_pool = Database::connect(&url)
        .await
        .expect("the shadow connection opens");
    let shadow = AdminApp {
        app: build_app(
            AppState::new(
                shadow_pool,
                Arc::new(settings(&[("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY)])),
            )
            .expect("app state"),
        ),
        cookie: base.cookie,
    };
    let reply = send_json(
        &shadow,
        Method::DELETE,
        &format!("/api/admin/trackers/{id}"),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
    assert_eq!(reply.json()["detail"], json!("Tracker not found"));
    assert!(
        trackers::tracker_row(db.connection(), id)
            .await
            .expect("the Tracker reads")
            .is_some(),
        "the rolled-back delete leaves the Tracker"
    );
    assert!(
        !audit_actions(&db)
            .await
            .iter()
            .any(|action| action == "tracker.delete"),
        "the refused delete writes no Audit entry"
    );
}

#[tokio::test]
async fn a_plugin_tracker_creates_seals_its_token_and_tests_its_contract() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/describe"))
        .and(header("authorization", "Bearer plugin-secret-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "Jira bridge",
            "contract_version": "1.0",
            "max_state_batch": 10,
            "max_body_chars": 500
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/describe"))
        .and(header(
            "authorization",
            "Bearer flakeradar-check-invalid-token",
        ))
        .respond_with(ResponseTemplate::new(401).set_body_raw(
            json!({"type": "about:blank", "title": "Unauthorized", "status": 401}).to_string(),
            "application/problem+json",
        ))
        .mount(&server)
        .await;
    let created = create_tracker(
        &app,
        json!({
            "name": "Jira",
            "kind": "plugin",
            "address": server.uri(),
            "default_destination": "QA",
            "credential": "plugin-secret-token"
        }),
    )
    .await;
    assert_eq!(created["kind"], json!("plugin"));
    assert_eq!(created["credential_state"], json!("ready"));
    assert_eq!(created["default_destination"], json!("QA"));
    assert!(!created.to_string().contains("plugin-secret-token"));
    let id = json_id(&created);
    let tested = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/trackers/{id}/test"),
        None,
    )
    .await;
    assert_eq!(tested.status, StatusCode::OK, "{}", tested.text());
    assert_eq!(tested.json()["ok"], json!(true));
    assert_eq!(
        tested.json()["detail"],
        json!("Connected to Jira bridge (contract 1.0)")
    );
    assert!(!tested.text().contains("plugin-secret-token"));
    let actions = audit_actions(&db).await;
    assert!(actions.iter().any(|action| action == "tracker.create"));
    assert!(!actions.iter().any(|action| action == "tracker.test"));
}

#[tokio::test]
async fn changing_a_trackers_address_clears_its_pending_write_keys() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    let tracker = create_tracker(
        &app,
        json!({
            "name": "Jira",
            "kind": "plugin",
            "address": "https://old.example",
            "default_destination": "QA",
            "credential": "plugin-token"
        }),
    )
    .await;
    let id = json_id(&tracker);
    let project = make_project()
        .repo("acme/app")
        .project("default")
        .create(&db)
        .await;
    let test = make_test_case(&project).create(&db).await.id;
    let _ = flakeradar_db::tracker_write_keys::key_for(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        flakeradar_db::tracker_write_keys::Operation::Create,
        id,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("a pending key");
    let count = || async {
        db.connection()
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT count(*)::BIGINT AS value FROM tracker_write_keys WHERE tracker_id = $1",
                [sea_orm::Value::from(id)],
            ))
            .await
            .expect("the count reads")
            .expect("one row")
            .try_get::<i64>("", "value")
            .expect("a count")
    };
    assert_eq!(count().await, 1);
    let patched = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"address": "https://new.example"})),
    )
    .await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.text());
    assert_eq!(count().await, 0);
}

#[tokio::test]
async fn a_forgejo_tracker_can_be_created_and_its_kind_changed() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    let created = create_tracker(
        &app,
        json!({
            "name": "Codeberg",
            "kind": "forgejo",
            "address": "https://codeberg.org/forgejo/",
            "credential": "forgejo_secret_token"
        }),
    )
    .await;
    assert_eq!(created["kind"], json!("forgejo"));
    assert_eq!(created["address"], json!("https://codeberg.org/forgejo"));
    assert_eq!(created["credential_state"], json!("ready"));
    let id = json_id(&created);
    let changed = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"kind": "github"})),
    )
    .await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.text());
    assert_eq!(changed.json()["kind"], json!("github"));
    assert_eq!(changed.json()["has_credential"], json!(false));
    let plugin = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"kind": "plugin"})),
    )
    .await;
    assert_eq!(plugin.status, StatusCode::OK, "{}", plugin.text());
    assert_eq!(plugin.json()["kind"], json!("plugin"));
    assert_eq!(plugin.json()["has_credential"], json!(false));
}

#[tokio::test]
async fn changing_a_github_tracker_to_gitlab_refuses_stored_labels_with_a_comma() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    let created = create_tracker(
        &app,
        json!({
            "name": "GitHub comma",
            "kind": "github",
            "address": "https://github.com",
            "issue_label": "won't fix, ever"
        }),
    )
    .await;
    let id = json_id(&created);
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"kind": "gitlab"})),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    assert!(reply.text().contains("commas"), "{}", reply.text());
    let stored = trackers::list_trackers(db.connection())
        .await
        .expect("trackers read")
        .into_iter()
        .find(|tracker| tracker.id == id)
        .expect("the Tracker exists");
    assert_eq!(stored.kind, flakeradar_core::tracker::TrackerKind::GitHub);
}

#[tokio::test]
async fn an_admin_creates_a_gitlab_tracker_with_its_web_address() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    let created = create_tracker(
        &app,
        json!({
            "name": "GitLab",
            "kind": "gitlab",
            "address": "https://gitlab.com/",
            "credential": "glpat_secret_token"
        }),
    )
    .await;
    assert_eq!(created["kind"], json!("gitlab"));
    assert_eq!(created["address"], json!("https://gitlab.com"));
    assert_eq!(created["has_credential"], json!(true));
    assert!(!created.to_string().contains("glpat_secret_token"));
}

#[tokio::test]
async fn an_admin_cannot_save_a_gitlab_label_with_a_comma() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    for field in ["issue_label", "declined_label"] {
        let mut body = json!({
            "name": format!("GitLab-{field}"),
            "kind": "gitlab",
            "address": "https://gitlab.com",
            "credential": "glpat_secret_token",
        });
        body[field] = json!("won't fix, ever");
        let reply = send_json(&app, Method::POST, "/api/admin/trackers", Some(body)).await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text()
        );
        assert!(reply.text().contains("commas"), "{}", reply.text());
    }
    let created = create_tracker(
        &app,
        json!({
            "name": "GitLab ok",
            "kind": "gitlab",
            "address": "https://gitlab.com",
            "credential": "glpat_secret_token",
        }),
    )
    .await;
    let id = json_id(&created);
    let reply = send_json(
        &app,
        Method::PATCH,
        &format!("/api/admin/trackers/{id}"),
        Some(json!({"issue_label": "a,b"})),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
}

/// The same app over connections that read `shadow.trackers` for `trackers`.
async fn shadowed(db: &TestDb, base: &AdminApp, condition: &str) -> AdminApp {
    for statement in [
        "CREATE SCHEMA shadow".to_owned(),
        "CREATE SEQUENCE shadow.locks".to_owned(),
        format!("CREATE VIEW shadow.trackers AS SELECT * FROM public.trackers WHERE {condition}"),
    ] {
        db.connection()
            .execute_unprepared(&statement)
            .await
            .expect("the shadow view installs");
    }
    let pool = Database::connect(format!(
        "{}?options=-c%20search_path%3Dshadow%2Cpublic",
        db.url()
    ))
    .await
    .expect("the shadow connection opens");
    let config = Arc::new(settings(&[("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY)]));
    AdminApp {
        app: build_app(AppState::new(pool, config).expect("app state")),
        cookie: base.cookie.clone(),
    }
}

#[tokio::test]
async fn an_update_whose_tracker_vanishes_between_statements_is_not_found() {
    // The row vanishes from the counts, then from the second locked read.
    for condition in [
        "current_query() NOT LIKE '%AS has_credential%FROM trackers WHERE id = $1'",
        "CASE WHEN current_query() LIKE '%FOR UPDATE' \
         THEN nextval('shadow.locks') < 2 ELSE true END",
    ] {
        let db = TestDb::new().await.expect("a test database");
        let base = app(&db);
        let tracker = create_tracker(
            &base,
            json!({"name": "Docs", "kind": "github", "address": "https://github.com"}),
        )
        .await;
        let id = json_id(&tracker);
        let shadow = shadowed(&db, &base, condition).await;
        let reply = send_json(
            &shadow,
            Method::PATCH,
            &format!("/api/admin/trackers/{id}"),
            Some(json!({"name": "Renamed"})),
        )
        .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
        let stored = trackers::tracker_row(db.connection(), id)
            .await
            .expect("the Tracker reads")
            .expect("the Tracker stays");
        assert_eq!(stored.name, "Docs");
        assert!(
            !audit_actions(&db)
                .await
                .iter()
                .any(|action| action == "tracker.update"),
            "the refused update writes no Audit entry"
        );
    }
}

#[tokio::test]
async fn a_patch_with_an_unknown_or_wrongly_typed_field_is_refused() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    let tracker = create_tracker(
        &app,
        json!({"name": "Docs", "kind": "github", "address": "https://github.com"}),
    )
    .await;
    let id = json_id(&tracker);
    for (body, needle) in [
        (json!({"nmae": "Typo"}), "unknown field `nmae`"),
        (json!({"enabled": "no"}), "expected a boolean"),
    ] {
        let reply = send_json(
            &app,
            Method::PATCH,
            &format!("/api/admin/trackers/{id}"),
            Some(body),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text()
        );
        assert!(reply.text().contains(needle), "{}", reply.text());
    }
}

#[tokio::test]
async fn a_missing_or_plugin_tracker_and_a_failed_insert_answer_their_status() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db);
    for action in ["enable", "disable"] {
        let reply = send_json(
            &app,
            Method::POST,
            &format!("/api/admin/trackers/999999/{action}"),
            None,
        )
        .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
    }

    let plugin = flakeradar_test_support::make_tracker()
        .name("Triage")
        .kind("plugin")
        .default_destination("QA")
        .is_default(false)
        .create(&db)
        .await;
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/admin/trackers/{}/test", plugin.id),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.text());
    assert!(
        reply.text().contains("the Tracker has no credential"),
        "{}",
        reply.text()
    );

    db.connection()
        .execute_unprepared(
            "ALTER TABLE trackers ADD CONSTRAINT ck_no_more CHECK (name <> 'Refused')",
        )
        .await
        .expect("the constraint installs");
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/trackers",
        Some(json!({"name": "Refused", "kind": "github", "address": "https://github.com"})),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        reply.text()
    );
    assert!(!reply.text().contains("ck_no_more"), "{}", reply.text());
}

#[tokio::test]
async fn a_delete_whose_counts_vanish_and_a_gitlab_patch_of_no_tracker_are_not_found() {
    let db = TestDb::new().await.expect("a test database");
    let base = app(&db);
    let tracker = create_tracker(
        &base,
        json!({"name": "Docs", "kind": "github", "address": "https://github.com"}),
    )
    .await;
    let id = json_id(&tracker);
    let missing = send_json(
        &base,
        Method::PATCH,
        "/api/admin/trackers/999999",
        Some(json!({"kind": "gitlab"})),
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.text());
    let shadow = shadowed(
        &db,
        &base,
        "current_query() NOT LIKE '%AS has_credential%FROM trackers WHERE id = $1'",
    )
    .await;
    let reply = send_json(
        &shadow,
        Method::DELETE,
        &format!("/api/admin/trackers/{id}"),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
    assert!(
        trackers::tracker_row(db.connection(), id)
            .await
            .expect("the Tracker reads")
            .is_some(),
        "the refused delete leaves the Tracker"
    );
}
