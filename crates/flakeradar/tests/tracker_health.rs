//! Tracker health through `/api/auth/state` and `/metrics`.
//!
//! The banner and the gauge share one SQL predicate: an enabled Tracker is
//! failing exactly when it has a recorded error. A Tracker whose credential was
//! never entered is healthy; one whose stored credential cannot be opened is
//! marked failed at start-up.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or an answer is not what it should be"
)]

use axum::Router;
use axum::http::{Method, StatusCode};
use flakeradar::totp_key::{TotpKey, TotpKeys};
use flakeradar::trackers::credential::prepare_credentials;
use flakeradar_core::auth::AccessLevel;
use flakeradar_db::trackers;
use flakeradar_test_support::{
    FIXTURE_INSTANT, Reply, TEST_KEY, TestDb, app, make_tracker, request_with_headers, send,
    sign_in,
};
use sea_orm::{ConnectionTrait as _, DbBackend, Statement};
use serde_json::json;

async fn auth_state(app: &Router, cookie: &str) -> Reply {
    request_with_headers(app, Method::GET, "/api/auth/state", &[("cookie", cookie)]).await
}

async fn metrics(app: &Router, token: &str) -> Reply {
    request_with_headers(app, Method::GET, "/metrics", &[("x-api-key", token)]).await
}

fn has_sample(reply: &Reply, sample: &str) -> bool {
    reply.text().lines().any(|line| line == sample)
}

#[tokio::test]
async fn banner_and_metric_follow_the_shared_failing_predicate() {
    let db = TestDb::new().await.expect("a test database");
    let _ = make_tracker()
        .name("NoCred")
        .is_default(false)
        .create(&db)
        .await;
    let failing = make_tracker()
        .name("Failing")
        .is_default(false)
        .create(&db)
        .await;
    let disabled = make_tracker()
        .name("Disabled")
        .is_default(false)
        .create(&db)
        .await;
    let _ = make_tracker()
        .name("Healthy")
        .is_default(false)
        .create(&db)
        .await;
    trackers::mark_tracker_error(
        db.connection(),
        failing.id,
        FIXTURE_INSTANT,
        "401 Bad credentials",
    )
    .await
    .expect("the failure stores");
    trackers::mark_tracker_error(db.connection(), disabled.id, FIXTURE_INSTANT, "boom")
        .await
        .expect("the failure stores");

    let admin = sign_in(&db, AccessLevel::Admin, None);
    let reader = sign_in(&db, AccessLevel::Read, None);
    let router = app(&db, &[]);

    let state = auth_state(&router, &admin.cookie).await;
    assert_eq!(state.status, StatusCode::OK, "{}", state.text());
    assert_eq!(
        state.json()["warnings"],
        json!([{"code": "tracker_failing", "trackers": ["Disabled", "Failing"]}])
    );
    let reply = metrics(&router, &reader.token).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    for sample in [
        "flakeradar_tracker_failing{tracker=\"Disabled\"} 1",
        "flakeradar_tracker_failing{tracker=\"Failing\"} 1",
        "flakeradar_tracker_failing{tracker=\"Healthy\"} 0",
        "flakeradar_tracker_failing{tracker=\"NoCred\"} 0",
    ] {
        assert!(
            has_sample(&reply, sample),
            "missing {sample}: {}",
            reply.text()
        );
    }

    // Disabling a failing Tracker takes it out of both the banner and the gauge.
    trackers::set_tracker_enabled(db.connection(), disabled.id, false, FIXTURE_INSTANT)
        .await
        .expect("the Tracker disables")
        .expect("the Tracker exists");
    let state = auth_state(&router, &admin.cookie).await;
    assert_eq!(
        state.json()["warnings"],
        json!([{"code": "tracker_failing", "trackers": ["Failing"]}])
    );
    let reply = metrics(&router, &reader.token).await;
    assert!(has_sample(
        &reply,
        "flakeradar_tracker_failing{tracker=\"Failing\"} 1"
    ));
    assert!(!has_sample(
        &reply,
        "flakeradar_tracker_failing{tracker=\"Disabled\"} 1"
    ));
    assert!(!reply.text().contains("tracker=\"Disabled\""));

    // A successful call clears the warning and returns the gauge to zero.
    trackers::mark_tracker_success(db.connection(), failing.id, FIXTURE_INSTANT)
        .await
        .expect("the success stores");
    let state = auth_state(&router, &admin.cookie).await;
    assert_eq!(state.json()["warnings"], json!([]));
    let reply = metrics(&router, &reader.token).await;
    assert!(has_sample(
        &reply,
        "flakeradar_tracker_failing{tracker=\"Failing\"} 0"
    ));
}

#[tokio::test]
async fn an_unreadable_credential_fails_but_a_tracker_without_one_does_not() {
    let db = TestDb::new().await.expect("a test database");
    let _ = make_tracker()
        .name("NoCred")
        .is_default(false)
        .create(&db)
        .await;
    let _ = make_tracker()
        .name("Locked")
        .is_default(false)
        .credential("ghs_secret_token")
        .create(&db)
        .await;
    let admin = sign_in(&db, AccessLevel::Admin, None);
    let reader = sign_in(&db, AccessLevel::Read, None);
    let router = app(&db, &[]);

    let state = auth_state(&router, &admin.cookie).await;
    assert_eq!(state.json()["warnings"], json!([]));
    let reply = metrics(&router, &reader.token).await;
    assert!(has_sample(
        &reply,
        "flakeradar_tracker_failing{tracker=\"NoCred\"} 0"
    ));
    assert!(has_sample(
        &reply,
        "flakeradar_tracker_failing{tracker=\"Locked\"} 0"
    ));

    // Start-up with no key cannot open the stored credential and marks it failed.
    prepare_credentials(db.connection(), &TotpKeys::default())
        .await
        .expect("prepare answers without stopping the server");
    let state = auth_state(&router, &admin.cookie).await;
    assert_eq!(
        state.json()["warnings"],
        json!([{"code": "tracker_failing", "trackers": ["Locked"]}])
    );
    let reply = metrics(&router, &reader.token).await;
    assert!(has_sample(
        &reply,
        "flakeradar_tracker_failing{tracker=\"Locked\"} 1"
    ));
    assert!(has_sample(
        &reply,
        "flakeradar_tracker_failing{tracker=\"NoCred\"} 0"
    ));
}

#[tokio::test]
async fn a_repair_of_the_credential_clears_the_last_error() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = make_tracker()
        .name("Broken")
        .credential("ghs_old_token")
        .create(&db)
        .await;
    let admin = sign_in(&db, AccessLevel::Admin, None);
    let router = app(&db, &[("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY)]);
    let fail = || async {
        trackers::mark_tracker_error(db.connection(), tracker.id, FIXTURE_INSTANT, "401")
            .await
            .expect("the failure stores");
        let state = auth_state(&router, &admin.cookie).await;
        assert_eq!(state.json()["warnings"][0]["code"], "tracker_failing");
    };
    let headers = [
        ("cookie", admin.cookie.as_str()),
        ("origin", "http://localhost:5173"),
        ("host", "localhost:5173"),
        ("content-type", "application/json"),
    ];
    for (method, uri, body) in [
        (
            Method::PUT,
            format!("/api/admin/trackers/{}/credential", tracker.id),
            json!({"credential": "ghs_new_token"}),
        ),
        // A new address removes the credential, and its error with it.
        (
            Method::PATCH,
            format!("/api/admin/trackers/{}", tracker.id),
            json!({"address": "https://github.example"}),
        ),
    ] {
        fail().await;
        let mut request = axum::http::Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let reply = send(
            &router,
            request
                .body(axum::body::Body::from(body.to_string()))
                .expect("a request"),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        assert_eq!(reply.json()["last_error"], json!(null));
        assert_eq!(reply.json()["last_error_at"], json!(null));
        let state = auth_state(&router, &admin.cookie).await;
        assert_eq!(state.json()["warnings"], json!([]));
    }
}

#[tokio::test]
async fn sealing_under_a_new_key_clears_the_last_error() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = make_tracker()
        .name("Rotated")
        .credential("ghs_old_token")
        .create(&db)
        .await;
    trackers::mark_tracker_error(db.connection(), tracker.id, FIXTURE_INSTANT, "boom")
        .await
        .expect("the failure stores");
    let keys = TotpKeys {
        current: TotpKey::from_base64("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE="),
        previous: TotpKey::from_base64(TEST_KEY),
    };
    prepare_credentials(db.connection(), &keys)
        .await
        .expect("prepare seals again");
    let row = trackers::tracker_row(db.connection(), tracker.id)
        .await
        .expect("the Tracker reads")
        .expect("the Tracker exists");
    assert_eq!(row.last_error, None);
    assert_eq!(row.last_error_at, None);
}

#[tokio::test]
async fn metric_escapes_a_tracker_name_with_quote_backslash_and_newline() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = make_tracker()
        .name("a\"b\\c\nd")
        .is_default(false)
        .create(&db)
        .await;
    trackers::mark_tracker_error(db.connection(), tracker.id, FIXTURE_INSTANT, "boom")
        .await
        .expect("the failure stores");
    let reader = sign_in(&db, AccessLevel::Read, None);
    let router = app(&db, &[]);
    let reply = metrics(&router, &reader.token).await;
    assert!(
        has_sample(
            &reply,
            "flakeradar_tracker_failing{tracker=\"a\\\"b\\\\c\\nd\"} 1"
        ),
        "{}",
        reply.text()
    );
}

#[tokio::test]
async fn non_admin_state_never_reads_trackers() {
    let db = TestDb::new().await.expect("a test database");
    let reader = sign_in(&db, AccessLevel::Read, None);
    db.connection()
        .execute_raw(Statement::from_string(
            DbBackend::Postgres,
            "DROP TABLE trackers CASCADE".to_owned(),
        ))
        .await
        .expect("the trackers table drops");
    let router = app(&db, &[]);
    let state = auth_state(&router, &reader.cookie).await;
    assert_eq!(state.status, StatusCode::OK, "{}", state.text());
    assert_eq!(state.json().get("warnings"), None);
}

#[tokio::test]
async fn admin_state_and_metrics_report_a_tracker_health_query_failure() {
    let db = TestDb::new().await.expect("a test database");
    let admin = sign_in(&db, AccessLevel::Admin, None);
    let reader = sign_in(&db, AccessLevel::Read, None);
    db.connection()
        .execute_raw(Statement::from_string(
            DbBackend::Postgres,
            "DROP TABLE trackers CASCADE".to_owned(),
        ))
        .await
        .expect("the trackers table drops");
    let router = app(&db, &[]);
    let state = auth_state(&router, &admin.cookie).await;
    assert_eq!(state.status, StatusCode::INTERNAL_SERVER_ERROR);
    let reply = metrics(&router, &reader.token).await;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply.text(), "");
}
