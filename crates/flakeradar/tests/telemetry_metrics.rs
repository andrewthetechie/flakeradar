//! What a collector receives from the metrics of FlakeRadar.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    reason = "a test fails loudly when an exported metric is missing or different"
)]

use std::time::Duration;

use axum::http::Method;
use flakeradar::telemetry::export::SHUTDOWN_LIMIT;
use flakeradar::telemetry::gauges::{self, GAUGES};
use flakeradar::telemetry::metrics::{self, DroppedQueue};
use flakeradar::telemetry::spans::{self, BackgroundTask, Peer, TARGET};
use flakeradar::totp_key::TotpKeys;
use flakeradar_core::tracker::TrackerKind;
use flakeradar_test_support::{
    Collector, FIXTURE_INSTANT, TestDb, flushed, make_job, make_pipeline, make_project,
    make_report, make_test_case, make_tracker, telemetry, wait_until,
};
use sea_orm::{ConnectionTrait as _, DbBackend, Statement};
use url::Url;

/// A tracker's error is set directly so the gauge sees one enabled failing and
/// one disabled Tracker.
async fn seed_trackers(db: &TestDb) {
    make_tracker()
        .name("Healthy")
        .is_default(true)
        .create(db)
        .await;
    let failing = make_tracker()
        .name("Failing")
        .is_default(false)
        .create(db)
        .await;
    let disabled = make_tracker()
        .name("Disabled")
        .is_default(false)
        .create(db)
        .await;
    for (id, error, enabled) in [(failing.id, "boom", true), (disabled.id, "boom", false)] {
        db.connection()
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE trackers SET last_error = $1, enabled = $2 WHERE id = $3",
                [error.into(), enabled.into(), id.into()],
            ))
            .await
            .expect("the Tracker row updates");
    }
}

#[tokio::test]
async fn every_gauge_arrives_over_otlp_with_the_value_of_metrics() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    make_report(&project, project.repo_id)
        .commit_sha("pending")
        .create(&db)
        .await;
    make_report(&project, project.repo_id)
        .commit_sha("failed")
        .status("failed")
        .create(&db)
        .await;
    make_report(&project, project.repo_id)
        .commit_sha("processed")
        .status("processed")
        .processed_at(FIXTURE_INSTANT.fixed_offset())
        .create(&db)
        .await;
    for (name, score) in [("t_flaky", 0.5), ("t_suspect", 0.1), ("t_stable", 0.0)] {
        make_test_case(&project)
            .name(name)
            .flakiness_score(score)
            .create(&db)
            .await;
    }
    let pipeline = make_pipeline().create(&db).await;
    for (name, score) in [("j_flaky", 0.4), ("j_suspect", 0.1), ("j_stable", 0.0)] {
        make_job(&pipeline)
            .name(name)
            .flakiness_score(score)
            .create(&db)
            .await;
    }
    seed_trackers(&db).await;

    let keys = TotpKeys::default();
    let expected = gauges::read(db.connection(), &keys)
        .await
        .expect("the gauges read");
    let collector = Collector::start();
    let test = telemetry(&collector, &[("OTEL_METRIC_EXPORT_INTERVAL", "3600000")]);
    let meter = test.telemetry().meter().expect("metrics are exported");
    let task = gauges::register(
        &meter,
        db.connection().clone(),
        keys.clone(),
        Duration::from_secs(60),
    );
    wait_until("the gauge task exports its reading", || async {
        flushed(&test);
        collector
            .metrics()
            .iter()
            .any(|point| point.name == "flakeradar.reports")
    })
    .await;
    drop(task);

    let points = collector.metrics();
    let mut trackers: Vec<_> = points
        .iter()
        .filter(|point| point.name == "flakeradar.tracker_failing")
        .map(|point| point.attributes.get("tracker").map(String::as_str))
        .collect();
    trackers.sort_unstable();
    assert_eq!(
        trackers,
        [Some("Failing"), Some("Healthy")],
        "disabled Trackers are omitted and only enabled ones are labeled"
    );
    for sample in &expected {
        let found = points
            .iter()
            .rev()
            .find(|point| {
                if point.name != sample.def.otel_name {
                    return false;
                }
                match (sample.def.label, sample.label.as_deref()) {
                    (Some(key), Some(value)) => {
                        point.attributes.get(key).map(String::as_str) == Some(value)
                    }
                    _ => true,
                }
            })
            .unwrap_or_else(|| panic!("no point for {sample:?}"));
        assert_eq!(found.unit, sample.def.unit, "{}", sample.def.otel_name);
        if sample.def.otel_name == "flakeradar.oldest_pending_report_age" {
            // The database clock moves between the read and the export.
            assert!(found.value >= sample.value, "{found:?}");
            assert!(found.value < sample.value + 600.0, "{found:?}");
        } else {
            assert_eq!(found.value, sample.value, "{}", sample.def.otel_name);
        }
    }
    for def in &GAUGES {
        assert!(
            points.iter().any(|point| point.name == def.otel_name),
            "missing {}",
            def.otel_name
        );
    }
    // No Repo, Project or id is ever a label.
    for point in &points {
        for key in ["repo", "project", "report.id", "test.id"] {
            assert!(!point.attributes.contains_key(key), "{point:?}");
        }
    }
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn spans_and_drops_reach_the_collector_as_metrics_even_with_traces_off() {
    let collector = Collector::start();
    let test = telemetry(
        &collector,
        &[
            ("OTEL_TRACES_SAMPLER", "always_off"),
            ("OTEL_METRIC_EXPORT_INTERVAL", "3600000"),
        ],
    );
    let span = spans::server(&Method::GET, Some("/api/tests"));
    span.record("repo", "acme/secret");
    span.record("http.response.status_code", 200_u16);
    drop(span);
    let span = tracing::info_span!(
        target: TARGET,
        "list tests",
        db.operation.name = "list tests",
        db.system.name = "postgresql",
        repo = "acme/secret",
        report.id = 7_i64,
    );
    span.in_scope(|| {
        // A library statement span passes the metrics filter but adds no
        // database point of its own.
        let statement = tracing::info_span!(
            target: "sea_orm::database::x",
            "sea_orm.query_one",
            db.operation.name = "ignored",
            db.statement = "SELECT secret",
        );
        statement.record("db.operation.name", "still ignored");
    });
    drop(span);
    let url = Url::parse("https://github.example.com/acme/secret/path").expect("a URL");
    let span = spans::outbound(
        &Method::POST,
        Peer::Tracker(TrackerKind::GitHub),
        Some(&url),
        Some("/repos/{}/{}"),
    );
    spans::finish_outbound(&span, Some(503));
    drop(span);
    let span = spans::report(7, "junit", Duration::from_secs(42), None);
    span.record("report.outcome", "processed");
    drop(span);
    drop(spans::background(BackgroundTask::Digest, &[]));
    metrics::dropped(DroppedQueue::Filing);
    metrics::dropped(DroppedQueue::Webhook);
    flushed(&test);

    let points = collector.metrics();
    let find = |name: &str| {
        points
            .iter()
            .rev()
            .find(|point| point.name == name)
            .unwrap_or_else(|| panic!("no point for {name}: {points:?}"))
    };

    let request = find("http.server.request.duration");
    assert_eq!(request.unit, "s");
    assert_eq!(request.count, 1);
    assert!(request.value >= 0.0);
    assert_eq!(request.attributes["http.request.method"], "GET");
    assert_eq!(request.attributes["http.route"], "/api/tests");
    assert_eq!(request.attributes["http.response.status_code"], "200");
    assert_eq!(request.attributes["url.scheme"], "http");

    let db = find("db.client.operation.duration");
    assert_eq!(db.unit, "s");
    assert_eq!(db.count, 1);
    assert_eq!(db.attributes["db.operation.name"], "list tests");
    assert_eq!(db.attributes["db.system.name"], "postgresql");
    assert_eq!(db.count, 1, "the nested statement adds no point");

    let client = find("http.client.request.duration");
    assert_eq!(client.unit, "s");
    assert_eq!(client.count, 1);
    assert_eq!(client.attributes["http.request.method"], "POST");
    assert_eq!(client.attributes["http.response.status_code"], "503");
    assert_eq!(client.attributes["error.type"], "503");
    assert_eq!(client.attributes["peer.kind"], "github");
    assert_eq!(client.attributes["server.address"], "github.example.com");
    assert_eq!(client.attributes["server.port"], "443");
    assert_eq!(client.attributes["url.scheme"], "https");

    let processing = find("flakeradar.report.processing.duration");
    assert_eq!(processing.unit, "s");
    assert_eq!(processing.count, 1);
    assert_eq!(processing.attributes["report.kind"], "junit");
    assert_eq!(processing.attributes["report.outcome"], "processed");

    let wait = find("flakeradar.report.queue.wait");
    assert_eq!(wait.unit, "s");
    assert_eq!(wait.count, 1);
    assert_eq!(wait.value, 42.0);
    assert_eq!(wait.attributes["report.kind"], "junit");

    let dropped: Vec<_> = points
        .iter()
        .filter(|point| point.name == "flakeradar.queue.dropped")
        .collect();
    assert_eq!(dropped.len(), 2);
    for queue in ["filing", "webhook"] {
        let point = dropped
            .iter()
            .find(|point| point.attributes.get("queue").map(String::as_str) == Some(queue))
            .expect("the queue's dropped point");
        assert_eq!(point.value, 1.0);
    }

    for point in &points {
        for key in ["repo", "project", "report.id", "test.id", "url.template"] {
            assert!(!point.attributes.contains_key(key), "{point:?}");
        }
        assert!(
            !point
                .attributes
                .values()
                .any(|value| value.contains("acme/secret")),
            "{point:?}"
        );
    }
    assert!(collector.spans().is_empty(), "the sampler kept no trace");
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn active_requests_rises_while_open_and_returns_to_zero_for_a_cancelled_request() {
    let collector = Collector::start();
    let test = telemetry(
        &collector,
        &[
            ("OTEL_TRACES_SAMPLER", "always_off"),
            ("OTEL_METRIC_EXPORT_INTERVAL", "3600000"),
        ],
    );
    let open = spans::server(&Method::GET, Some("/api/tests"));
    flushed(&test);
    let first = collector.metrics();
    let active = first
        .iter()
        .rev()
        .find(|point| point.name == "http.server.active_requests")
        .expect("the active counter");
    assert_eq!(active.value, 1.0);
    assert_eq!(active.attributes["http.request.method"], "GET");
    drop(open);

    let cancelled = spans::server(&Method::POST, None);
    drop(cancelled);
    flushed(&test);
    let points = collector.metrics();
    for method in ["GET", "POST"] {
        let latest = points
            .iter()
            .rev()
            .find(|point| {
                point.name == "http.server.active_requests"
                    && point
                        .attributes
                        .get("http.request.method")
                        .map(String::as_str)
                        == Some(method)
            })
            .unwrap_or_else(|| panic!("no active point for {method}"));
        assert_eq!(latest.value, 0.0, "{method}");
    }
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn turning_metrics_off_records_nothing() {
    let collector = Collector::start();
    let test = telemetry(
        &collector,
        &[
            ("OTEL_METRICS_EXPORTER", "none"),
            ("OTEL_METRIC_EXPORT_INTERVAL", "3600000"),
        ],
    );
    assert!(test.telemetry().meter().is_none());
    let span = spans::server(&Method::GET, Some("/api/tests"));
    span.record("http.response.status_code", 200_u16);
    drop(span);
    metrics::dropped(DroppedQueue::Filing);
    flushed(&test);
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
    assert!(collector.metrics().is_empty());
    assert!(
        !collector
            .requests()
            .iter()
            .any(|request| request.path.ends_with("/v1/metrics")),
        "no metric export is made when metrics are off"
    );
}

/// Whether `export` carries at least one of the operational gauges.
fn has_gauge(export: &[flakeradar_test_support::ReceivedPoint]) -> bool {
    export
        .iter()
        .any(|point| point.name == "flakeradar.reports")
}

#[tokio::test]
async fn each_histogram_exports_the_conventions_buckets() {
    let collector = Collector::start();
    let test = telemetry(
        &collector,
        &[
            ("OTEL_TRACES_SAMPLER", "always_off"),
            ("OTEL_METRIC_EXPORT_INTERVAL", "3600000"),
        ],
    );
    let request = spans::server(&Method::GET, Some("/api/tests"));
    spans::finish_server(&request, 200);
    drop(request);
    let operation = tracing::info_span!(
        target: TARGET,
        "list tests",
        db.operation.name = "list tests",
        db.system.name = "postgresql",
    );
    operation.in_scope(|| {});
    drop(operation);
    let url = Url::parse("https://git.example.com/").expect("a URL");
    let outbound = spans::outbound(
        &Method::POST,
        Peer::Tracker(TrackerKind::GitHub),
        Some(&url),
        Some("/repos/{}/{}"),
    );
    spans::finish_outbound(&outbound, Some(201));
    drop(outbound);
    let report = spans::report(7, "junit", Duration::from_secs(30), None);
    report.record("report.outcome", "processed");
    drop(report);
    flushed(&test);

    let points = collector.metrics();
    let expected: &[(&str, &[f64])] = &[
        (
            "http.server.request.duration",
            &[
                0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
            ],
        ),
        (
            "http.client.request.duration",
            &[
                0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
            ],
        ),
        (
            "db.client.operation.duration",
            &[
                0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
            ],
        ),
        (
            "flakeradar.report.processing.duration",
            &[
                0.1, 0.5, 1.0, 5.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0,
            ],
        ),
        (
            "flakeradar.report.queue.wait",
            &[
                0.1, 0.5, 1.0, 5.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0,
            ],
        ),
    ];
    for (name, bounds) in expected {
        let matching: Vec<_> = points.iter().filter(|point| point.name == *name).collect();
        assert_eq!(matching.len(), 1, "{name}: {matching:?}");
        let point = matching[0];
        assert_eq!(point.explicit_bounds, *bounds, "{name}");
        assert_eq!(point.bucket_counts.len(), bounds.len() + 1, "{name}");
        assert_eq!(
            point.bucket_counts.iter().sum::<u64>(),
            point.count,
            "{name}"
        );
        assert_eq!(point.count, 1, "{name}");
    }
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn a_good_read_then_a_failed_read_leaves_no_gauges_at_the_collector() {
    let db = TestDb::new().await.expect("a test database");
    let pool = db.connection().clone();
    let collector = Collector::start();
    let test = telemetry(&collector, &[("OTEL_METRIC_EXPORT_INTERVAL", "3600000")]);
    let meter = test.telemetry().meter().expect("metrics are exported");
    let mut task = gauges::register(
        &meter,
        pool.clone(),
        TotpKeys::default(),
        Duration::from_millis(1),
    );
    wait_until("a fresh gauge reading reaches the collector", || async {
        flushed(&test);
        collector
            .metric_exports()
            .last()
            .is_some_and(|export| has_gauge(export))
    })
    .await;
    assert_eq!(test.stdout().matches("the gauge read failed").count(), 0);

    pool.close().await.expect("the pool closes");
    wait_until("the failed gauge read is logged", || async {
        test.stdout().contains("the gauge read failed")
    })
    .await;
    assert_eq!(test.stdout().matches("the gauge read failed").count(), 1);
    let before = collector.metric_exports().len();
    flushed(&test);
    for export in collector.metric_exports().iter().skip(before) {
        assert!(!has_gauge(export), "{export:?}");
    }
    task.stop(SHUTDOWN_LIMIT).await;
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn the_last_export_after_stop_and_pool_close_carries_the_fresh_gauges() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    make_report(&project, project.repo_id)
        .commit_sha("processed")
        .status("processed")
        .processed_at(FIXTURE_INSTANT.fixed_offset())
        .create(&db)
        .await;
    make_tracker().create(&db).await;
    let collector = Collector::start();
    let test = telemetry(&collector, &[("OTEL_METRIC_EXPORT_INTERVAL", "3600000")]);
    let meter = test.telemetry().meter().expect("metrics are exported");
    let mut task = gauges::register(
        &meter,
        db.connection().clone(),
        TotpKeys::default(),
        Duration::from_secs(3600),
    );
    wait_until("a fresh gauge reading reaches the collector", || async {
        flushed(&test);
        collector
            .metric_exports()
            .last()
            .is_some_and(|export| has_gauge(export))
    })
    .await;
    let before = collector.metric_exports().len();
    task.stop(SHUTDOWN_LIMIT).await;
    db.connection()
        .clone()
        .close()
        .await
        .expect("the pool closes");
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
    let exports = collector.metric_exports();
    assert!(exports.len() > before, "the shutdown export ran");
    let last = exports.last().expect("the shutdown export");
    for def in &GAUGES {
        assert!(
            last.iter().any(|point| point.name == def.otel_name),
            "the last export misses {}: {last:?}",
            def.otel_name
        );
    }
}
