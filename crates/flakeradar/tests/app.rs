//! The app shell: health, the 404 body, the trailing-slash redirect, CORS, the
//! request log and the documentation routes.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the app answers something else"
)]

use std::net::SocketAddr;

use axum::extract::ConnectInfo;
use axum::http::{Method, StatusCode};
use flakeradar::app::AppState;
use flakeradar::app::build_app;
use flakeradar_core::auth::AccessLevel;
use flakeradar_test_support::{CapturedLog, TestDb, app, get, post, request, send, settings};

use serde_json::json;

#[tokio::test]
async fn health_answers_ok() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = get(&app(&db, &[]), "/api/health").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json(), json!({"status": "ok"}));
    assert_eq!(
        reply.header("content-type").as_deref(),
        Some("application/json")
    );
}

#[tokio::test]
async fn an_unknown_path_is_closed_until_a_caller_authenticates() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = app(&db, &[]);
    // An unknown path is not a static asset or UI page, so it is closed by default.
    let reply = get(&app, "/nowhere").await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.json(), json!({"detail": "Authentication required"}));
    let caller = flakeradar_test_support::sign_in(&db, AccessLevel::Read, None);
    let reply = flakeradar_test_support::request_with_headers(
        &app,
        Method::GET,
        "/nowhere",
        &[("x-api-key", &caller.token)],
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.json(), json!({"detail": "Not Found"}));
    assert_eq!(
        reply.header("content-type").as_deref(),
        Some("application/json")
    );

    // The root is an open UI path and is not redirected to an empty path.
    let reply = get(&app, "/").await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.json(), json!({"detail": "Not Found"}));
}

#[tokio::test]
async fn a_trailing_slash_redirects_to_the_path_without_it() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = app(&db, &[]);
    let reply = get(&app, "/api/health/").await;
    assert_eq!(reply.status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(reply.header("location").as_deref(), Some("/api/health"));
    // The redirect carries no body and no content type.
    assert_eq!(reply.body, Vec::<u8>::new());
    assert_eq!(reply.header("content-type"), None);

    let reply = get(&app, "/api/health/?repo=o%2Fr").await;
    assert_eq!(reply.status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/api/health?repo=o%2Fr")
    );

    // A closed path without a credential is 401 before the redirect.
    let reply = get(&app, "/api/tests/").await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    // With a credential the redirect does not check whether the target exists:
    // the client asked for a different resource.
    let caller = flakeradar_test_support::sign_in(&db, AccessLevel::Read, None);
    let reply = flakeradar_test_support::request_with_headers(
        &app,
        Method::GET,
        "/api/tests/",
        &[("x-api-key", &caller.token)],
    )
    .await;
    assert_eq!(reply.status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(reply.header("location").as_deref(), Some("/api/tests"));
}

#[tokio::test]
async fn a_method_a_path_does_not_answer_is_a_405_with_the_documented_body() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = app(&db, &[]);
    let reply = request(&app, Method::POST, "/api/health").await;
    assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(reply.json(), json!({"detail": "Method Not Allowed"}));
    assert_eq!(
        reply.header("content-type").as_deref(),
        Some("application/json")
    );
    // The answer names the methods the path does answer.
    let allow = reply.header("allow").expect("the answer names its methods");
    assert!(allow.contains("GET"), "{allow}");
}

#[tokio::test]
async fn a_guarded_route_refuses_a_missing_or_wrong_credential() {
    // The gate's own contract is pinned here: a missing or wrong credential is
    // one uniform 401 body, and a real API token is let through.
    let db = TestDb::new().await.expect("a test database is available");
    let token = flakeradar_test_support::sign_in(&db, AccessLevel::Write, None).token;
    let state = AppState::new(db.connection().clone(), std::sync::Arc::new(settings(&[])))
        .expect("the app state builds");
    let app = axum::Router::new()
        .route("/guarded", axum::routing::get(|| async { "opened" }))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            flakeradar::middleware::require_authenticated,
        ))
        .with_state(state);

    let reply = get(&app, "/guarded").await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.json(), json!({"detail": "Authentication required"}));
    assert_eq!(
        reply.header("content-type").as_deref(),
        Some("application/json")
    );

    for presented in ["wrong-token", "right-tokeN", "right-token "] {
        let request = axum::http::Request::builder()
            .uri("/guarded")
            .header("x-api-key", presented)
            .body(axum::body::Body::empty())
            .expect("the fixture request builds");
        let reply = send(&app, request).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{presented:?}");
        assert_eq!(reply.json(), json!({"detail": "Authentication required"}));
    }

    let request = axum::http::Request::builder()
        .uri("/guarded")
        .header("x-api-key", token)
        .body(axum::body::Body::empty())
        .expect("the fixture request builds");
    let reply = send(&app, request).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.text(), "opened");
}

#[tokio::test]
async fn the_openapi_document_lists_every_route() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = get(&app(&db, &[]), "/openapi.json").await;
    assert_eq!(reply.status, StatusCode::OK);
    let document = reply.json();
    assert_eq!(document["info"]["title"], json!("FlakeRadar"));
    assert_eq!(
        document["info"]["version"],
        json!(env!("CARGO_PKG_VERSION"))
    );
    for path in ["/api/health", "/api/health/ready", "/metrics"] {
        assert!(
            document["paths"].get(path).is_some(),
            "{path} is missing from the document"
        );
    }
}

#[tokio::test]
async fn the_docs_page_renders_the_document_with_a_local_bundle() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = app(&db, &[]);
    let reply = get(&app, "/docs").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.header("content-type").as_deref(),
        Some("text/html; charset=utf-8")
    );
    let html = reply.text();
    assert!(html.contains("/docs/redoc.standalone.js"), "{html}");
    assert!(html.contains("/openapi.json"), "{html}");
    assert!(!html.contains("http://"), "{html}");
    assert!(!html.contains("https://"), "{html}");

    let bundle = get(&app, "/docs/redoc.standalone.js").await;
    assert_eq!(bundle.status, StatusCode::OK);
    assert_eq!(
        bundle.header("content-type").as_deref(),
        Some("text/javascript; charset=utf-8")
    );
    assert!(bundle.text().contains("Redoc"));
}

#[tokio::test]
async fn a_configured_origin_may_read_the_api_and_another_may_not() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = app(
        &db,
        &[(
            "FLAKERADAR_CORS_ORIGINS",
            "http://localhost:5173,https://app.example.com",
        )],
    );
    let request = axum::http::Request::builder()
        .method(Method::OPTIONS)
        .uri("/api/health")
        .header("origin", "https://app.example.com")
        .header("access-control-request-method", "GET")
        .body(axum::body::Body::empty())
        .expect("the fixture request builds");
    let reply = send(&app, request).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.header("access-control-allow-origin").as_deref(),
        Some("https://app.example.com")
    );
    assert_eq!(reply.header("access-control-allow-credentials"), None);

    let request = axum::http::Request::builder()
        .method(Method::OPTIONS)
        .uri("/api/health")
        .header("origin", "https://elsewhere.example.com")
        .header("access-control-request-method", "GET")
        .body(axum::body::Body::empty())
        .expect("the fixture request builds");
    let reply = send(&app, request).await;
    assert_eq!(reply.header("access-control-allow-origin"), None);
}

#[tokio::test]
async fn the_request_log_names_the_path_and_never_the_query() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = app(&db, &[]);
    let captured = CapturedLog::install();
    let reply = get(&app, "/api/health?repo=o%2Fr&X-API-Key=secret").await;
    assert_eq!(reply.status, StatusCode::OK);

    let logged = captured.lines();
    assert!(logged.contains("path=/api/health"), "{logged}");
    assert!(!logged.contains("secret"), "{logged}");
    assert!(!logged.contains("repo="), "{logged}");
    assert!(logged.contains("status=200"), "{logged}");
}

#[tokio::test]
async fn the_json_body_limit_is_twenty_megabytes() {
    let db = TestDb::new().await.expect("a test database is available");
    // The body limit is app middleware, so a route that reads a body is
    // registered before it, exactly as `build_app` does with its own routes.
    let settings = settings(&[]);
    let state = AppState::new(
        db.connection().clone(),
        std::sync::Arc::new(settings.clone()),
    )
    .expect("the app state builds");
    let app = flakeradar::app::with_common_layers(
        axum::Router::new().route(
            "/echo",
            axum::routing::post(|body: axum::body::Bytes| async move { body.len().to_string() }),
        ),
        &settings,
    )
    .with_state(state);

    let inside = "a".repeat(flakeradar::app::JSON_BODY_LIMIT);
    let reply = post(
        &app,
        "/echo",
        &[("content-type", "application/json")],
        inside,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);

    let over = "a".repeat(flakeradar::app::JSON_BODY_LIMIT + 1);
    let reply = post(&app, "/echo", &[("content-type", "application/json")], over).await;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn the_app_is_built_over_the_state_it_is_given() {
    let db = TestDb::new().await.expect("a test database is available");
    // The token reaches the app through the state, so this also proves the state
    // is attached before the first request rather than after.
    let state = AppState::new(db.connection().clone(), std::sync::Arc::new(settings(&[])))
        .expect("the app state builds");
    let app = build_app(state);
    let reply = get(&app, "/api/health").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json(), json!({"status": "ok"}));
}

#[tokio::test]
async fn the_app_state_debug_names_no_database_password() {
    let db = TestDb::new().await.expect("a test database is available");
    let state = AppState::new(
        db.connection().clone(),
        std::sync::Arc::new(settings(&[
            (
                "FLAKERADAR_DATABASE_URL",
                "postgresql://flakeradar:s3cret-password@db:5432/flakeradar",
            ),
            (
                "FLAKERADAR_WEBHOOK_URLS",
                "https://hooks.example.com/T000/B000/xyz",
            ),
        ])),
    )
    .expect("the app state builds");
    let printed = format!("{state:?}");
    // The state derives `Debug` over the settings, so every credential in them
    // reaches any log line that prints it unless the field redacts itself.
    assert!(!printed.contains("s3cret-password"), "{printed}");
    assert!(!printed.contains("hooks.example.com"), "{printed}");
    assert!(printed.contains("Secret(..)"), "{printed}");
}

#[tokio::test]
async fn a_trailing_slash_redirect_never_leaves_the_origin() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = app(&db, &[]);
    let caller = flakeradar_test_support::sign_in(&db, AccessLevel::Read, None);
    let headers = [("cookie", caller.cookie.as_str())];
    for path in [
        "//x/",
        "///x/",
        "//x/y/",
        "//x/?next=https://evil.example/",
        "/%2fx/",
        "/%2F%2Fx/",
        "/%5cx/",
        "/%5Cx/",
        "/a/%2f%2fevil/",
    ] {
        let reply =
            flakeradar_test_support::request_with_headers(&app, Method::GET, path, &headers).await;
        if path == "/a/%2f%2fevil/" {
            // A safe path with an encoded slash after its first segment still
            // redirects, and the Location stays on this origin.
            assert_eq!(reply.status, StatusCode::TEMPORARY_REDIRECT, "{path}");
            assert_eq!(
                reply.header("location").as_deref(),
                Some("/a/%2f%2fevil"),
                "{path}"
            );
            continue;
        }
        assert_eq!(
            reply.status,
            StatusCode::NOT_FOUND,
            "{path} -> {}",
            reply.text()
        );
        assert_eq!(reply.header("location"), None, "{path} set a Location");
    }
}

#[tokio::test]
async fn x_forwarded_for_from_an_untrusted_peer_warns_once_per_start() {
    let db = TestDb::new().await.expect("a test database is available");
    let first_app = app(&db, &[]);
    let peer: SocketAddr = "198.51.100.2:1234".parse().expect("a peer address");
    let make = |peer| {
        let mut request = axum::http::Request::builder()
            .uri("/api/health")
            .header("x-forwarded-for", "203.0.113.7")
            .body(axum::body::Body::empty())
            .expect("the fixture request builds");
        request.extensions_mut().insert(ConnectInfo(peer));
        request
    };
    let captured = CapturedLog::install();
    let first = send(&first_app, make(peer)).await;
    let second = send(&first_app, make(peer)).await;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(second.status, StatusCode::OK);
    let warnings = captured.lines_holding("X-Forwarded-For came from a peer outside");
    assert_eq!(
        warnings.len(),
        1,
        "one warning per start: {warnings:?}\n{}",
        captured.lines()
    );
    assert!(warnings[0].contains("198.51.100.2"), "{}", warnings[0]);
    assert!(
        warnings[0].contains("FLAKERADAR_TRUSTED_PROXIES"),
        "{}",
        warnings[0]
    );
    assert!(
        warnings[0].contains("only if") && warnings[0].contains("your proxy"),
        "the warning says to add a peer only when it is the operator's proxy: {}",
        warnings[0]
    );

    // A new app (a new start) warns once of its own.
    let restarted = app(&db, &[]);
    let third = send(&restarted, make(peer)).await;
    let fourth = send(&restarted, make(peer)).await;
    assert_eq!(third.status, StatusCode::OK);
    assert_eq!(fourth.status, StatusCode::OK);
    assert_eq!(
        captured
            .lines_holding("X-Forwarded-For came from a peer outside")
            .len(),
        2,
        "{}",
        captured.lines()
    );

    // A configured trusted proxy never warns for its own forwarded traffic.
    let trusted = app(&db, &[("FLAKERADAR_TRUSTED_PROXIES", "198.51.100.2")]);
    let fifth = send(&trusted, make(peer)).await;
    assert_eq!(fifth.status, StatusCode::OK);
    assert_eq!(
        captured
            .lines_holding("X-Forwarded-For came from a peer outside")
            .len(),
        2,
        "{}",
        captured.lines()
    );
}

#[tokio::test]
async fn x_forwarded_for_from_another_untrusted_peer_is_reported_and_warnings_stay_bounded() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = app(&db, &[]);
    let make = |peer| {
        let mut request = axum::http::Request::builder()
            .uri("/api/health")
            .header("x-forwarded-for", "203.0.113.8")
            .body(axum::body::Body::empty())
            .expect("the fixture request builds");
        request.extensions_mut().insert(ConnectInfo(peer));
        request
    };
    let captured = CapturedLog::install();
    let first_peer: SocketAddr = "198.51.100.2:1234".parse().expect("a peer address");
    let second_peer: SocketAddr = "198.51.100.3:1234".parse().expect("a peer address");
    let _ = send(&app, make(first_peer)).await;
    let second = send(&app, make(second_peer)).await;
    let second_again = send(&app, make(second_peer)).await;
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(second_again.status, StatusCode::OK);
    let warnings = captured.lines_holding("X-Forwarded-For came from a peer outside");
    assert_eq!(
        warnings.len(),
        2,
        "a second peer is reported once: {warnings:?}\n{}",
        captured.lines()
    );
    assert!(
        warnings.iter().any(|line| line.contains("198.51.100.2")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|line| line.contains("198.51.100.3")),
        "{warnings:?}"
    );

    // The number of warned peers is bounded.
    for n in 0..32 {
        let extra: SocketAddr = format!("198.51.100.{}:1234", n + 10)
            .parse()
            .expect("a peer address");
        let _ = send(&app, make(extra)).await;
    }
    let bounded = captured.lines_holding("X-Forwarded-For came from a peer outside");
    assert!(
        bounded.len() <= 12,
        "{} warnings: {bounded:?}",
        bounded.len()
    );
}
