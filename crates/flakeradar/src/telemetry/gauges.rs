//! The operational gauges, defined once for `/metrics` and for OTLP.

// Rust guideline compliant 2026-07-21

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use opentelemetry::KeyValue;
use opentelemetry::metrics::{AsyncInstrument, Meter};
use sea_orm::DatabaseConnection;
use tokio::task::JoinHandle;

use flakeradar_core::model::ReportStatus;
use flakeradar_db::trackers::tracker_health;
use flakeradar_db::{
    DbError, WORKER_LOCK_KEY, job_tier_counts, last_processed_at, queue_facts,
    report_status_counts, test_tier_counts,
};

use crate::telemetry::allow;
use crate::totp_key::TotpKeys;

/// The tiers the tier gauges report, in the order `/metrics` lists them.
const TIER_ORDER: [&str; 3] = ["flaky", "suspect", "stable"];

/// The one gauge that `/metrics` leaves out when its read fails.
const TOTP_UNREADABLE: &str = "flakeradar.totp_unreadable_secrets";

/// One gauge's names in both outputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GaugeDef {
    /// The OTLP instrument name, which translates to the Prometheus name.
    pub otel_name: &'static str,
    /// The OTLP unit. Never `1`, which the translation turns into `_ratio`.
    pub unit: &'static str,
    /// The series name in `/metrics`.
    pub prometheus_name: &'static str,
    /// The `HELP` text in `/metrics`.
    pub help: &'static str,
    /// The label that tells the series apart, when there is one.
    pub label: Option<&'static str>,
}

/// Every gauge, in the order `/metrics` lists them.
pub const GAUGES: [GaugeDef; 8] = [
    GaugeDef {
        otel_name: "flakeradar.reports",
        unit: "{report}",
        prometheus_name: "flakeradar_reports",
        help: "Reports by current status.",
        label: Some("status"),
    },
    GaugeDef {
        otel_name: "flakeradar.oldest_pending_report_age",
        unit: "s",
        prometheus_name: "flakeradar_oldest_pending_report_age_seconds",
        help: "Age in seconds of the oldest pending Report; 0 when the queue is empty.",
        label: None,
    },
    GaugeDef {
        otel_name: "flakeradar.processor_leader",
        unit: "",
        prometheus_name: "flakeradar_processor_leader",
        help: "1 when any database session holds the Report processor advisory lock.",
        label: None,
    },
    GaugeDef {
        otel_name: "flakeradar.tests",
        unit: "{test}",
        prometheus_name: "flakeradar_tests",
        help: "Tests by tier (flaky, suspect, stable).",
        label: Some("tier"),
    },
    GaugeDef {
        otel_name: "flakeradar.jobs",
        unit: "{job}",
        prometheus_name: "flakeradar_jobs",
        help: "Jobs by tier (flaky, suspect, stable).",
        label: Some("tier"),
    },
    GaugeDef {
        otel_name: "flakeradar.tracker_failing",
        unit: "",
        prometheus_name: "flakeradar_tracker_failing",
        help: "1 when an enabled Tracker is failing, 0 when it is healthy.",
        label: Some("tracker"),
    },
    GaugeDef {
        otel_name: "flakeradar.last_report_processed_timestamp",
        unit: "s",
        prometheus_name: "flakeradar_last_report_processed_timestamp_seconds",
        help: "Unix time of the most recently processed Report still retained; absent until the first Report is processed, and it can move backwards or disappear again once retention deletes processed Reports (REPORT_RETENTION_DAYS).",
        label: None,
    },
    GaugeDef {
        otel_name: "flakeradar.totp_unreadable_secrets",
        unit: "{user}",
        prometheus_name: "flakeradar_totp_unreadable_secrets",
        help: "Users with 2FA on whose secret no configured key opens.",
        label: None,
    },
];

/// One value of one gauge.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// Which gauge.
    pub def: &'static GaugeDef,
    /// The label's value, when the gauge has a label.
    pub label: Option<String>,
    /// The value.
    pub value: f64,
    /// Whether the value is a count, which `/metrics` prints without a point.
    pub integer: bool,
}

/// Reads every gauge from the database.
///
/// A failed 2FA-secret read omits only that gauge, as `/metrics` always did; a
/// failed read of any other gauge is an error.
///
/// # Errors
///
/// Returns [`DbError`] when one of the other queries fails.
pub async fn read(pool: &DatabaseConnection, keys: &TotpKeys) -> Result<Vec<Sample>, DbError> {
    let facts = queue_facts(pool, WORKER_LOCK_KEY).await?;
    let statuses = report_status_counts(pool).await?;
    let tests = test_tier_counts(pool).await?;
    let jobs = job_tier_counts(pool).await?;
    let last_processed = last_processed_at(pool).await?;
    let trackers = tracker_health(pool).await?;

    let mut samples = Vec::new();
    for status in ReportStatus::ALL.map(ReportStatus::as_str) {
        let count = statuses.get(status).copied().unwrap_or_default();
        samples.push(Sample {
            def: &GAUGES[0],
            label: Some(status.to_owned()),
            value: signed_count_f64(count),
            integer: true,
        });
    }
    samples.push(Sample {
        def: &GAUGES[1],
        label: None,
        value: facts.oldest,
        integer: false,
    });
    samples.push(Sample {
        def: &GAUGES[2],
        label: None,
        value: f64::from(u8::from(facts.leader)),
        integer: true,
    });
    for (def, counts) in [(&GAUGES[3], &tests), (&GAUGES[4], &jobs)] {
        for tier in TIER_ORDER {
            let count = counts.get(tier).copied().unwrap_or_default();
            samples.push(Sample {
                def,
                label: Some(tier.to_owned()),
                value: signed_count_f64(count),
                integer: true,
            });
        }
    }
    for tracker in trackers.iter().filter(|tracker| tracker.enabled) {
        samples.push(Sample {
            def: &GAUGES[5],
            label: Some(tracker.name.clone()),
            value: f64::from(u8::from(tracker.failing)),
            integer: true,
        });
    }
    if let Some(value) = last_processed {
        samples.push(Sample {
            def: &GAUGES[6],
            label: None,
            value,
            integer: false,
        });
    }
    if let Ok(unreadable) = crate::totp::unreadable(pool, keys).await {
        samples.push(Sample {
            def: &GAUGES[7],
            label: None,
            value: count_f64(unreadable),
            integer: true,
        });
    }
    Ok(samples)
}

/// A gauge count as the float the OTLP instrument records.
#[expect(
    clippy::cast_precision_loss,
    reason = "gauge counts of Reports, Tests, Jobs and Users stay far below 2^53"
)]
fn count_f64(count: u64) -> f64 {
    count as f64
}

/// An `i64` count as the float the OTLP instrument records.
fn signed_count_f64(count: i64) -> f64 {
    count_f64(u64::try_from(count).unwrap_or_default())
}

/// `samples` in the Prometheus text format.
///
/// The families come in [`GAUGES`] order whatever order `samples` has, so the
/// text is the same body `/metrics` served before the definition moved here.
#[must_use]
pub fn render_prometheus(samples: &[Sample]) -> String {
    let mut lines = Vec::new();
    for def in &GAUGES {
        let present = samples.iter().any(|sample| sample.def == def);
        if def.otel_name == TOTP_UNREADABLE && !present {
            continue;
        }
        lines.push(format!("# HELP {} {}", def.prometheus_name, def.help));
        lines.push(format!("# TYPE {} gauge", def.prometheus_name));
        for sample in samples.iter().filter(|sample| sample.def == def) {
            lines.push(render_sample(def, sample));
        }
    }
    let mut body = lines.join("\n");
    body.push('\n');
    body
}

/// One sample line of `/metrics`.
fn render_sample(def: &GaugeDef, sample: &Sample) -> String {
    let head = match (def.label, sample.label.as_deref()) {
        (Some(key), Some(value)) => {
            format!(
                "{}{{{key}=\"{}\"}}",
                def.prometheus_name,
                escape_label(value)
            )
        }
        _ => def.prometheus_name.to_owned(),
    };
    let value = if sample.integer {
        format!("{:.0}", sample.value)
    } else {
        render_seconds(sample.value)
    };
    format!("{head} {value}")
}

/// Escapes a Prometheus label value's backslash, quote and newline characters.
fn escape_label(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            _ => escaped.push(character),
        }
    }
    escaped
}

/// Renders a float with a decimal point, which is the form Prometheus reads.
///
/// A sample line prints `0.0` for an empty queue, where Rust's own `Display` would
/// print `0`. Every value here is a number of seconds or an epoch, so none is
/// large enough to print in exponent notation.
fn render_seconds(value: f64) -> String {
    let text = format!("{value}");
    if value.is_finite() && !text.contains('.') {
        return format!("{text}.0");
    }
    text
}

/// The task that reads the gauges, stopped when the value is dropped.
#[derive(Debug, Default)]
pub struct GaugeTask {
    handle: Option<JoinHandle<()>>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
}

impl GaugeTask {
    /// Stops the task and waits for it, aborting it when a read hangs.
    ///
    /// The task is asked to stop between reads so it leaves its reading in the
    /// cell for the last export; a read that has not finished within `limit` is
    /// aborted so the pool can close without waiting for it.
    pub async fn stop(&mut self, limit: Duration) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let Some(mut handle) = self.handle.take() else {
            return;
        };
        if tokio::time::timeout(limit, &mut handle).await.is_err() {
            handle.abort();
            let _ = handle.await;
        }
    }

    /// Whether the task exists and has not ended yet, for the lifespan test.
    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.handle
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
    }
}

impl Drop for GaugeTask {
    fn drop(&mut self) {
        if let Some(task) = &self.handle {
            task.abort();
        }
    }
}

/// One completed read of every gauge and when it finished.
#[derive(Debug)]
struct Reading {
    at: tokio::time::Instant,
    samples: Vec<Sample>,
}

/// The latest reading, or `None` after a failed read or before the first one.
type Cell = Arc<Mutex<Option<Reading>>>;

fn guard(cell: &Cell) -> MutexGuard<'_, Option<Reading>> {
    cell.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Records the current gauge values on `meter`, reading the cell each export.
fn install(meter: &Meter, cell: &Cell, interval: Duration) {
    for def in &GAUGES {
        let cell = Arc::clone(cell);
        let mut builder = meter
            .f64_observable_gauge(def.otel_name)
            .with_description(def.help);
        if !def.unit.is_empty() {
            builder = builder.with_unit(def.unit);
        }
        let _ = builder
            .with_callback(move |observer| observe(def, &cell, interval, observer))
            .build();
    }
}

/// Observes `def` from the cell, omitting it when the cell is empty or stale.
fn observe(
    def: &'static GaugeDef,
    cell: &Cell,
    interval: Duration,
    observer: &dyn AsyncInstrument<f64>,
) {
    let reading = guard(cell);
    let Some(reading) = reading.as_ref() else {
        return;
    };
    if reading.at.elapsed() > interval.saturating_mul(2) {
        return;
    }
    for sample in reading.samples.iter().filter(|sample| sample.def == def) {
        let attributes = match (def.label, sample.label.as_deref()) {
            (Some(label), Some(value)) if allow::metric_label(def.otel_name, label) => {
                vec![KeyValue::new(label, value.to_owned())]
            }
            _ => Vec::new(),
        };
        observer.observe(sample.value, &attributes);
    }
}

/// What the gauge log events are named; both messages are fixed text.
const READ_FAILED_EVENT: &str = "telemetry.gauges.read_failed";
const READ_RECOVERED_EVENT: &str = "telemetry.gauges.read_recovered";

/// Stores one read in `cell` and logs the transitions between failing and working.
///
/// A failed read empties the cell so no export repeats old values. The error
/// text stays out of the log, because a database error can quote a value.
fn record(cell: &Cell, failing: &mut bool, result: Result<Vec<Sample>, DbError>) {
    if let Ok(samples) = result {
        *guard(cell) = Some(Reading {
            at: tokio::time::Instant::now(),
            samples,
        });
        if std::mem::take(failing) {
            tracing::info!(
                name: READ_RECOVERED_EVENT,
                "the gauge read works again"
            );
        }
    } else {
        *guard(cell) = None;
        if !*failing {
            *failing = true;
            tracing::warn!(
                name: READ_FAILED_EVENT,
                "the gauge read failed; this export leaves the gauges out"
            );
        }
    }
}

/// Reads the gauges into `cell`, logging only when the outcome changes.
async fn refresh(cell: &Cell, pool: &DatabaseConnection, keys: &TotpKeys, failing: &mut bool) {
    record(cell, failing, read(pool, keys).await);
}

/// Reads the gauges on `interval` until `stop` fires.
async fn read_loop(
    cell: Cell,
    pool: DatabaseConnection,
    keys: TotpKeys,
    interval: Duration,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut failing = false;
    loop {
        tokio::select! {
            _ = &mut stop => break,
            _ = ticker.tick() => refresh(&cell, &pool, &keys, &mut failing).await,
        }
    }
}

/// Makes `meter` report the gauges, read every `interval` by a task of the
/// current runtime.
///
/// The task reads once at start-up and then at each interval. A failed read
/// empties the cell, and a value older than two intervals is never observed, so
/// no export repeats an old value.
#[must_use]
pub fn register(
    meter: &Meter,
    pool: DatabaseConnection,
    keys: TotpKeys,
    interval: Duration,
) -> GaugeTask {
    // A zero period panics every interval timer; the settings check refuses it
    // first, and this floor keeps a direct caller alive.
    let interval = interval.max(Duration::from_millis(1));
    let cell: Cell = Arc::new(Mutex::new(None));
    install(meter, &cell, interval);
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(read_loop(Arc::clone(&cell), pool, keys, interval, stopped));
    GaugeTask {
        handle: Some(handle),
        stop: Some(stop),
    }
}

#[cfg(test)]
mod tests {
    //! The scrape's rendering and the OTLP gauges.

    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use opentelemetry::KeyValue;
    use opentelemetry::metrics::{AsyncInstrument, MeterProvider as _};
    use opentelemetry_sdk::error::OTelSdkResult;
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics};
    use opentelemetry_sdk::metrics::exporter::PushMetricExporter;
    use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider, Temporality};
    use sea_orm::{ConnectionTrait as _, TransactionTrait as _};

    use super::{
        Cell, GAUGES, GaugeDef, GaugeTask, Reading, Sample, guard, install, observe, read_loop,
        refresh, register, render_prometheus, render_seconds,
    };
    use crate::totp_key::TotpKeys;

    fn sample(index: usize, label: Option<&str>, value: f64, integer: bool) -> Sample {
        Sample {
            def: &GAUGES[index],
            label: label.map(str::to_owned),
            value,
            integer,
        }
    }

    fn empty_samples() -> Vec<Sample> {
        let mut samples = vec![
            sample(0, Some("pending"), 0.0, true),
            sample(0, Some("processed"), 0.0, true),
            sample(0, Some("failed"), 0.0, true),
            sample(1, None, 0.0, false),
            sample(2, None, 0.0, true),
        ];
        for (index, tiers) in [
            (3, "flaky"),
            (3, "suspect"),
            (3, "stable"),
            (4, "flaky"),
            (4, "suspect"),
            (4, "stable"),
        ] {
            samples.push(sample(index, Some(tiers), 0.0, true));
        }
        samples.push(sample(7, None, 0.0, true));
        samples
    }

    #[test]
    fn a_float_is_printed_with_a_decimal_point() {
        assert_eq!(render_seconds(0.0), "0.0");
        assert_eq!(render_seconds(90.0), "90.0");
        assert_eq!(render_seconds(0.125), "0.125");
        assert_eq!(render_seconds(1_700_000_000.5), "1700000000.5");
        // A value Rust's Display spells without a decimal point passes through
        // unchanged: the scrape renders whatever number it measured.
        assert_eq!(render_seconds(f64::INFINITY), "inf");
    }

    #[test]
    fn an_empty_instance_reports_zeroes_and_no_processed_timestamp() {
        let body = render_prometheus(&empty_samples());
        assert!(body.contains("flakeradar_oldest_pending_report_age_seconds 0.0"));
        assert!(body.contains("flakeradar_processor_leader 0"));
        assert!(body.contains(
            "# HELP flakeradar_processor_leader 1 when any database session holds the Report processor advisory lock."
        ));
        assert!(body.contains("flakeradar_reports{status=\"pending\"} 0"));
        assert!(body.contains("flakeradar_tests{tier=\"stable\"} 0"));
        // A zero would mean the epoch, so the sample is absent until a Report is
        // processed; its HELP and TYPE lines stay, keeping the scrape stable.
        assert!(!body.lines().any(|line| line
            .starts_with("flakeradar_last_report_processed_timestamp_seconds ")));
        assert!(body.contains("# TYPE flakeradar_last_report_processed_timestamp_seconds gauge"));
        assert!(body.contains("# TYPE flakeradar_tracker_failing gauge"));
        assert!(!body.contains("flakeradar_tracker_failing{"));
        assert!(body.ends_with('\n'));
    }

    #[test]
    fn a_busy_instance_reports_every_series_once() {
        let mut samples = vec![
            sample(0, Some("pending"), 2.0, true),
            sample(0, Some("failed"), 1.0, true),
            sample(0, Some("processed"), 0.0, true),
            sample(1, None, 90.5, false),
            sample(2, None, 1.0, true),
            sample(3, Some("flaky"), 3.0, true),
            sample(3, Some("suspect"), 0.0, true),
            sample(3, Some("stable"), 0.0, true),
            sample(4, Some("suspect"), 4.0, true),
            sample(5, Some("GitHub"), 0.0, true),
            sample(6, None, 1_700_000_000.0, false),
            sample(7, None, 0.0, true),
        ];
        // Input order does not decide the output order.
        samples.reverse();
        let body = render_prometheus(&samples);
        assert!(body.contains("flakeradar_reports{status=\"pending\"} 2"));
        assert!(body.contains("flakeradar_reports{status=\"failed\"} 1"));
        assert!(body.contains("flakeradar_reports{status=\"processed\"} 0"));
        assert!(body.contains("flakeradar_oldest_pending_report_age_seconds 90.5"));
        assert!(body.contains("flakeradar_processor_leader 1"));
        assert!(body.contains("flakeradar_tests{tier=\"flaky\"} 3"));
        assert!(body.contains("flakeradar_jobs{tier=\"suspect\"} 4"));
        assert!(body.contains("flakeradar_tracker_failing{tracker=\"GitHub\"} 0"));
        assert!(body.contains("flakeradar_last_report_processed_timestamp_seconds 1700000000.0"));
        for metric in [
            "flakeradar_reports",
            "flakeradar_oldest_pending_report_age_seconds",
            "flakeradar_processor_leader",
            "flakeradar_tests",
            "flakeradar_jobs",
            "flakeradar_tracker_failing",
            "flakeradar_last_report_processed_timestamp_seconds",
        ] {
            assert_eq!(body.matches(&format!("# TYPE {metric} gauge")).count(), 1);
        }
    }

    #[test]
    fn a_tracker_label_escapes_quotes_backslashes_and_newlines() {
        let samples = vec![sample(5, Some("a\"b\\c\nd"), 1.0, true)];
        let body = render_prometheus(&samples);
        assert!(
            body.lines()
                .any(|line| line == "flakeradar_tracker_failing{tracker=\"a\\\"b\\\\c\\nd\"} 1"),
            "{body}"
        );
    }

    #[test]
    fn an_unreadable_totp_read_leaves_out_its_whole_family() {
        let mut samples = empty_samples();
        samples.retain(|sample| sample.def.otel_name != "flakeradar.totp_unreadable_secrets");
        let body = render_prometheus(&samples);
        assert!(!body.contains("flakeradar_totp_unreadable_secrets"));
        assert!(body.contains("flakeradar_processor_leader 0"));
    }

    /// One captured OTLP gauge point.
    #[derive(Debug, Clone, PartialEq)]
    struct Point {
        name: String,
        unit: String,
        attributes: BTreeMap<String, String>,
        value: f64,
    }

    /// Captures every gauge point an export carries.
    #[derive(Debug)]
    struct Capture(Arc<Mutex<Vec<Point>>>);

    impl PushMetricExporter for Capture {
        fn export(&self, metrics: &ResourceMetrics) -> impl Future<Output = OTelSdkResult> + Send {
            let mut found = Vec::new();
            for scope in metrics.scope_metrics() {
                for metric in scope.metrics() {
                    let AggregatedMetrics::F64(data) = metric.data() else {
                        continue;
                    };
                    let MetricData::Gauge(gauge) = data else {
                        continue;
                    };
                    for dp in gauge.data_points() {
                        let attributes = dp
                            .attributes()
                            .map(|pair| {
                                (
                                    pair.key.as_str().to_owned(),
                                    pair.value.as_str().into_owned(),
                                )
                            })
                            .collect();
                        found.push(Point {
                            name: metric.name().to_owned(),
                            unit: metric.unit().to_owned(),
                            attributes,
                            value: dp.value(),
                        });
                    }
                }
            }
            *self.0.lock().unwrap_or_else(PoisonError::into_inner) = found;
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

    /// A provider whose gauge exports go to a shared capture.
    struct Harness {
        provider: SdkMeterProvider,
        captured: Arc<Mutex<Vec<Point>>>,
    }

    impl Harness {
        fn new() -> Self {
            let captured = Arc::new(Mutex::new(Vec::new()));
            let exporter = Capture(Arc::clone(&captured));
            exporter.force_flush().expect("the stub exporter flushes");
            let reader = PeriodicReader::builder(exporter)
                .with_interval(Duration::from_secs(3600))
                .build();
            let provider = SdkMeterProvider::builder().with_reader(reader).build();
            Self { provider, captured }
        }

        fn export(&self) -> Vec<Point> {
            self.captured
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
            self.provider.force_flush().expect("the provider flushes");
            self.captured
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    /// Every gauge with one distinctive value and label.
    fn all_samples() -> Vec<Sample> {
        vec![
            sample(0, Some("pending"), 2.0, true),
            sample(0, Some("processed"), 1.0, true),
            sample(0, Some("failed"), 0.0, true),
            sample(1, None, 90.5, false),
            sample(2, None, 1.0, true),
            sample(3, Some("flaky"), 3.0, true),
            sample(3, Some("suspect"), 0.0, true),
            sample(3, Some("stable"), 0.0, true),
            sample(4, Some("suspect"), 4.0, true),
            sample(4, Some("flaky"), 0.0, true),
            sample(4, Some("stable"), 0.0, true),
            sample(5, Some("GitHub"), 0.0, true),
            sample(6, None, 1_700_000_000.0, false),
            sample(7, None, 1.0, true),
        ]
    }

    /// The value and labels of every observed sample.
    type Observations = Arc<Mutex<Vec<(f64, BTreeMap<String, String>)>>>;

    /// A reader matching one observed sample.
    #[derive(Default)]
    struct Observed(Observations);

    impl Observed {
        fn take(&self) -> Vec<(f64, BTreeMap<String, String>)> {
            std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    impl AsyncInstrument<f64> for Observed {
        fn observe(&self, measurement: f64, attributes: &[KeyValue]) {
            let attributes = attributes
                .iter()
                .map(|pair| {
                    (
                        pair.key.as_str().to_owned(),
                        pair.value.as_str().into_owned(),
                    )
                })
                .collect();
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((measurement, attributes));
        }
    }

    fn reading(samples: Vec<Sample>) -> Cell {
        Arc::new(Mutex::new(Some(Reading {
            at: tokio::time::Instant::now(),
            samples,
        })))
    }

    /// A gauge whose only label is not on the allow-list.
    static UNLISTED: GaugeDef = GaugeDef {
        otel_name: "flakeradar.unlisted",
        unit: "",
        prometheus_name: "flakeradar_unlisted",
        help: "unlisted",
        label: Some("repo"),
    };

    #[test]
    fn install_exports_every_gauge_with_its_labels() {
        let harness = Harness::new();
        let meter = harness.provider.meter("test");
        let cell = reading(all_samples());
        install(&meter, &cell, Duration::from_secs(60));
        let extra = harness.provider.meter("extra");
        extra.i64_gauge("test.i64_gauge").build().record(1, &[]);
        extra.f64_counter("test.f64_counter").build().add(1.0, &[]);
        let points = harness.export();
        assert_eq!(points.len(), 14, "{points:?}");
        let find = |name: &str, label: Option<(&str, &str)>| {
            points
                .iter()
                .find(|point| {
                    point.name == name
                        && label.is_none_or(|(key, value)| {
                            point.attributes.get(key).map(String::as_str) == Some(value)
                        })
                })
                .expect("the gauge point")
        };
        let reports = find("flakeradar.reports", Some(("status", "pending")));
        assert_eq!(reports.unit, "{report}");
        assert_eq!(reports.value, 2.0);
        assert_eq!(reports.attributes.len(), 1);
        let oldest = find("flakeradar.oldest_pending_report_age", None);
        assert_eq!(oldest.unit, "s");
        assert_eq!(oldest.value, 90.5);
        assert!(oldest.attributes.is_empty());
        let leader = find("flakeradar.processor_leader", None);
        assert_eq!(leader.unit, "");
        assert_eq!(leader.value, 1.0);
        let tests = find("flakeradar.tests", Some(("tier", "flaky")));
        assert_eq!(tests.unit, "{test}");
        assert_eq!(tests.value, 3.0);
        let jobs = find("flakeradar.jobs", Some(("tier", "suspect")));
        assert_eq!(jobs.unit, "{job}");
        assert_eq!(jobs.value, 4.0);
        let tracker = find("flakeradar.tracker_failing", Some(("tracker", "GitHub")));
        assert_eq!(tracker.value, 0.0);
        let last = find("flakeradar.last_report_processed_timestamp", None);
        assert_eq!(last.unit, "s");
        assert_eq!(last.value, 1_700_000_000.0);
        let totp = find("flakeradar.totp_unreadable_secrets", None);
        assert_eq!(totp.unit, "{user}");
        assert_eq!(totp.value, 1.0);

        *guard(&cell) = None;
        assert!(
            harness.export().is_empty(),
            "an empty cell exports no gauge"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stale_or_unlisted_value_is_never_observed() {
        let interval = Duration::from_secs(10);
        let cell = reading(vec![
            sample(0, Some("pending"), 2.0, true),
            sample(2, None, 1.0, true),
        ]);
        let observer = Observed::default();
        observe(&GAUGES[0], &cell, interval, &observer);
        observe(&GAUGES[2], &cell, interval, &observer);
        let seen = observer.take();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0, 2.0);
        assert_eq!(seen[0].1["status"], "pending");
        assert_eq!(seen[1].0, 1.0);
        assert!(seen[1].1.is_empty());

        tokio::time::advance(interval * 2).await;
        observe(&GAUGES[2], &cell, interval, &observer);
        assert_eq!(observer.take().len(), 1, "two intervals is still fresh");
        tokio::time::advance(Duration::from_millis(1)).await;
        observe(&GAUGES[2], &cell, interval, &observer);
        assert!(
            observer.take().is_empty(),
            "older than two intervals is stale"
        );

        *guard(&cell) = None;
        observe(&GAUGES[2], &cell, interval, &observer);
        assert!(observer.take().is_empty(), "an empty cell observes nothing");

        // A label the allow-list does not name for the instrument is dropped.
        let cell = reading(vec![Sample {
            def: &UNLISTED,
            label: Some("acme/secret".to_owned()),
            value: 1.0,
            integer: true,
        }]);
        observe(&UNLISTED, &cell, interval, &observer);
        let seen = observer.take();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].1.is_empty());
    }

    #[tokio::test]
    async fn the_read_loop_fills_the_cell_and_a_failed_read_empties_it() {
        let db = flakeradar_test_support::TestDb::new()
            .await
            .expect("a test database");
        let cell: Cell = Arc::new(Mutex::new(None));
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(read_loop(
            Arc::clone(&cell),
            db.connection().clone(),
            TotpKeys::default(),
            Duration::from_secs(3600),
            stopped,
        ));
        flakeradar_test_support::wait_until("the gauge task reads the database", || async {
            guard(&cell).is_some()
        })
        .await;
        let samples = guard(&cell).as_ref().expect("the reading").samples.clone();
        assert!(samples.iter().any(|sample| sample.def == &GAUGES[7]));
        let _ = stop.send(());
        task.await.expect("the task stops at the signal");

        db.connection()
            .clone()
            .close()
            .await
            .expect("the pool closes");
        let mut failing = false;
        refresh(&cell, db.connection(), &TotpKeys::default(), &mut failing).await;
        assert!(guard(&cell).is_none(), "a failed read leaves no old values");
        assert!(failing, "the failed read is remembered");
    }

    #[tokio::test]
    async fn a_failed_read_warns_once_and_the_recovery_logs_once_without_error_text() {
        let db = flakeradar_test_support::TestDb::new()
            .await
            .expect("a test database");
        let cell: Cell = Arc::new(Mutex::new(None));
        let keys = TotpKeys::default();
        let ((), log) = flakeradar_test_support::CapturedLog::during_call(async {
            let mut failing = false;
            refresh(&cell, db.connection(), &keys, &mut failing).await;
            db.connection()
                .execute_unprepared("ALTER TABLE reports RENAME TO reports_away")
                .await
                .expect("the table is hidden");
            refresh(&cell, db.connection(), &keys, &mut failing).await;
            refresh(&cell, db.connection(), &keys, &mut failing).await;
            assert!(guard(&cell).is_none());
            db.connection()
                .execute_unprepared("ALTER TABLE reports_away RENAME TO reports")
                .await
                .expect("the table is restored");
            refresh(&cell, db.connection(), &keys, &mut failing).await;
            refresh(&cell, db.connection(), &keys, &mut failing).await;
            assert!(guard(&cell).is_some());
        })
        .await;
        let failed: Vec<_> = log
            .lines()
            .filter(|line| line.contains("the gauge read failed"))
            .collect();
        assert_eq!(failed.len(), 1, "{log}");
        assert!(!failed[0].contains("does not exist"), "{}", failed[0]);
        assert!(!failed[0].contains("reports_away"), "{}", failed[0]);
        assert_eq!(
            log.lines()
                .filter(|line| line.contains("the gauge read works again"))
                .count(),
            1,
            "{log}"
        );
    }

    #[tokio::test]
    async fn stop_aborts_a_read_that_hangs() {
        let db = flakeradar_test_support::TestDb::new()
            .await
            .expect("a test database");
        let pool = db.connection().clone();
        let lock = pool.begin().await.expect("a transaction");
        lock.execute_unprepared("LOCK TABLE user_totp IN ACCESS EXCLUSIVE MODE")
            .await
            .expect("the lock");
        let harness = Harness::new();
        let meter = harness.provider.meter("test");
        let mut task = register(
            &meter,
            pool.clone(),
            TotpKeys::default(),
            Duration::from_secs(3600),
        );
        let db_ref = &db;
        flakeradar_test_support::wait_until("the gauge read waits on the lock", || async move {
            let row = db_ref
                .connection()
                .query_one_raw(sea_orm::Statement::from_string(
                    sea_orm::DbBackend::Postgres,
                    "SELECT count(*) AS total FROM pg_stat_activity \
                     WHERE datname = current_database() AND wait_event_type = 'Lock'"
                        .to_owned(),
                ))
                .await
                .expect("the wait query runs")
                .expect("one row");
            let waiting: i64 = row.try_get("", "total").expect("a total");
            waiting > 0
        })
        .await;

        flakeradar_test_support::within(
            "the gauge stop",
            Duration::from_secs(5),
            task.stop(Duration::from_millis(100)),
        )
        .await;
        assert!(!task.is_running());
        lock.rollback().await.expect("unlocked");
        flakeradar_test_support::within(
            "the pool close after the stopped task",
            Duration::from_secs(5),
            pool.close(),
        )
        .await
        .expect("the pool closes");
    }

    #[tokio::test]
    async fn a_failed_totp_read_omits_only_that_gauge() {
        let db = flakeradar_test_support::TestDb::new()
            .await
            .expect("a test database");
        db.connection()
            .execute_raw(sea_orm::Statement::from_string(
                sea_orm::DbBackend::Postgres,
                "DROP TABLE user_totp".to_owned(),
            ))
            .await
            .expect("the 2FA table is dropped");
        let samples = super::read(db.connection(), &TotpKeys::default())
            .await
            .expect("the other gauges still read");
        assert!(!samples.iter().any(|sample| sample.def == &GAUGES[7]));
        assert!(samples.iter().any(|sample| sample.def == &GAUGES[0]));
    }

    #[tokio::test]
    async fn a_registered_task_is_stopped_and_a_default_task_stops_cleanly() {
        let mut empty = GaugeTask::default();
        empty.stop(Duration::from_millis(10)).await;
        assert!(!empty.is_running());

        let db = flakeradar_test_support::TestDb::new()
            .await
            .expect("a test database");
        let harness = Harness::new();
        let meter = harness.provider.meter("test");
        let mut task = register(
            &meter,
            db.connection().clone(),
            TotpKeys::default(),
            Duration::ZERO,
        );
        assert!(task.is_running());
        task.stop(Duration::from_secs(1)).await;
        assert!(!task.is_running());
    }
}

#[cfg(test)]
mod tests {
    use super::GaugeTask;

    #[tokio::test]
    async fn dropping_the_value_stops_its_task() {
        let task = tokio::spawn(std::future::pending::<()>());
        drop(GaugeTask(Some(task.abort_handle())));
        let ended = task.await.expect_err("the task was stopped");
        assert!(ended.is_cancelled());
        // One that holds no task has nothing to stop.
        drop(GaugeTask::default());
    }
}
