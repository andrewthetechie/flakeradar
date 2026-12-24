//! Operational reads: the readiness probe and the Prometheus scrape (ADR 0002).
//!
//! Both answer from the database alone, so every process returns the same
//! result. The two health probes are open; the scrape needs a Caller whose Scope
//! covers every Repo (ADR 0015). A database that does not answer is reported
//! rather than raised: the probe exists to say so.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;
use std::fmt::Write as _;

use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use flakeradar_core::{dto::ReadinessOut, model::ReportStatus};
use flakeradar_db::trackers::{TrackerHealth, tracker_health};
use flakeradar_db::{
    DbError, QueueFacts, WORKER_LOCK_KEY, job_tier_counts, last_processed_at, queue_facts,
    reachable, report_status_counts, test_tier_counts,
};
use sea_orm::DatabaseConnection;
use serde::Serialize;
use utoipa::ToSchema;

use crate::app::AppState;
use crate::caller::Auth;
use crate::error::ApiResult;
use flakeradar_db::audit;

/// The media type of the Prometheus text exposition format, version 0.0.4.
pub const PROMETHEUS_MEDIA_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// The tiers the scrape reports, in the order it lists them.
const TIER_ORDER: [&str; 3] = ["flaky", "suspect", "stable"];

// Long HELP lines, kept as named constants so the render below stays readable.
const OLDEST_PENDING_HELP: &str = "# HELP flakeradar_oldest_pending_report_age_seconds Age in seconds of the oldest pending Report; 0 when the queue is empty.";
const LAST_PROCESSED_HELP: &str = "# HELP flakeradar_last_report_processed_timestamp_seconds Unix time of the most recently processed Report still retained; absent until the first Report is processed, and it can move backwards or disappear again once retention deletes processed Reports (REPORT_RETENTION_DAYS).";

/// The HELP and TYPE lines of the unreadable 2FA secret gauge.
const UNREADABLE_HEADER: &str = "# HELP flakeradar_totp_unreadable_secrets Users with 2FA on whose secret no configured key opens.\n# TYPE flakeradar_totp_unreadable_secrets gauge\n";

/// The HELP line of the failing-Tracker gauge.
const TRACKER_FAILING_HELP: &str =
    "# HELP flakeradar_tracker_failing 1 when an enabled Tracker is failing, 0 when it is healthy.";

/// The answer `GET /api/health` gives.
#[derive(Debug, Serialize, ToSchema)]
pub struct HealthOut {
    /// Always `ok`: reaching this answer is what the check is about.
    pub status: String,
}

/// Answers that the process is up.
#[utoipa::path(
    get,
    path = "/api/health",
    tag = "ops",
    responses((status = 200, body = HealthOut))
,
    security(())
)]
pub async fn health() -> Json<HealthOut> {
    Json(HealthOut {
        status: "ok".to_owned(),
    })
}

/// Answers whether the database is reachable and what the Report queue holds.
///
/// A missing processor leader is body information only: during a redeploy the
/// lock moves between processes, and the replacement must not be kept unready.
///
/// # Errors
///
/// Returns the plain-text 500 when the database answered the connectivity check
/// but the queue query then failed. A database that does not answer at all is a
/// 503 body rather than an error, because the probe exists to report exactly
/// that.
#[utoipa::path(
    get,
    path = "/api/health/ready",
    tag = "ops",
    responses((status = 200, body = ReadinessOut), (status = 503, description = "The database does not answer"))
,
    security(())
)]
pub async fn ready(State(state): State<AppState>) -> ApiResult<Response> {
    let pool = state.pool();
    // Nothing else is knowable without a database.
    if !reachable(pool).await {
        return Ok(unavailable());
    }
    let facts = match queue_facts(pool, WORKER_LOCK_KEY).await {
        Ok(facts) => facts,
        Err(error) => return Ok(database_failure(&error)),
    };
    Ok(Json(ReadinessOut {
        database: true,
        processor_leader: facts.leader,
        pending_reports: facts.pending,
        oldest_pending_age_seconds: facts.oldest,
    })
    .into_response())
}

/// The Prometheus scrape.
///
/// A failed query answers 503 with an empty body, like the readiness probe: a
/// scrape during a database outage must fail rather than report zeros that look
/// like a healthy, idle instance.
#[utoipa::path(
    get,
    path = "/metrics",
    tag = "ops",
    responses((status = 200, body = String, content_type = "text/plain"), (status = 503, description = "The database does not answer"))
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn metrics(State(state): State<AppState>, auth: Auth) -> Response {
    // Every AccessLevel includes reading; the all-Repos Scope is the extra rule.
    if let Err(error) = auth.require_all_repos_for(&state, "read.metrics").await {
        return error.into_response();
    }
    match collect(state.pool()).await {
        Ok(snapshot) => {
            audit::record_read(
                state.pool(),
                &auth.caller,
                None,
                "read.metrics",
                state.clock().now(),
            )
            .await;
            let mut body = render(&snapshot);
            if let Ok(unreadable) =
                crate::totp::unreadable(state.pool(), &state.settings().totp_keys).await
            {
                body.push_str(UNREADABLE_HEADER);
                let _ = writeln!(body, "flakeradar_totp_unreadable_secrets {unreadable}");
            }
            ([(header::CONTENT_TYPE, PROMETHEUS_MEDIA_TYPE)], body).into_response()
        }
        Err(error) => {
            // The empty body keeps a scrape failing rather than reporting zeros, and
            // the error is the only thing that says why the scrape failed.
            tracing::warn!(
                name: "http.metrics.failed",
                error = %error,
                "the metrics scrape failed; answering 503",
            );
            (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::CONTENT_TYPE, PROMETHEUS_MEDIA_TYPE)],
                String::new(),
            )
                .into_response()
        }
    }
}

/// The 503 a probe answers when the database does not.
fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({"database": false})),
    )
        .into_response()
}

/// Every number one scrape reports.
#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    facts: QueueFacts,
    statuses: BTreeMap<String, i64>,
    tests: BTreeMap<String, i64>,
    jobs: BTreeMap<String, i64>,
    last_processed: Option<f64>,
    trackers: Vec<TrackerHealth>,
}

/// Reads every number one scrape reports.
async fn collect(pool: &DatabaseConnection) -> Result<Snapshot, DbError> {
    Ok(Snapshot {
        facts: queue_facts(pool, WORKER_LOCK_KEY).await?,
        statuses: report_status_counts(pool).await?,
        tests: test_tier_counts(pool).await?,
        jobs: job_tier_counts(pool).await?,
        last_processed: last_processed_at(pool).await?,
        trackers: tracker_health(pool).await?,
    })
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

/// Renders one scrape.
fn render(snapshot: &Snapshot) -> String {
    let mut lines = vec![
        "# HELP flakeradar_reports Reports by current status.".to_owned(),
        "# TYPE flakeradar_reports gauge".to_owned(),
    ];
    for status in ReportStatus::ALL.map(ReportStatus::as_str) {
        let count = snapshot.statuses.get(status).copied().unwrap_or_default();
        lines.push(format!("flakeradar_reports{{status=\"{status}\"}} {count}"));
    }
    lines.extend([
        OLDEST_PENDING_HELP.to_owned(),
        "# TYPE flakeradar_oldest_pending_report_age_seconds gauge".to_owned(),
        format!(
            "flakeradar_oldest_pending_report_age_seconds {}",
            render_seconds(snapshot.facts.oldest)
        ),
        "# HELP flakeradar_processor_leader 1 when any database session holds the Report processor advisory lock."
            .to_owned(),
        "# TYPE flakeradar_processor_leader gauge".to_owned(),
        format!(
            "flakeradar_processor_leader {}",
            u8::from(snapshot.facts.leader)
        ),
    ]);
    for (metric, counts, help) in [
        (
            "flakeradar_tests",
            &snapshot.tests,
            "Tests by tier (flaky, suspect, stable).",
        ),
        (
            "flakeradar_jobs",
            &snapshot.jobs,
            "Jobs by tier (flaky, suspect, stable).",
        ),
    ] {
        lines.push(format!("# HELP {metric} {help}"));
        lines.push(format!("# TYPE {metric} gauge"));
        for tier in TIER_ORDER {
            let count = counts.get(tier).copied().unwrap_or_default();
            lines.push(format!("{metric}{{tier=\"{tier}\"}} {count}"));
        }
    }
    lines.push(TRACKER_FAILING_HELP.to_owned());
    lines.push("# TYPE flakeradar_tracker_failing gauge".to_owned());
    for tracker in snapshot.trackers.iter().filter(|tracker| tracker.enabled) {
        lines.push(format!(
            "flakeradar_tracker_failing{{tracker=\"{}\"}} {}",
            escape_label(&tracker.name),
            u8::from(tracker.failing)
        ));
    }
    lines.push(LAST_PROCESSED_HELP.to_owned());
    lines.push("# TYPE flakeradar_last_report_processed_timestamp_seconds gauge".to_owned());
    if let Some(value) = snapshot.last_processed {
        lines.push(format!(
            "flakeradar_last_report_processed_timestamp_seconds {}",
            render_seconds(value)
        ));
    }
    let mut body = lines.join("\n");
    body.push('\n');
    body
}

/// Renders a float with a decimal point, which is the form Prometheus reads.
///
/// A sample line prints `0.0` for an empty queue, where Rust's own `Display` would
/// print `0`. Every value here is a number of seconds, so none is large enough to
/// print in exponent notation.
fn render_seconds(value: f64) -> String {
    let text = format!("{value}");
    if value.is_finite() && !text.contains('.') {
        return format!("{text}.0");
    }
    text
}

/// The 500 a readiness probe answers when its queue query fails.
///
/// The probe's query runs outside the route's error handling, so a failure is the
/// plain-text 500 the probe has always answered rather than the `{"detail": ...}`
/// document every other failure carries. The scrape answers 503, because its whole
/// query block is handled.
fn database_failure(error: &DbError) -> Response {
    tracing::error!(
        name: "http.readiness.failed",
        error = %error,
        "readiness query failed",
    );
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "Internal Server Error",
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    //! The scrape's rendering needs no database.

    use super::{QueueFacts, Snapshot, render, render_seconds};
    use flakeradar_db::trackers::TrackerHealth;
    use std::collections::BTreeMap;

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
        let snapshot = Snapshot {
            facts: QueueFacts {
                leader: false,
                pending: 0,
                oldest: 0.0,
            },
            statuses: BTreeMap::new(),
            tests: BTreeMap::new(),
            jobs: BTreeMap::new(),
            last_processed: None,
            trackers: Vec::new(),
        };
        let body = render(&snapshot);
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
        let snapshot = Snapshot {
            facts: QueueFacts {
                leader: true,
                pending: 2,
                oldest: 90.5,
            },
            statuses: BTreeMap::from([("pending".to_owned(), 2), ("failed".to_owned(), 1)]),
            tests: BTreeMap::from([("flaky".to_owned(), 3)]),
            jobs: BTreeMap::from([("suspect".to_owned(), 4)]),
            last_processed: Some(1_700_000_000.0),
            trackers: vec![TrackerHealth {
                name: "GitHub".to_owned(),
                enabled: true,
                failing: false,
            }],
        };
        let body = render(&snapshot);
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
    fn a_tracker_label_escapes_quotes_backslashes_and_newlines_and_skips_disabled_trackers() {
        let snapshot = Snapshot {
            facts: QueueFacts {
                leader: false,
                pending: 0,
                oldest: 0.0,
            },
            statuses: BTreeMap::new(),
            tests: BTreeMap::new(),
            jobs: BTreeMap::new(),
            last_processed: None,
            trackers: vec![
                TrackerHealth {
                    name: "a\"b\\c\nd".to_owned(),
                    enabled: true,
                    failing: true,
                },
                TrackerHealth {
                    name: "Disabled".to_owned(),
                    enabled: false,
                    failing: true,
                },
            ],
        };
        let body = render(&snapshot);
        assert!(
            body.lines()
                .any(|line| line == "flakeradar_tracker_failing{tracker=\"a\\\"b\\\\c\\nd\"} 1"),
            "{body}"
        );
        assert!(!body.contains("Disabled"));
    }
}
