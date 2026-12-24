//! Operational reads: the readiness probe and the Prometheus scrape (ADR 0002).
//!
//! Both answer from the database alone, so every process returns the same
//! result. The two health probes are open; the scrape needs a Caller whose Scope
//! covers every Repo (ADR 0015). A database that does not answer is reported
//! rather than raised: the probe exists to say so.

// Rust guideline compliant 2026-07-21

use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use flakeradar_core::dto::ReadinessOut;
use flakeradar_db::{DbError, WORKER_LOCK_KEY, queue_facts, reachable};
use serde::Serialize;
use utoipa::ToSchema;

use crate::app::AppState;
use crate::caller::Auth;
use crate::error::ApiResult;
use crate::telemetry::gauges;
use flakeradar_db::audit;

/// The media type of the Prometheus text exposition format, version 0.0.4.
pub const PROMETHEUS_MEDIA_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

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
    match gauges::read(state.pool(), &state.settings().totp_keys).await {
        Ok(samples) => {
            audit::record_read(
                state.pool(),
                &auth.caller,
                None,
                "read.metrics",
                state.clock().now(),
            )
            .await;
            let body = gauges::render_prometheus(&samples);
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
