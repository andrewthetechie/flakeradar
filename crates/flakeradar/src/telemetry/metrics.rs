//! Durations and counts, measured from the spans of [`super::spans`].
//!
//! A `tracing` layer sees every span whether or not its trace is sampled, so no
//! duration depends on the sampler and no call site records one.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Histogram, Meter, UpDownCounter};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;

use super::allow;
use super::spans::{self, TARGET};

/// The name of the event [`dropped`] writes.
pub const DROPPED_EVENT: &str = "telemetry.queue.dropped";

/// The bucket boundaries the OpenTelemetry HTTP conventions advise for server
/// and client request durations, in seconds.
const HTTP_BOUNDARIES: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
];

/// The bucket boundaries the OpenTelemetry database conventions advise for
/// operation durations, in seconds.
const DB_BOUNDARIES: &[f64] = &[
    0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// Report processing and queue wait have no standard instrument: a Report
/// takes a fraction of a second to a few minutes to process, and a backlog can
/// keep it queued for up to an hour, so the buckets run from 0.1 s to 3600 s.
const REPORT_BOUNDARIES: &[f64] = &[
    0.1, 0.5, 1.0, 5.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0,
];

/// The metric names defined here, shared by the layer and its tests.
mod names {
    pub(super) const REQUEST_DURATION: &str = "http.server.request.duration";
    pub(super) const ACTIVE_REQUESTS: &str = "http.server.active_requests";
    pub(super) const DB_DURATION: &str = "db.client.operation.duration";
    pub(super) const CLIENT_DURATION: &str = "http.client.request.duration";
    pub(super) const REPORT_DURATION: &str = "flakeradar.report.processing.duration";
    pub(super) const QUEUE_WAIT: &str = "flakeradar.report.queue.wait";
    pub(super) const DROPPED: &str = "flakeradar.queue.dropped";
}

/// One scalar field value as the layer recorded it.
#[derive(Debug, Clone)]
enum Scalar {
    /// Text from a string, a display value, a boolean or an out-of-range unsigned.
    Text(String),
    /// A signed or small unsigned integer.
    Int(i64),
    /// A float.
    Float(f64),
}

impl Scalar {
    /// The field as the text a metric label carries.
    fn text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Int(number) => number.to_string(),
            Self::Float(number) => number.to_string(),
        }
    }

    /// The field as a signed integer, when it is one.
    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(number) => Some(*number),
            Self::Text(text) => text.parse().ok(),
            Self::Float(_) => None,
        }
    }

    /// The field as a float, when it was recorded as one.
    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(number) => Some(*number),
            Self::Text(_) | Self::Int(_) => None,
        }
    }
}

/// The fields of one span, by name.
#[derive(Debug, Default)]
struct Fields(BTreeMap<String, Scalar>);

impl Fields {
    /// Adds or replaces the fields of `record`.
    fn capture(&mut self, record: &Record<'_>) {
        record.record(self);
    }
}

impl Visit for Fields {
    fn record_f64(&mut self, field: &Field, value: f64) {
        let _ = self.0.insert(field.name().to_owned(), Scalar::Float(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        let _ = self.0.insert(field.name().to_owned(), Scalar::Int(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        let _ = self
            .0
            .insert(field.name().to_owned(), Scalar::Text(value.to_string()));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        let _ = self
            .0
            .insert(field.name().to_owned(), Scalar::Text(value.to_owned()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let _ = self
            .0
            .insert(field.name().to_owned(), Scalar::Text(format!("{value:?}")));
    }
}

/// The instruments one layer records on.
#[derive(Debug)]
struct Instruments {
    request_duration: Histogram<f64>,
    active_requests: UpDownCounter<i64>,
    db_duration: Histogram<f64>,
    client_duration: Histogram<f64>,
    report_duration: Histogram<f64>,
    queue_wait: Histogram<f64>,
    dropped: Counter<u64>,
}

impl Instruments {
    fn new(meter: &Meter) -> Self {
        Self {
            request_duration: meter
                .f64_histogram(names::REQUEST_DURATION)
                .with_description("Duration of HTTP server requests.")
                .with_unit("s")
                .with_boundaries(HTTP_BOUNDARIES.to_vec())
                .build(),
            active_requests: meter
                .i64_up_down_counter(names::ACTIVE_REQUESTS)
                .with_description("Number of active HTTP server requests.")
                .with_unit("{request}")
                .build(),
            db_duration: meter
                .f64_histogram(names::DB_DURATION)
                .with_description("Duration of database client operations.")
                .with_unit("s")
                .with_boundaries(DB_BOUNDARIES.to_vec())
                .build(),
            client_duration: meter
                .f64_histogram(names::CLIENT_DURATION)
                .with_description("Duration of HTTP client requests.")
                .with_unit("s")
                .with_boundaries(HTTP_BOUNDARIES.to_vec())
                .build(),
            report_duration: meter
                .f64_histogram(names::REPORT_DURATION)
                .with_description("Duration of Report processing.")
                .with_unit("s")
                .with_boundaries(REPORT_BOUNDARIES.to_vec())
                .build(),
            queue_wait: meter
                .f64_histogram(names::QUEUE_WAIT)
                .with_description("Time a Report waited in the queue.")
                .with_unit("s")
                .with_boundaries(REPORT_BOUNDARIES.to_vec())
                .build(),
            dropped: meter
                .u64_counter(names::DROPPED)
                .with_description("Work dropped because a queue was full.")
                .with_unit("{item}")
                .build(),
        }
    }
}

/// What the layer remembers of one span until it closes.
#[derive(Debug)]
struct SpanState {
    start: Instant,
    fields: Fields,
    active_attributes: Vec<KeyValue>,
    queue_wait_recorded: bool,
}

/// The layer that records durations and requests in progress on its meter.
#[derive(Debug, Clone)]
struct MetricsLayer {
    instruments: Arc<Instruments>,
}

impl<S> Layer<S> for MetricsLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let metadata = attrs.metadata();
        if metadata.target() != TARGET {
            return;
        }
        let mut fields = Fields::default();
        attrs.record(&mut fields);
        let active_attributes = if metadata.name() == spans::HTTP_SERVER {
            let attributes = labels(names::ACTIVE_REQUESTS, &fields, &["http.request.method"]);
            self.instruments.active_requests.add(1, &attributes);
            attributes
        } else {
            Vec::new()
        };
        let mut state = SpanState {
            start: Instant::now(),
            fields,
            active_attributes,
            queue_wait_recorded: false,
        };
        if metadata.name() == spans::REPORT {
            record_queue_wait(&self.instruments, &mut state);
        }
        // The registry holds every span it announces to a layer.
        #[expect(
            clippy::expect_used,
            reason = "the registry owns the span it just announced"
        )]
        let span = ctx
            .span(id)
            .expect("a newly announced span is in the registry");
        span.extensions_mut().insert(state);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        #[expect(clippy::expect_used, reason = "the registry holds every open span")]
        let span = ctx.span(id).expect("an open span is in the registry");
        // A library statement span passes the metrics filter under a traced
        // span, but it carries no measurement of its own and has no state.
        if span.metadata().target() != TARGET {
            return;
        }
        let is_report = span.metadata().name() == spans::REPORT;
        let mut extensions = span.extensions_mut();
        if let Some(state) = extensions.get_mut::<SpanState>() {
            state.fields.capture(values);
            if is_report {
                record_queue_wait(&self.instruments, state);
            }
        }
    }

    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let metadata = event.metadata();
        if metadata.target() != TARGET || metadata.name() != DROPPED_EVENT {
            return;
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        let attributes = labels(names::DROPPED, &fields, &["queue"]);
        self.instruments.dropped.add(1, &attributes);
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        #[expect(clippy::expect_used, reason = "the registry holds the span it closes")]
        let span = ctx.span(&id).expect("a closing span is in the registry");
        let name = span.metadata().name();
        let Some(state) = span.extensions_mut().remove::<SpanState>() else {
            return;
        };
        let duration = state.start.elapsed().as_secs_f64();
        match name {
            spans::HTTP_SERVER => {
                let attributes = labels(
                    names::REQUEST_DURATION,
                    &state.fields,
                    &[
                        "error.type",
                        "http.request.method",
                        "http.response.status_code",
                        "http.route",
                        "url.scheme",
                    ],
                );
                self.instruments
                    .request_duration
                    .record(duration, &attributes);
                self.instruments
                    .active_requests
                    .add(-1, &state.active_attributes);
            }
            spans::OUTBOUND => {
                let attributes = labels(
                    names::CLIENT_DURATION,
                    &state.fields,
                    &[
                        "error.type",
                        "http.request.method",
                        "http.response.status_code",
                        "peer.kind",
                        "server.address",
                        "server.port",
                        "url.scheme",
                    ],
                );
                self.instruments
                    .client_duration
                    .record(duration, &attributes);
            }
            spans::REPORT => {
                let attributes = labels(
                    names::REPORT_DURATION,
                    &state.fields,
                    &["report.kind", "report.outcome"],
                );
                self.instruments
                    .report_duration
                    .record(duration, &attributes);
            }
            _ if state.fields.0.contains_key("db.operation.name") => {
                let attributes = labels(
                    names::DB_DURATION,
                    &state.fields,
                    &["db.operation.name", "db.system.name", "error.type"],
                );
                self.instruments.db_duration.record(duration, &attributes);
            }
            _ => {}
        }
    }
}

/// Records the queue wait of `state` once, when the span carries its value.
///
/// A processing span sets the wait at creation, so it is reported when the
/// Report starts rather than when processing ends; a span that records it later
/// reports it when the field arrives. One span is one try, so each try gives
/// one sample.
fn record_queue_wait(instruments: &Instruments, state: &mut SpanState) {
    if state.queue_wait_recorded {
        return;
    }
    let Some(wait) = state
        .fields
        .0
        .get("report.queue_wait_seconds")
        .and_then(Scalar::as_f64)
    else {
        return;
    };
    let attributes = labels(names::QUEUE_WAIT, &state.fields, &["report.kind"]);
    instruments.queue_wait.record(wait, &attributes);
    state.queue_wait_recorded = true;
}

/// The allowed label values `fields` holds for `instrument`, in `keys` order.
fn labels(instrument: &str, fields: &Fields, keys: &[&'static str]) -> Vec<KeyValue> {
    keys.iter()
        .filter_map(|key| {
            if !allow::metric_label(instrument, key) {
                return None;
            }
            let scalar = fields.0.get(*key)?;
            label_value(key, scalar)
        })
        .collect()
}

/// One label as the attribute type the semantic convention asks for.
fn label_value(key: &'static str, scalar: &Scalar) -> Option<KeyValue> {
    if matches!(key, "http.response.status_code" | "server.port") {
        return scalar.as_i64().map(|number| KeyValue::new(key, number));
    }
    Some(KeyValue::new(key, scalar.text()))
}

/// The layer that records durations and requests in progress on `meter`.
#[expect(
    clippy::needless_pass_by_value,
    reason = "the planned interface takes the Meter by value; exporters clone it"
)]
#[must_use]
pub fn layer<S>(meter: Meter) -> impl Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    MetricsLayer {
        instruments: Arc::new(Instruments::new(&meter)),
    }
}

/// A queue in memory that drops work or spans when it is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DroppedQueue {
    /// Issue filing.
    Filing,
    /// Webhook delivery.
    Webhook,
    /// The export queue of request, Report, background and outbound spans.
    Spans,
    /// The export queue of SeaORM statement spans.
    StatementSpans,
}

impl DroppedQueue {
    /// The metric label's value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Filing => "filing",
            Self::Webhook => "webhook",
            Self::Spans => "spans",
            Self::StatementSpans => "statement_spans",
        }
    }
}

/// Reports that `queue` dropped one item of work.
///
/// The event is on [`TARGET`], so stdout does not print it and the layer counts it.
pub fn dropped(queue: DroppedQueue) {
    tracing::info!(name: DROPPED_EVENT, target: TARGET, queue = queue.as_str(), "a queue dropped work");
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use axum::http::Method;
    use flakeradar_core::tracker::TrackerKind;
    use opentelemetry::KeyValue;
    use opentelemetry::metrics::MeterProvider as _;
    use opentelemetry_sdk::error::OTelSdkResult;
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics};
    use opentelemetry_sdk::metrics::exporter::PushMetricExporter;
    use opentelemetry_sdk::metrics::{
        Aggregation, Instrument, PeriodicReader, SdkMeterProvider, Stream, Temporality,
    };
    use tracing_subscriber::Registry;
    use tracing_subscriber::layer::SubscriberExt as _;
    use url::Url;

    use super::{DroppedQueue, Fields, Scalar, label_value, labels};
    use crate::telemetry::spans::{self, BackgroundTask, Peer, TARGET};

    /// One collected data point, flattened for assertions.
    #[derive(Debug, Clone)]
    struct Point {
        name: String,
        unit: String,
        attributes: BTreeMap<String, String>,
        value: f64,
        count: u64,
    }

    fn attrs<'a>(pairs: impl Iterator<Item = &'a KeyValue>) -> BTreeMap<String, String> {
        pairs
            .map(|pair| {
                (
                    pair.key.as_str().to_owned(),
                    pair.value.as_str().into_owned(),
                )
            })
            .collect()
    }

    /// Keeps the data points one collection exported.
    #[derive(Debug)]
    struct Capture(Arc<Mutex<Vec<Point>>>);

    #[expect(
        clippy::cast_precision_loss,
        reason = "a test's metric counts and values are far below 2^53"
    )]
    fn extract(metrics: &ResourceMetrics) -> Vec<Point> {
        let mut found = Vec::new();
        let mut push = |name: &str, unit: &str, pairs: &[KeyValue], value: f64, count: u64| {
            found.push(Point {
                name: name.to_owned(),
                unit: unit.to_owned(),
                attributes: attrs(pairs.iter()),
                value,
                count,
            });
        };
        for scope in metrics.scope_metrics() {
            for metric in scope.metrics() {
                match metric.data() {
                    AggregatedMetrics::F64(data) => match data {
                        MetricData::Histogram(histogram) => {
                            for dp in histogram.data_points() {
                                push(
                                    metric.name(),
                                    metric.unit(),
                                    &dp.attributes().cloned().collect::<Vec<_>>(),
                                    dp.sum(),
                                    dp.count(),
                                );
                            }
                        }
                        MetricData::Gauge(gauge) => {
                            for dp in gauge.data_points() {
                                push(
                                    metric.name(),
                                    metric.unit(),
                                    &dp.attributes().cloned().collect::<Vec<_>>(),
                                    dp.value(),
                                    1,
                                );
                            }
                        }
                        MetricData::Sum(sum) => {
                            for dp in sum.data_points() {
                                push(
                                    metric.name(),
                                    metric.unit(),
                                    &dp.attributes().cloned().collect::<Vec<_>>(),
                                    dp.value(),
                                    1,
                                );
                            }
                        }
                        MetricData::ExponentialHistogram(_) => {}
                    },
                    AggregatedMetrics::I64(data) => {
                        if let MetricData::Sum(sum) = data {
                            for dp in sum.data_points() {
                                push(
                                    metric.name(),
                                    metric.unit(),
                                    &dp.attributes().cloned().collect::<Vec<_>>(),
                                    dp.value() as f64,
                                    1,
                                );
                            }
                        }
                    }
                    AggregatedMetrics::U64(data) => {
                        if let MetricData::Sum(sum) = data {
                            for dp in sum.data_points() {
                                push(
                                    metric.name(),
                                    metric.unit(),
                                    &dp.attributes().cloned().collect::<Vec<_>>(),
                                    dp.value() as f64,
                                    1,
                                );
                            }
                        }
                    }
                }
            }
        }
        found
    }

    impl PushMetricExporter for Capture {
        fn export(&self, metrics: &ResourceMetrics) -> impl Future<Output = OTelSdkResult> + Send {
            *self.0.lock().unwrap_or_else(PoisonError::into_inner) = extract(metrics);
            std::future::ready(Ok(()))
        }

        fn force_flush(&self) -> OTelSdkResult {
            Ok(())
        }

        fn shutdown_with_timeout(&self, _timeout: Duration) -> OTelSdkResult {
            Ok(())
        }

        fn temporality(&self) -> Temporality {
            Temporality::Cumulative
        }
    }

    /// A provider with the metrics layer, collected on demand.
    struct Harness {
        provider: SdkMeterProvider,
        captured: Arc<Mutex<Vec<Point>>>,
    }

    impl Harness {
        fn points(&self) -> Vec<Point> {
            self.provider.force_flush().expect("the provider flushes");
            self.captured
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    /// Runs `work` with the metrics layer and a capturing reader.
    fn with_layer(work: impl FnOnce(&Harness)) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let exporter = Capture(Arc::clone(&captured));
        exporter.force_flush().expect("the stub exporter flushes");
        let reader = PeriodicReader::builder(exporter)
            .with_interval(Duration::from_secs(3600))
            .build();
        let provider = SdkMeterProvider::builder()
            .with_reader(reader)
            .with_view(|instrument: &Instrument| {
                (instrument.name() == "test.exponential").then(|| {
                    Stream::builder()
                        .with_aggregation(Aggregation::Base2ExponentialHistogram {
                            max_size: 4,
                            max_scale: 2,
                            record_min_max: false,
                        })
                        .build()
                        .expect("the exponential view builds")
                })
            })
            .build();
        let layer = super::layer(provider.meter("test"));
        let subscriber = Registry::default().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            let harness = Harness { provider, captured };
            work(&harness);
            let _ = harness.provider.shutdown();
        });
    }

    /// The collected points called `name`.
    fn named<'a>(points: &'a [Point], name: &str) -> Vec<&'a Point> {
        points.iter().filter(|point| point.name == name).collect()
    }

    #[test]
    fn the_helpers_keep_the_allowed_typed_values_and_drop_the_rest() {
        assert_eq!(Scalar::Int(7).text(), "7");
        assert_eq!(Scalar::Float(1.5).text(), "1.5");
        assert_eq!(Scalar::Text("x".to_owned()).text(), "x");
        assert_eq!(Scalar::Int(7).as_i64(), Some(7));
        assert_eq!(Scalar::Text("200".to_owned()).as_i64(), Some(200));
        assert_eq!(Scalar::Text("no".to_owned()).as_i64(), None);
        assert_eq!(Scalar::Float(1.5).as_i64(), None);
        assert_eq!(Scalar::Float(1.5).as_f64(), Some(1.5));
        assert_eq!(Scalar::Int(1).as_f64(), None);
        assert_eq!(
            label_value("http.response.status_code", &Scalar::Int(503)),
            Some(KeyValue::new("http.response.status_code", 503_i64))
        );
        assert_eq!(
            label_value("http.response.status_code", &Scalar::Text("no".to_owned())),
            None
        );
        let fields = Fields(BTreeMap::from([
            ("repo".to_owned(), Scalar::Text("acme/secret".to_owned())),
            (
                "http.request.method".to_owned(),
                Scalar::Text("GET".to_owned()),
            ),
        ]));
        let kept = labels(
            "http.server.request.duration",
            &fields,
            &["repo", "http.route", "http.request.method"],
        );
        assert_eq!(kept, [KeyValue::new("http.request.method", "GET")]);
    }

    #[test]
    fn a_request_records_its_duration_and_active_count_and_drops_private_fields() {
        with_layer(|harness| {
            let span = spans::server(&Method::GET, Some("/api/tests"));
            let entered = span.enter();
            span.record("repo", "acme/secret");
            span.record("report.id", 7_i64);
            let active = harness.points();
            let active = named(&active, "http.server.active_requests");
            assert_eq!(active.len(), 1);
            assert_eq!(active[0].value, 1.0);
            assert_eq!(active[0].attributes["http.request.method"], "GET");
            drop(entered);

            span.record("http.response.status_code", 200_u16);
            drop(span);
            let points = harness.points();
            let duration = named(&points, "http.server.request.duration");
            assert_eq!(duration.len(), 1);
            assert_eq!(duration[0].unit, "s");
            assert_eq!(duration[0].count, 1);
            assert!(duration[0].value >= 0.0);
            assert_eq!(duration[0].attributes["http.request.method"], "GET");
            assert_eq!(duration[0].attributes["http.route"], "/api/tests");
            assert_eq!(duration[0].attributes["http.response.status_code"], "200");
            assert_eq!(duration[0].attributes["url.scheme"], "http");
            for private in ["repo", "report.id", "url.template"] {
                assert!(!duration[0].attributes.contains_key(private));
            }
            let active = named(&points, "http.server.active_requests");
            assert_eq!(active[0].value, 0.0);
        });
    }

    #[test]
    fn a_cancelled_request_leaves_the_active_count_at_zero_and_keeps_no_route() {
        with_layer(|harness| {
            let span = spans::server(&Method::POST, None);
            drop(span);
            let points = harness.points();
            let duration = named(&points, "http.server.request.duration");
            assert_eq!(duration.len(), 1);
            assert_eq!(duration[0].attributes["http.request.method"], "POST");
            assert!(!duration[0].attributes.contains_key("http.route"));
            let active = named(&points, "http.server.active_requests");
            assert_eq!(active[0].value, 0.0);
        });
    }

    #[test]
    fn a_database_outbound_and_report_span_record_their_durations() {
        with_layer(|harness| {
            let span = tracing::info_span!(
                target: TARGET,
                "list tests",
                db.operation.name = "list tests",
                db.system.name = "postgresql",
                repo = "acme/secret",
                report.id = 7_i64,
            );
            span.in_scope(|| {});
            drop(span);
            let url = Url::parse("https://git.example.com/acme/secret?q=1").expect("a URL");
            let outbound = spans::outbound(
                &Method::POST,
                Peer::Tracker(TrackerKind::GitHub),
                Some(&url),
                Some("/repos/{}/{}"),
            );
            outbound.record("http.response.status_code", 201_u16);
            drop(outbound);
            let report = spans::report(7, "junit", Duration::from_secs(30), None);
            report.record("report.outcome", "processed");
            drop(report);
            let no_wait =
                tracing::info_span!(target: TARGET, spans::REPORT, report.kind = "pipeline");
            no_wait.in_scope(|| {});
            drop(no_wait);
            drop(spans::background(BackgroundTask::Digest, &[]));
            let foreign = tracing::info_span!(
                target: "flakeradar::other",
                "foreign",
                db.operation.name = "ignored",
            );
            foreign.record("db.operation.name", "still ignored");
            drop(foreign);

            let points = harness.points();
            let db = named(&points, "db.client.operation.duration");
            assert_eq!(db.len(), 1);
            assert_eq!(db[0].unit, "s");
            assert_eq!(db[0].attributes["db.operation.name"], "list tests");
            assert_eq!(db[0].attributes["db.system.name"], "postgresql");
            assert!(!db[0].attributes.contains_key("repo"));
            assert!(!db[0].attributes.contains_key("report.id"));

            let client = named(&points, "http.client.request.duration");
            assert_eq!(client.len(), 1);
            assert_eq!(client[0].attributes["http.request.method"], "POST");
            assert_eq!(client[0].attributes["http.response.status_code"], "201");
            assert_eq!(client[0].attributes["peer.kind"], "github");
            assert_eq!(client[0].attributes["server.address"], "git.example.com");
            assert_eq!(client[0].attributes["server.port"], "443");
            assert_eq!(client[0].attributes["url.scheme"], "https");
            assert!(!client[0].attributes.contains_key("url.template"));

            let report = named(&points, "flakeradar.report.processing.duration");
            assert_eq!(report.len(), 2);
            let processed = report
                .iter()
                .find(|point| point.attributes.contains_key("report.outcome"))
                .expect("the processed Report point");
            assert_eq!(processed.attributes["report.kind"], "junit");
            assert_eq!(processed.attributes["report.outcome"], "processed");
            let wait = named(&points, "flakeradar.report.queue.wait");
            assert_eq!(wait.len(), 1);
            assert_eq!(wait[0].value, 30.0);
            assert_eq!(wait[0].count, 1);
            assert_eq!(wait[0].attributes["report.kind"], "junit");
            assert!(!wait[0].attributes.contains_key("report.queue_wait_seconds"));
        });
    }

    #[test]
    fn a_queue_wait_is_recorded_once_at_the_span_start_or_when_it_is_recorded() {
        with_layer(|harness| {
            let created = spans::report(1, "junit", Duration::from_secs(30), None);
            let open = harness.points();
            let wait = named(&open, "flakeradar.report.queue.wait");
            assert_eq!(
                wait.len(),
                1,
                "recorded at creation, before the span closes"
            );
            assert_eq!(wait[0].value, 30.0);
            assert_eq!(wait[0].attributes["report.kind"], "junit");
            created.record("report.queue_wait_seconds", 5.0_f64);
            drop(created);
            let after = harness.points();
            assert_eq!(
                named(&after, "flakeradar.report.queue.wait").len(),
                1,
                "a later record on the same try adds no second sample"
            );

            let late = tracing::info_span!(
                target: TARGET,
                spans::REPORT,
                report.kind = "pipeline",
                report.queue_wait_seconds = tracing::field::Empty,
            );
            late.record("report.queue_wait_seconds", 12.0_f64);
            late.record("report.queue_wait_seconds", 13.0_f64);
            let mid = harness.points();
            let waits: Vec<_> = named(&mid, "flakeradar.report.queue.wait");
            assert_eq!(waits.len(), 2, "one sample for each try");
            let late_wait = waits
                .iter()
                .find(|point| {
                    point.attributes.get("report.kind").map(String::as_str) == Some("pipeline")
                })
                .expect("the late try's sample");
            assert_eq!(late_wait.value, 12.0);
            drop(late);
            let done = harness.points();
            assert_eq!(named(&done, "flakeradar.report.queue.wait").len(), 2);
        });
    }

    #[test]
    fn aborted_outcomes_are_allowed_and_background_errors_are_not_metric_labels() {
        with_layer(|harness| {
            let report = spans::report(1, "junit", Duration::ZERO, None);
            report.record("report.outcome", "aborted");
            drop(report);
            let background = spans::background(BackgroundTask::Prune, &[]);
            background.record("error.type", "database");
            drop(background);
            let points = harness.points();
            let report_points: Vec<_> = named(&points, "flakeradar.report.processing.duration");
            assert_eq!(report_points.len(), 1);
            assert_eq!(report_points[0].attributes["report.outcome"], "aborted");
            assert_eq!(
                report_points[0]
                    .attributes
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                ["report.kind", "report.outcome"]
            );
            assert!(
                points
                    .iter()
                    .all(|point| !point.attributes.values().any(|value| value == "database"))
            );
            assert!(named(&points, "flakeradar.background.duration").is_empty());
        });
    }

    #[test]
    fn a_dropped_event_counts_by_queue_and_other_events_do_not() {
        with_layer(|harness| {
            super::dropped(DroppedQueue::Filing);
            super::dropped(DroppedQueue::Webhook);
            tracing::info!(name: "other", target: "flakeradar::other", "ignored");
            tracing::info!(name: "other.event", target: TARGET, "ignored");
            let extra = harness.provider.meter("extra");
            extra.i64_gauge("test.i64_gauge").build().record(1, &[]);
            extra.u64_gauge("test.u64_gauge").build().record(1, &[]);
            extra.f64_gauge("test.f64_gauge").build().record(1.0, &[]);
            extra.f64_counter("test.f64_counter").build().add(1.0, &[]);
            extra
                .f64_histogram("test.exponential")
                .build()
                .record(1.0, &[]);
            let points = harness.points();
            let dropped = named(&points, "flakeradar.queue.dropped");
            assert_eq!(dropped.len(), 2);
            for (queue, expected) in [("filing", 1.0), ("webhook", 1.0)] {
                let point = dropped
                    .iter()
                    .find(|point| point.attributes["queue"] == queue)
                    .expect("a dropped point for the queue");
                assert_eq!(point.attributes.len(), 1);
                assert_eq!(point.value, expected);
            }
        });
    }
}
