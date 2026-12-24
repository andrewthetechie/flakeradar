//! The fake collector, fed by hand so that no exporter's behavior is assumed.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the rule under test is wrong"
)]

use std::io::Write as _;
use std::time::Duration;

use flakeradar_test_support::{Behavior, Collector, flushed, telemetry, wait_until};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::metrics::v1::{
    Gauge, Histogram, HistogramDataPoint, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics,
    Sum, Summary, SummaryDataPoint, metric, number_data_point,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span, Status, span};
use prost::Message;

fn value(value: any_value::Value) -> AnyValue {
    AnyValue { value: Some(value) }
}

fn pair(key: &str, of: any_value::Value) -> KeyValue {
    KeyValue {
        key: key.to_owned(),
        value: Some(value(of)),
        ..KeyValue::default()
    }
}

fn word(text: &str) -> any_value::Value {
    any_value::Value::StringValue(text.to_owned())
}

fn resource() -> Resource {
    Resource {
        attributes: vec![pair("service.name", word("flakeradar"))],
        ..Resource::default()
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .expect("a client")
}

async fn post(client: &reqwest::Client, url: String, body: Vec<u8>) -> reqwest::Response {
    client
        .post(url)
        .header("x-login", "header-marker")
        .body(body)
        .send()
        .await
        .expect("the collector answers")
}

async fn send(collector: &Collector, path: &str, message: &impl Message) {
    let answer = post(
        &client(),
        format!("{}{path}", collector.url()),
        message.encode_to_vec(),
    )
    .await;
    assert_eq!(answer.status().as_u16(), 200, "{path} is taken");
}

#[tokio::test]
async fn a_span_arrives_with_its_ids_links_events_and_status() {
    let collector = Collector::start();
    let sent = Span {
        name: "GET /api/tests".to_owned(),
        trace_id: vec![0xab; 16],
        span_id: vec![1; 8],
        parent_span_id: vec![2; 8],
        kind: 2,
        attributes: vec![
            pair("s", word("body-marker")),
            pair("i", any_value::Value::IntValue(7)),
            pair("d", any_value::Value::DoubleValue(1.5)),
            pair("b", any_value::Value::BoolValue(true)),
            pair("y", any_value::Value::BytesValue(vec![9])),
        ],
        events: vec![span::Event {
            name: "an event".to_owned(),
            ..span::Event::default()
        }],
        links: vec![span::Link {
            trace_id: vec![3; 16],
            span_id: vec![4; 8],
            ..span::Link::default()
        }],
        status: Some(Status {
            message: "why".to_owned(),
            code: 2,
        }),
        ..Span::default()
    };
    let request = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(resource()),
            scope_spans: vec![ScopeSpans {
                spans: vec![sent],
                ..ScopeSpans::default()
            }],
            ..ResourceSpans::default()
        }],
    };
    send(&collector, "/v1/traces", &request).await;

    let spans = collector.spans();
    let span = spans.first().expect("one span");
    assert_eq!(span.name, "GET /api/tests");
    assert_eq!(span.trace_id, "ab".repeat(16));
    assert_eq!(span.span_id, "01".repeat(8));
    assert_eq!(span.parent_span_id, "02".repeat(8));
    assert_eq!(span.kind, 2);
    assert_eq!(span.attributes["s"], "body-marker");
    assert_eq!(span.attributes["i"], "7");
    assert_eq!(span.attributes["d"], "1.5");
    assert_eq!(span.attributes["b"], "true");
    assert!(span.attributes["y"].contains('9'));
    assert_eq!(span.events, ["an event"]);
    assert_eq!(span.links, [("03".repeat(16), "04".repeat(8))]);
    assert_eq!((span.status_code, span.status_message.as_str()), (2, "why"));
    assert_eq!(span.resource["service.name"], "flakeradar");
    assert!(collector.logs().is_empty() && collector.metrics().is_empty());
    assert!(collector.contains("body-marker"));
    assert!(collector.contains("/v1/traces"));
    assert!(
        !collector.contains("header-marker"),
        "headers are not searched"
    );
    let requests = collector.requests();
    let headers = &requests.first().expect("one request").headers;
    assert!(headers.contains(&("x-login".to_owned(), "header-marker".to_owned())));
    assert_eq!(collector.connections(), 1);
}

#[tokio::test]
async fn a_log_record_arrives_with_its_scope_and_trace() {
    let collector = Collector::start();
    let request = ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(resource()),
            scope_logs: vec![ScopeLogs {
                scope: Some(InstrumentationScope {
                    name: "scope".to_owned(),
                    ..InstrumentationScope::default()
                }),
                log_records: vec![LogRecord {
                    body: Some(value(word("a message"))),
                    severity_text: "WARN".to_owned(),
                    event_name: "server.no_users".to_owned(),
                    trace_id: vec![5; 16],
                    span_id: vec![6; 8],
                    attributes: vec![pair("repo", word("acme/app"))],
                    ..LogRecord::default()
                }],
                ..ScopeLogs::default()
            }],
            ..ResourceLogs::default()
        }],
    };
    send(&collector, "/v1/logs", &request).await;

    let logs = collector.logs();
    let log = logs.first().expect("one record");
    assert_eq!(log.body, "a message");
    assert_eq!(log.severity, "WARN");
    assert_eq!(log.event_name, "server.no_users");
    assert_eq!(log.scope, "scope");
    assert_eq!(log.trace_id, "05".repeat(16));
    assert_eq!(log.span_id, "06".repeat(8));
    assert_eq!(log.attributes["repo"], "acme/app");
    assert_eq!(log.resource["service.name"], "flakeradar");
}

#[tokio::test]
async fn gauges_sums_and_histograms_arrive_as_points() {
    let collector = Collector::start();
    let number = |of| NumberDataPoint {
        attributes: vec![pair("tier", word("flaky"))],
        value: of,
        ..NumberDataPoint::default()
    };
    let named = |name: &str, data| Metric {
        name: name.to_owned(),
        unit: "s".to_owned(),
        data: Some(data),
        ..Metric::default()
    };
    let request = ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(resource()),
            scope_metrics: vec![ScopeMetrics {
                metrics: vec![
                    named(
                        "gauge",
                        metric::Data::Gauge(Gauge {
                            data_points: vec![
                                number(Some(number_data_point::Value::AsInt(3))),
                                number(None),
                            ],
                        }),
                    ),
                    named(
                        "sum",
                        metric::Data::Sum(Sum {
                            data_points: vec![number(Some(number_data_point::Value::AsDouble(
                                2.5,
                            )))],
                            ..Sum::default()
                        }),
                    ),
                    named(
                        "histogram",
                        metric::Data::Histogram(Histogram {
                            data_points: vec![HistogramDataPoint {
                                count: 4,
                                sum: Some(8.0),
                                ..HistogramDataPoint::default()
                            }],
                            ..Histogram::default()
                        }),
                    ),
                    // A kind the server does not make yields no point.
                    named(
                        "summary",
                        metric::Data::Summary(Summary {
                            data_points: vec![SummaryDataPoint::default()],
                        }),
                    ),
                ],
                ..ScopeMetrics::default()
            }],
            ..ResourceMetrics::default()
        }],
    };
    send(&collector, "/v1/metrics", &request).await;

    let points = collector.metrics();
    let seen: Vec<_> = points
        .iter()
        .map(|point| (point.name.as_str(), point.value.to_string(), point.count))
        .collect();
    assert_eq!(
        seen,
        [
            ("gauge", "3".to_owned(), 0),
            ("gauge", "0".to_owned(), 0),
            ("sum", "2.5".to_owned(), 0),
            ("histogram", "8".to_owned(), 4),
        ]
    );
    let first = points.first().expect("a point");
    assert_eq!(first.unit, "s");
    assert_eq!(first.attributes["tier"], "flaky");
    assert_eq!(first.resource["service.name"], "flakeradar");
}

#[tokio::test]
async fn a_gzip_body_is_read_as_it_was_before_compression() {
    let collector = Collector::start();
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(b"squeezed-marker").expect("compressed");
    let body = encoder.finish().expect("compressed");
    let answer = client()
        .post(format!("{}/v1/traces", collector.url()))
        .header("content-encoding", "gzip")
        .body(body)
        .send()
        .await
        .expect("the collector answers");
    assert_eq!(answer.status().as_u16(), 200);
    assert!(collector.contains("squeezed-marker"));
}

#[tokio::test]
async fn an_unavailable_refusing_or_hanging_collector_behaves_so() {
    let collector = Collector::start();
    let url = format!("{}/v1/traces", collector.url());

    collector.set(Behavior::Unavailable);
    let answer = post(&client(), url.clone(), Vec::new()).await;
    assert_eq!(answer.status().as_u16(), 503);

    collector.set(Behavior::Refuse);
    let refused = client().post(&url).send().await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(
        collector.requests().len(),
        1,
        "a refused request is not read"
    );
    assert!(collector.connections() >= 2);

    collector.set(Behavior::Hang);
    let hanging = tokio::spawn(client().post(&url).send());
    wait_until("the hanging request", || async {
        collector.requests().len() == 2
    })
    .await;
    assert!(!hanging.is_finished(), "no answer comes");
    hanging.abort();
}

#[tokio::test]
async fn a_tls_collector_is_reached_only_by_a_client_that_trusts_its_ca() {
    let (collector, ca) = Collector::start_tls();
    let url = format!("{}/v1/traces", collector.url());
    assert!(url.starts_with("https://"), "{url}");

    let stranger = client().post(&url).send().await;
    assert!(stranger.is_err(), "{stranger:?}");

    let trusting = reqwest::Client::builder()
        .no_proxy()
        .tls_certs_merge([reqwest::Certificate::from_pem(ca.as_bytes()).expect("the CA")])
        .build()
        .expect("a client");
    let answer = post(&trusting, url, b"over-tls".to_vec()).await;
    assert_eq!(answer.status().as_u16(), 200);
    assert!(collector.contains("over-tls"));
}

#[test]
fn telemetry_for_a_test_takes_the_log_level_and_exports_without_retries() {
    let collector = Collector::start();
    let test = telemetry(&collector, &[("RUST_LOG", "warn")]);
    tracing::warn!(name: "test.shown", "shown line");
    tracing::info!(name: "test.hidden", "hidden line");
    flushed(&test);
    let stdout = test.stdout();
    assert!(stdout.contains("shown line"), "{stdout}");
    assert!(!stdout.contains("hidden line"), "{stdout}");
    let export = test.settings().telemetry.export.as_ref();
    assert!(!export.expect("the export is on").retry);
    assert!(test.telemetry().meter().is_some());
    assert!(test.into_telemetry().browser_sink().is_none());
}

#[test]
fn telemetry_for_a_test_can_be_off() {
    let collector = Collector::start();
    let test = telemetry(&collector, &[("OTEL_SDK_DISABLED", "true")]);
    flushed(&test);
    assert!(test.settings().telemetry.export.is_none());
    assert!(test.telemetry().meter().is_none());
    assert_eq!(collector.connections(), 0);
}
