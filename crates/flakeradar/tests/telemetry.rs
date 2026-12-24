//! What a server exports, checked from outside it.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the rule under test is wrong"
)]

use flakeradar::server::Server;
use flakeradar::telemetry::export::{SHUTDOWN_LIMIT, Telemetry};
use flakeradar::telemetry::spans::TARGET;
use flakeradar_test_support::{Collector, TestDb, flushed, settings, telemetry};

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

/// One exported span, one log record and one measurement.
fn work(test: &flakeradar_test_support::TestTelemetry) {
    let span = tracing::info_span!(target: TARGET, "http.server", repo = "acme/kept", path = "x");
    span.in_scope(|| {
        tracing::warn!(
            name: "http.route.failed",
            target: "flakeradar::routes",
            error = "private",
            "the request failed"
        );
    });
    drop(span);
    if let Some(meter) = test.telemetry().meter() {
        meter
            .u64_counter("flakeradar.queue.dropped")
            .build()
            .add(1, &[]);
    }
}

#[tokio::test]
async fn each_signal_reaches_the_collector_with_the_resource() {
    let collector = Collector::start();
    let test = telemetry(
        &collector,
        &[
            (
                "OTEL_RESOURCE_ATTRIBUTES",
                "deployment.environment=a%20b,service.version=forged",
            ),
            ("OTEL_SERVICE_NAME", "radar"),
        ],
    );
    work(&test);
    flushed(&test);

    let spans = collector.spans();
    let span = spans.first().expect("a span");
    assert_eq!(span.name, "http.server");
    assert_eq!(
        span.attributes.get("repo").map(String::as_str),
        Some("acme/kept")
    );
    assert_eq!(span.attributes.get("path"), None);
    let logs = collector.logs();
    let log = logs.first().expect("a log record");
    assert_eq!(log.event_name, "http.route.failed");
    assert_eq!(log.body, "the request failed");
    assert_eq!(log.severity, "WARN");
    assert_eq!(
        (&log.trace_id, &log.span_id),
        (&span.trace_id, &span.span_id)
    );
    assert!(!collector.contains("private"));
    let points = collector.metrics();
    let point = points.first().expect("a measurement");
    for resource in [&span.resource, &log.resource, &point.resource] {
        assert_eq!(resource["service.name"], "radar");
        assert_eq!(resource["service.version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(resource["deployment.environment"], "a b");
        assert_eq!(
            resource["service.instance.id"],
            span.resource["service.instance.id"]
        );
        assert_eq!(resource["service.instance.id"].len(), 32);
    }
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn shutdown_sends_what_is_queued_and_off_opens_no_connection() {
    let collector = Collector::start();
    let test = telemetry(&collector, &[("OTEL_BSP_SCHEDULE_DELAY", "3600000")]);
    work(&test);
    assert!(collector.spans().is_empty());
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
    assert_eq!(collector.spans().len(), 1);

    let silent = Collector::start();
    for pairs in [
        [
            ("OTEL_SDK_DISABLED", "true"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
        ],
        [
            ("OTEL_SDK_DISABLED", "false"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", ""),
        ],
    ] {
        let test = telemetry(&silent, &pairs);
        work(&test);
        flushed(&test);
        test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
    }
    assert_eq!(silent.connections(), 0);
}
