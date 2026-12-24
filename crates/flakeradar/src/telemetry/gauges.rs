//! The operational gauges, defined once for `/metrics` and for OTLP.

// Rust guideline compliant 2026-07-21

use std::time::Duration;

use opentelemetry::metrics::Meter;
use sea_orm::DatabaseConnection;
use tokio::task::AbortHandle;

use flakeradar_db::DbError;

use crate::totp_key::TotpKeys;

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

/// Reads every gauge from the database. It reads nothing yet.
///
/// # Errors
///
/// Returns [`DbError`] when a query fails.
#[expect(
    clippy::unused_async,
    reason = "nothing is read yet; the shared gauges of #433 query the database"
)]
pub async fn read(_pool: &DatabaseConnection, _keys: &TotpKeys) -> Result<Vec<Sample>, DbError> {
    Ok(Vec::new())
}

/// `samples` in the Prometheus text format. It renders nothing yet.
#[must_use]
pub fn render_prometheus(_samples: &[Sample]) -> String {
    String::new()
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
