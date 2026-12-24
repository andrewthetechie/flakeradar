//! The dashboard's browser intake: what the route accepts, what the sink sends
//! and what never leaves the process.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the intake or the sink breaks a rule"
)]

use std::sync::Arc;
use std::time::SystemTime;

use axum::Router;
use axum::body::Body;
use axum::http::StatusCode;
use chrono::{DateTime, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar::routes::telemetry::BODY_LIMIT;
use flakeradar::settings::Settings;
use flakeradar::telemetry::browser::{self, Batch, Known, Record, Script};
use flakeradar::telemetry::export::SHUTDOWN_LIMIT;
use flakeradar_core::auth::AccessLevel;
use flakeradar_test_support::{
    Behavior, Collector, FixedClock, MemoryAssets, TestDb, TestTelemetry, flushed, post, request,
    sign_in, telemetry,
};
use opentelemetry::KeyValue;
use sea_orm::{ConnectionTrait as _, DbBackend, Statement};
use serde_json::{Value, json};

const INSTANT: &str = "2026-07-21T12:00:00+00:00";
const ORIGIN: &str = "http://localhost:8000";
const MARKER: &str = "PRIVATE-MARKER-browser-433";

fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339(INSTANT).expect("a fixed instant")
}

/// The app over `db` with the test's settings, assets and telemetry.
fn app_with(db: &TestDb, settings: Settings, test: &TestTelemetry) -> Router {
    let assets = MemoryAssets::new(&[
        ("index.html", b"<!doctype html>", "\"index\""),
        ("assets/index-abc.js", b"console.log(1)", "\"script\""),
    ]);
    let state = AppState::new(db.connection().clone(), Arc::new(settings))
        .expect("the app state builds")
        .with_clock(Arc::new(FixedClock::new(instant())))
        .with_assets(Arc::new(assets))
        .with_telemetry(test.telemetry().handle());
    build_app(state)
}

/// An app with telemetry off, for the limits and the off switch.
fn quiet_app(db: &TestDb, settings: Settings) -> Router {
    let state = AppState::new(db.connection().clone(), Arc::new(settings))
        .expect("the app state builds")
        .with_clock(Arc::new(FixedClock::new(instant())));
    build_app(state)
}

fn json_body(value: &Value) -> Body {
    Body::from(value.to_string())
}

fn headers<'a>(cookie: &'a str, _token: &'a str) -> Vec<(&'static str, &'a str)> {
    vec![
        ("cookie", cookie),
        ("origin", ORIGIN),
        ("host", "localhost:8000"),
        ("content-type", "application/json"),
    ]
}

async fn count_audit(db: &TestDb) -> i64 {
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT count(*) AS total FROM audit_events",
            [],
        ))
        .await
        .expect("the audit count query runs")
        .expect("the audit count returns a row");
    row.try_get("", "total").expect("the count is an integer")
}

fn valid_batch() -> Value {
    let url = format!("/api/tests?secret={MARKER}");
    json!({"v":1,"records":[
        {"type":"page_load","age_ms":1200,"duration_ms":830,"ttfb_ms":40,"dom_ms":500,"fcp_ms":420},
        {"type":"api","age_ms":90,"trace_id":"0123456789abcdef0123456789abcdef","span_id":"0123456789abcdef","method":"GET","route":"/api/tests","status":200,"duration_ms":31,"url":url},
        {"type":"api","age_ms":90,"trace_id":"0123456789abcdef0123456789abcdef","span_id":"0123456789abcdef","method":"GET","route":"/api/tests","status":503,"duration_ms":99},
        {"type":"error","age_ms":5,"error_type":"TypeError","script":"/assets/index-abc.js","line":1,"column":20,"message":MARKER}
    ]})
}

#[tokio::test]
async fn accepted_records_reach_the_collector_as_dashboard_service_without_unknown_fields() {
    let collector = Collector::start();
    let test = telemetry(
        &collector,
        &[
            ("FLAKERADAR_OTEL_DASHBOARD", "true"),
            ("OTEL_BSP_SCHEDULE_DELAY", "3600000"),
            ("OTEL_BLRP_SCHEDULE_DELAY", "3600000"),
        ],
    );
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Read, None);
    let app = app_with(&db, test.settings().clone(), &test);
    let before = count_audit(&db).await;
    let reply = post(
        &app,
        "/api/telemetry/browser",
        &headers(&caller.cookie, &caller.token),
        json_body(&valid_batch()),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    assert_eq!(
        count_audit(&db).await,
        before,
        "no Audit row for the intake"
    );

    flushed(&test);
    let spans = collector.spans();
    assert_eq!(spans.len(), 2, "{spans:?}");
    for span in &spans {
        assert_eq!(span.resource["service.name"], "flakeradar-dashboard");
        assert!(!span.attributes.contains_key("url"), "{span:?}");
        assert!(!span.attributes.contains_key("message"), "{span:?}");
    }
    let page = spans
        .iter()
        .find(|span| span.name == "page.load")
        .expect("a page load span");
    assert_eq!(page.attributes["browser.ttfb_ms"], "40");
    assert_eq!(page.attributes["browser.dom_ms"], "500");
    assert_eq!(page.attributes["browser.fcp_ms"], "420");
    let api = spans
        .iter()
        .find(|span| span.name == "GET /api/tests")
        .expect("an API span");
    assert_eq!(api.trace_id, "0123456789abcdef0123456789abcdef");
    assert_eq!(api.span_id, "0123456789abcdef");
    assert_eq!(api.attributes["http.request.method"], "GET");
    assert_eq!(api.attributes["http.route"], "/api/tests");
    assert_eq!(api.attributes["http.response.status_code"], "200");

    let logs = collector.logs();
    assert_eq!(logs.len(), 1, "{logs:?}");
    let log = &logs[0];
    assert_eq!(log.resource["service.name"], "flakeradar-dashboard");
    assert_eq!(log.event_name, "browser.error");
    assert_eq!(log.body, "");
    assert_eq!(log.attributes["error.type"], "TypeError");
    assert_eq!(log.attributes["code.file.path"], "/assets/index-abc.js");
    assert_eq!(log.attributes["code.line.number"], "1");
    assert_eq!(log.attributes["code.column.number"], "20");
    assert!(
        !collector.contains(MARKER),
        "a marker from an unknown field reached the collector"
    );
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn an_unlisted_span_attribute_is_removed_before_export() {
    let collector = Collector::start();
    let test = telemetry(
        &collector,
        &[
            ("FLAKERADAR_OTEL_DASHBOARD", "true"),
            ("OTEL_BSP_SCHEDULE_DELAY", "3600000"),
            ("OTEL_BLRP_SCHEDULE_DELAY", "3600000"),
        ],
    );
    let routes = vec!["/api/tests".to_owned()];
    let scripts = |_: &str| true;
    let known = Known {
        routes: &routes,
        scripts: &scripts,
    };
    let records = browser::check(
        Batch {
            v: 1,
            records: vec![json!({
                "type":"api","age_ms":1,"trace_id":"0123456789abcdef0123456789abcdef",
                "span_id":"0123456789abcdef","method":"GET","route":"/api/tests",
                "status":200,"duration_ms":1
            })],
        },
        &known,
    );
    let mut records = records;
    records.push(Record::Error {
        age_ms: 1,
        kind: browser::ErrorKind::Error,
        script: Script("other".to_owned()),
        line: 1,
        column: 1,
    });
    let sampler = test
        .settings()
        .telemetry
        .export
        .as_ref()
        .expect("an export")
        .sampler;
    let (mut spans, errors) = browser::translate(
        records,
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
        &sampler,
    );
    spans[0]
        .attributes
        .push(KeyValue::new("url.path", MARKER.to_owned()));
    let sink = test
        .telemetry()
        .browser_sink()
        .expect("dashboard telemetry is on");
    sink.send(spans, errors);
    flushed(&test);
    let exported = collector.spans();
    assert_eq!(exported.len(), 1, "{exported:?}");
    assert!(!exported[0].attributes.contains_key("url.path"));
    assert!(!collector.contains(MARKER));
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn a_dashboard_without_log_export_drops_errors_and_keeps_spans() {
    let collector = Collector::start();
    let test = telemetry(
        &collector,
        &[
            ("FLAKERADAR_OTEL_DASHBOARD", "true"),
            ("OTEL_LOGS_EXPORTER", "none"),
            ("OTEL_BSP_SCHEDULE_DELAY", "3600000"),
        ],
    );
    let routes = vec!["/api/tests".to_owned()];
    let scripts = |_: &str| true;
    let known = Known {
        routes: &routes,
        scripts: &scripts,
    };
    let records = browser::check(
        Batch {
            v: 1,
            records: vec![
                json!({"type":"page_load","age_ms":1,"duration_ms":1,"ttfb_ms":1,"dom_ms":1}),
                json!({"type":"error","age_ms":1,"error_type":"Error","script":"/assets/x.js","line":1,"column":1}),
            ],
        },
        &known,
    );
    let sampler = test
        .settings()
        .telemetry
        .export
        .as_ref()
        .expect("an export")
        .sampler;
    let (spans, errors) = browser::translate(
        records,
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
        &sampler,
    );
    let sink = test
        .telemetry()
        .browser_sink()
        .expect("dashboard telemetry is on");
    sink.send(spans, errors);
    flushed(&test);
    assert_eq!(collector.spans().len(), 1);
    assert!(collector.logs().is_empty());
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn the_intake_refuses_what_it_must_and_answers_204_when_off() {
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Read, None);
    let body = valid_batch();

    // Dashboard telemetry off: 204 and the data is dropped.
    let off_settings = flakeradar_test_support::settings(&[]);
    assert!(!off_settings.telemetry.dashboard);
    let off = quiet_app(&db, off_settings);
    let reply = post(
        &off,
        "/api/telemetry/browser",
        &headers(&caller.cookie, &caller.token),
        json_body(&body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());

    // Dashboard on but no sink: the records are dropped and the answer is 204.
    let mut unsunk = flakeradar_test_support::settings(&[]);
    unsunk.telemetry.dashboard = true;
    let unsunk_app = quiet_app(&db, unsunk);
    let reply = post(
        &unsunk_app,
        "/api/telemetry/browser",
        &headers(&caller.cookie, &caller.token),
        json_body(&body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());

    // Without a session.
    let reply = post(
        &off,
        "/api/telemetry/browser",
        &[
            ("origin", ORIGIN),
            ("host", "localhost:8000"),
            ("content-type", "application/json"),
        ],
        json_body(&body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);

    // An API token passes authentication and is then refused.
    let token_only = [
        ("x-api-key", caller.token.as_str()),
        ("origin", ORIGIN),
        ("host", "localhost:8000"),
        ("content-type", "application/json"),
    ];
    let reply = post(
        &off,
        "/api/telemetry/browser",
        &token_only,
        json_body(&body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text());

    // A cookie write with another Origin.
    let foreign = [
        ("cookie", caller.cookie.as_str()),
        ("origin", "https://elsewhere.example"),
        ("host", "localhost:8000"),
        ("content-type", "application/json"),
    ];
    let reply = post(&off, "/api/telemetry/browser", &foreign, json_body(&body)).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    // A body over 64 KiB.
    let huge = format!("{}{}", " ".repeat(BODY_LIMIT), "{}");
    let reply = post(
        &off,
        "/api/telemetry/browser",
        &headers(&caller.cookie, &caller.token),
        Body::from(huge),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.text()
    );

    // A bad content type and an unknown record value are harmless.
    let reply = post(
        &off,
        "/api/telemetry/browser",
        &[
            ("cookie", caller.cookie.as_str()),
            ("origin", ORIGIN),
            ("host", "localhost:8000"),
            ("content-type", "text/plain"),
        ],
        json_body(&body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let reply = post(
        &off,
        "/api/telemetry/browser",
        &headers(&caller.cookie, &caller.token),
        json_body(&json!({"v":1,"records":[{"type":"api","route":"/api/tests"}]})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_batch_with_no_valid_record_is_dropped_and_answers_204() {
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Read, None);
    let mut settings = flakeradar_test_support::settings(&[]);
    settings.telemetry.dashboard = true;
    let app = quiet_app(&db, settings);
    let reply = post(
        &app,
        "/api/telemetry/browser",
        &headers(&caller.cookie, &caller.token),
        json_body(&json!({"v":1,"records":[{"type":"unknown","age_ms":1}]})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
}

#[tokio::test]
async fn one_user_is_limited_across_sessions_and_the_retry_after_header_names_the_wait() {
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Read, None);
    let app = quiet_app(&db, flakeradar_test_support::settings(&[]));
    let body = json!({"v":1,"records":[]});
    for _ in 0..12 {
        let reply = post(
            &app,
            "/api/telemetry/browser",
            &headers(&caller.cookie, &caller.token),
            json_body(&body),
        )
        .await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT);
    }
    let reply = post(
        &app,
        "/api/telemetry/browser",
        &headers(&caller.cookie, &caller.token),
        json_body(&body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(reply.header("retry-after").is_some());

    // A second session of the same User shares the bucket.
    let (_session_id, secret) =
        flakeradar_db::auth::create_session(db.connection(), caller.user_id, instant(), None, None)
            .await
            .expect("a second session for the same User");
    let same_user = format!("flakeradar_session={secret}");
    let reply = post(
        &app,
        "/api/telemetry/browser",
        &headers(&same_user, &caller.token),
        json_body(&body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);

    // Another User has its own bucket.
    let other = sign_in(&db, AccessLevel::Read, None);
    let reply = post(
        &app,
        "/api/telemetry/browser",
        &headers(&other.cookie, &other.token),
        json_body(&body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn the_auth_state_names_dashboard_telemetry_only_for_a_signed_in_user() {
    let collector = Collector::start();
    let test = telemetry(&collector, &[("FLAKERADAR_OTEL_DASHBOARD", "true")]);
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Read, None);
    let app = app_with(&db, test.settings().clone(), &test);
    let anonymous = request(&app, axum::http::Method::GET, "/api/auth/state").await;
    assert_eq!(anonymous.json()["telemetry"], Value::Bool(false));
    let signed_in = flakeradar_test_support::request_with_headers(
        &app,
        axum::http::Method::GET,
        "/api/auth/state",
        &[("cookie", caller.cookie.as_str())],
    )
    .await;
    assert_eq!(signed_in.json()["telemetry"], Value::Bool(true));
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn a_broken_collector_makes_the_dashboard_sink_flush_fail_for_spans_and_logs() {
    let collector = Collector::start();
    collector.set(Behavior::Refuse);
    let pairs = [
        ("FLAKERADAR_OTEL_DASHBOARD", "true"),
        ("OTEL_BSP_SCHEDULE_DELAY", "3600000"),
        ("OTEL_BLRP_SCHEDULE_DELAY", "3600000"),
    ];
    let routes = vec!["/api/tests".to_owned()];
    let scripts = |_: &str| true;
    let known = Known {
        routes: &routes,
        scripts: &scripts,
    };
    let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let flush = |test: &TestTelemetry| {
        std::thread::scope(|scope| {
            scope
                .spawn(|| test.telemetry().flush())
                .join()
                .expect("the flush does not panic")
        })
    };

    // A dashboard span cannot reach the collector.
    let spans_test = telemetry(&collector, &pairs);
    let records = browser::check(
        Batch {
            v: 1,
            records: vec![json!({
                "type":"api","age_ms":1,"trace_id":"0123456789abcdef0123456789abcdef",
                "span_id":"0123456789abcdef","method":"GET","route":"/api/tests",
                "status":200,"duration_ms":1
            })],
        },
        &known,
    );
    let sampler = spans_test
        .settings()
        .telemetry
        .export
        .as_ref()
        .expect("an export")
        .sampler;
    let (spans, errors) = browser::translate(records, now, &sampler);
    assert_eq!(spans.len(), 1);
    let sink = spans_test
        .telemetry()
        .browser_sink()
        .expect("dashboard telemetry is on");
    // The sink holds the exporters and their headers; its debug output shows none.
    assert_eq!(format!("{sink:?}"), "DashboardSink { .. }");
    sink.send(spans, errors);
    assert!(flush(&spans_test).is_err());
    spans_test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;

    // A dashboard error alone cannot reach the collector either.
    let logs_test = telemetry(&collector, &pairs);
    let records = browser::check(
        Batch {
            v: 1,
            records: vec![json!({
                "type":"error","age_ms":1,"error_type":"Error",
                "script":"/assets/index-abc.js","line":1,"column":1
            })],
        },
        &known,
    );
    let sampler = logs_test
        .settings()
        .telemetry
        .export
        .as_ref()
        .expect("an export")
        .sampler;
    let (spans, errors) = browser::translate(records, now, &sampler);
    assert_eq!(spans.len(), 0);
    assert_eq!(errors.len(), 1);
    let sink = logs_test
        .telemetry()
        .browser_sink()
        .expect("dashboard telemetry is on");
    sink.send(spans, errors);
    assert!(flush(&logs_test).is_err());
    logs_test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn a_flush_fails_when_the_collector_refuses_both_spans_and_logs() {
    let collector = Collector::start();
    collector.set(Behavior::Refuse);
    let test = telemetry(
        &collector,
        &[
            ("FLAKERADAR_OTEL_DASHBOARD", "true"),
            ("OTEL_BSP_SCHEDULE_DELAY", "3600000"),
            ("OTEL_BLRP_SCHEDULE_DELAY", "3600000"),
        ],
    );
    let routes = vec!["/api/tests".to_owned()];
    let scripts = |_: &str| true;
    let records = browser::check(
        Batch {
            v: 1,
            records: vec![
                json!({
                    "type":"api","age_ms":1,"trace_id":"0123456789abcdef0123456789abcdef",
                    "span_id":"0123456789abcdef","method":"GET","route":"/api/tests",
                    "status":200,"duration_ms":1
                }),
                json!({
                    "type":"error","age_ms":1,"error_type":"Error",
                    "script":"/assets/index-abc.js","line":1,"column":1
                }),
            ],
        },
        &Known {
            routes: &routes,
            scripts: &scripts,
        },
    );
    let sampler = test
        .settings()
        .telemetry
        .export
        .as_ref()
        .expect("an export")
        .sampler;
    let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let (spans, errors) = browser::translate(records, now, &sampler);
    assert_eq!((spans.len(), errors.len()), (1, 1));
    let sink = test
        .telemetry()
        .browser_sink()
        .expect("dashboard telemetry is on");
    sink.send(spans, errors);
    let flushed = std::thread::scope(|scope| {
        scope
            .spawn(|| test.telemetry().flush())
            .join()
            .expect("the flush does not panic")
    });
    assert!(flushed.is_err());
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}
