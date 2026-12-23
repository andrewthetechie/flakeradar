//! Enforcement properties beyond the route table: response caching, no Repo
//! existence oracle, and the removed-settings warning.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when an enforcement property does not hold"
)]

use axum::http::{Method, StatusCode};
use flakeradar_core::auth::AccessLevel;
use flakeradar_test_support::{
    Reply, TestDb, make_junit, make_project, make_test_case, request, request_with_headers, sign_in,
};

fn header_free_of_etag(reply: &Reply, what: &str) {
    assert_eq!(reply.header("etag"), None, "{what} carries no ETag");
    assert_eq!(
        reply.header("cache-control").as_deref(),
        Some("no-store"),
        "{what} is not stored"
    );
}

#[tokio::test]
async fn data_and_error_responses_are_never_stored_and_carry_no_etag() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    make_test_case(&project).name("t").create(&db).await;
    let caller = sign_in(&db, AccessLevel::Read, Some(&["acme/app"]));
    let limited = sign_in(&db, AccessLevel::Read, Some(&["acme/app"]));
    let app = flakeradar_test_support::app(&db, &[]);

    let ok = request_with_headers(
        &app,
        Method::GET,
        "/api/repos",
        &[("x-api-key", &caller.token)],
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK);
    header_free_of_etag(&ok, "GET /api/repos");

    let missing = request_with_headers(
        &app,
        Method::GET,
        "/api/tests/999999/history",
        &[("x-api-key", &caller.token)],
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    header_free_of_etag(&missing, "a 404");

    let unauthorized = request(&app, Method::GET, "/api/repos").await;
    assert_eq!(unauthorized.status, StatusCode::UNAUTHORIZED);
    header_free_of_etag(&unauthorized, "an anonymous 401");

    let forbidden = request_with_headers(
        &app,
        Method::GET,
        "/metrics",
        &[("x-api-key", &limited.token)],
    )
    .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);
    header_free_of_etag(&forbidden, "a limited metrics 403");
}

#[tokio::test]
async fn a_scoped_caller_cannot_tell_an_outside_repo_from_a_missing_one() {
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
    let outside = make_test_case(&two).name("two_test").create(&db).await;
    let caller = sign_in(&db, AccessLevel::Write, Some(&["acme/one"]));
    let app = flakeradar_test_support::app(&db, &[]);
    let headers = [("x-api-key", caller.token.as_str())];

    for template in [
        "/api/tests?repo={repo}",
        "/api/tests?repo={repo}&include_stable=true",
        "/api/summary?repo={repo}",
        "/api/jobs/summary?repo={repo}",
        "/api/quarantine?repo={repo}&project=default",
        "/api/ci-runs/run/failures?repo={repo}",
    ] {
        let existing = request_with_headers(
            &app,
            Method::GET,
            &template.replace("{repo}", "acme/two"),
            &headers,
        )
        .await;
        let missing = request_with_headers(
            &app,
            Method::GET,
            &template.replace("{repo}", "acme/three"),
            &headers,
        )
        .await;
        assert_eq!(existing.status, missing.status, "{template}");
        assert_eq!(existing.body, missing.body, "{template}");
        assert_eq!(existing.headers, missing.headers, "{template}");
        assert!(!existing.text().contains("acme/two"), "{template}");
        header_free_of_etag(&existing, template);
    }

    // A detail id outside the Scope answers what a missing id answers.
    let existing_detail = request_with_headers(
        &app,
        Method::GET,
        &format!("/api/tests/{}/history", outside.id),
        &headers,
    )
    .await;
    let missing_detail =
        request_with_headers(&app, Method::GET, "/api/tests/999999/history", &headers).await;
    assert_eq!(existing_detail.status, StatusCode::NOT_FOUND);
    assert_eq!(existing_detail.status, missing_detail.status);
    assert_eq!(existing_detail.body, missing_detail.body);
    assert!(!existing_detail.text().contains("two_test"));

    // An upload outside the Scope gets the one message, whether the Repo exists.
    let body = make_junit(&[("t1", "passed")]);
    let existing_upload = flakeradar_test_support::post(
        &app,
        "/api/ingest?repo=acme/two&commit_sha=abc&project=default",
        &[
            ("x-api-key", &caller.token),
            ("content-type", "application/xml"),
        ],
        body.clone(),
    )
    .await;
    let missing_upload = flakeradar_test_support::post(
        &app,
        "/api/ingest?repo=acme/three&commit_sha=abc&project=default",
        &[
            ("x-api-key", &caller.token),
            ("content-type", "application/xml"),
        ],
        body,
    )
    .await;
    assert_eq!(existing_upload.status, StatusCode::FORBIDDEN);
    assert_eq!(existing_upload.status, missing_upload.status);
    assert_eq!(existing_upload.body, missing_upload.body);
    assert_eq!(
        existing_upload.json(),
        serde_json::json!({"detail": "This credential does not cover that Repo."})
    );
}

#[test]
fn removed_auth_settings_warn_at_start_and_do_not_refuse_to_start() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let port = listener.local_addr().expect("an address").port();
    drop(listener);
    let directory = std::env::temp_dir().join(format!("flakeradar-removed-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a scratch directory");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_flakeradar"))
        .arg("healthcheck")
        .current_dir(&directory)
        .env_clear()
        .env("FLAKERADAR_API_TOKEN", "stale-secret")
        .env("FLAKERADAR_ALLOW_INSECURE", "1")
        .env("FLAKERADAR_PORT", port.to_string())
        .output()
        .expect("the binary runs");
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        printed.contains("removed authentication settings are ignored"),
        "{printed}"
    );
    assert!(printed.contains("Users and API tokens"), "{printed}");
    assert!(printed.contains("docs/upgrading-to-0.5.md"), "{printed}");
    assert!(!printed.contains("stale-secret"), "{printed}");
    assert!(
        !printed.contains("default 'changeme'"),
        "there is no shipped-token refusal: {printed}"
    );
    let _ = std::fs::remove_dir_all(&directory);
}
