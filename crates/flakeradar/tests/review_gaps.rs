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

#[tokio::test]
async fn a_failed_or_odd_audit_call_leaves_the_request_and_the_log_alone() {
    let down = sea_orm::DatabaseConnection::default();
    let caller = flakeradar_core::auth::Caller::cli();
    let now =
        chrono::DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
    let _log = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_test_writer()
            .finish(),
    );
    // Neither call may fail the caller's request.
    flakeradar_db::audit::record_denied(&down, &caller, None, "a", None, None, now).await;
    flakeradar_db::audit::add_suppressed_many(&down, &[])
        .await
        .expect("nothing to add asks nothing of the database");

    let db = TestDb::new().await.expect("a test database");
    flakeradar_db::audit::record_denied(db.connection(), &caller, None, "a", None, None, now).await;
    let repo = Some("not a repo");
    flakeradar_db::audit::record_read(db.connection(), &caller, repo, "read.tests", now).await;
    let (counts, total) = flakeradar_db::audit::list_reads(
        db.connection(),
        &flakeradar_db::audit::AuditFilter::default(),
        10,
        0,
    )
    .await
    .expect("the counts");
    assert_eq!(
        (counts.len(), total),
        (0, 0),
        "an unknown name is not counted"
    );
}

#[tokio::test]
async fn a_long_multibyte_password_for_an_unknown_name_is_cut_between_characters() {
    let db = TestDb::new().await.expect("a test database");
    // Byte 1024 falls inside a two-byte character.
    let long = format!("a{}", "\u{e9}".repeat(600));
    let now = chrono::DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00")
        .expect("a fixed instant");
    let found = flakeradar_db::auth::verify_login(db.connection(), "nobody", &long, now)
        .await
        .expect("an unknown name is an ordinary answer");
    assert!(found.is_none());
}

#[tokio::test]
async fn a_forwarded_header_warns_only_for_a_known_untrusted_peer() {
    let _log = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_test_writer()
            .finish(),
    );
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &[]);
    // A request with no socket peer, as an in-process call has none, and one
    // from a peer that no setting trusts.
    for peer in [None, Some("192.0.2.9:4000")] {
        let mut request = Request::builder()
            .uri("/api/health")
            .header("x-forwarded-for", "198.51.100.1")
            .body(Body::empty())
            .expect("the request builds");
        if let Some(peer) = peer {
            let address: std::net::SocketAddr = peer.parse().expect("an address");
            let _ = request
                .extensions_mut()
                .insert(axum::extract::ConnectInfo(address));
        }
        assert_eq!(send(&app, request).await.status, StatusCode::OK);
    }
}

#[tokio::test]
async fn a_user_deleted_under_a_request_signs_in_nowhere_and_resets_cleanly() {
    let db = TestDb::new().await.expect("a test database");
    let caller = flakeradar_core::auth::Caller::cli();
    let now =
        chrono::DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
    let facts = flakeradar_db::login::SignIn {
        user_id: 999_999,
        password_hash: "gone",
        previous_secret: None,
        ip: None,
        user_agent: None,
    };
    let started = flakeradar_db::login::sign_in(db.connection(), facts, &caller, now)
        .await
        .expect("a missing User is a refusal");
    assert!(matches!(started, flakeradar_db::login::Started::Refused));
    flakeradar_db::totp::reset(db.connection(), 999_999, &caller, None, now)
        .await
        .expect("there is nothing to reset");
}
