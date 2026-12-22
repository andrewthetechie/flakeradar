//! Edges of the review fixes that no other suite reaches.

// Rust guideline compliant 2026-07-21

#![expect(clippy::expect_used, reason = "a test fails loudly")]

use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode};
use flakeradar::settings::PublicUrl;
use flakeradar_core::auth::AccessLevel;
use flakeradar_test_support::{TestDb, app, send, sign_in};

#[tokio::test]
async fn an_unreadable_credential_is_refused_and_never_falls_back_to_the_cookie() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &[]);
    let cookie = sign_in(&db, AccessLevel::Read, None).cookie;
    for header in ["authorization", "x-api-key"] {
        let value = HeaderValue::from_bytes(b"Bearer \xff").expect("an opaque header value");
        let request = Request::builder()
            .uri("/api/repos")
            .header("cookie", &cookie)
            .header(header, value)
            .body(Body::empty())
            .expect("the request builds");
        assert_eq!(
            send(&app, request).await.status,
            StatusCode::UNAUTHORIZED,
            "{header}"
        );
    }
}

#[test]
fn a_public_url_is_shown_as_the_operator_wrote_it() {
    let url = PublicUrl::parse("  HTTPS://Flake.Example.com:443  ");
    assert_eq!(url.to_string(), "HTTPS://Flake.Example.com:443");
}
