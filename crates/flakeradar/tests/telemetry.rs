//! What a server exports, checked from outside it.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the rule under test is wrong"
)]

use flakeradar::server::Server;
use flakeradar::telemetry::export::Telemetry;
use flakeradar_test_support::{TestDb, settings};

#[tokio::test]
async fn a_server_given_telemetry_serves_and_stops() {
    let db = TestDb::new().await.expect("a test database");
    let settings = settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_PORT", "0"),
    ]);
    let server = Server::start_with_telemetry(settings, Telemetry::off())
        .await
        .expect("the server starts");
    server
        .serve(async {})
        .await
        .expect("it stops at the shutdown signal");
}
