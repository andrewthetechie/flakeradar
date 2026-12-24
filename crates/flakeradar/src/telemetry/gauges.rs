//! The operational gauges, defined once for `/metrics` and for OTLP.

// Rust guideline compliant 2026-07-21

use std::time::Duration;

use opentelemetry::metrics::Meter;
use sea_orm::DatabaseConnection;
use tokio::task::AbortHandle;

use flakeradar_core::model::ReportStatus;
use flakeradar_db::trackers::tracker_health;
use flakeradar_db::{
    DbError, WORKER_LOCK_KEY, job_tier_counts, last_processed_at, queue_facts,
    report_status_counts, test_tier_counts,
};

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
        help: "1 when a process holds the Report processor advisory lock.",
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
pub struct GaugeTask(Option<AbortHandle>);

impl Drop for GaugeTask {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}

/// Makes `meter` report the gauges, read every `interval` by a task of the
/// current runtime. It registers nothing yet.
#[must_use]
pub fn register(
    _meter: &Meter,
    _pool: DatabaseConnection,
    _keys: TotpKeys,
    _interval: Duration,
) -> GaugeTask {
    GaugeTask::default()
}

#[cfg(test)]
mod tests {
    //! The scrape's rendering needs no database.

    use super::{GAUGES, Sample, render_prometheus, render_seconds};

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
}
