//! The Issue link routes: link and unlink an issue on a Test or a Job.
//!
//! Both write routes are token-protected. The rules and the response shape live
//! in `flakeradar_db::issue_links`, so the MCP tools answer with the same text,
//! and the route only maps a refusal to its status.

// Rust guideline compliant 2026-07-21

use crate::trackers::links::{LinkInput, LinkServiceError};
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::put;
use flakeradar_core::dto::lax_bool;
use flakeradar_core::{dto::IssueLinkIn, dto::JobOut, dto::TestOut, model::EntityKind};
use flakeradar_db::audit::Target;
use flakeradar_db::issue_links::{self, IssueLinkError, LinkError, LinkedOut};

use serde::Deserialize;

use crate::app::AppState;
use crate::caller::Auth;
use crate::error::{ApiResult, RouteResult};
use crate::extract::{ApiJson, ApiPath, ApiQuery, Validate};
use crate::routes::{JobPath, TestPath};
use crate::telemetry::spans;

/// The two Issue link routes of a Test or a Job.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/tests/{test_id}/issue",
            put(link_test).delete(unlink_test),
        )
        .route("/api/jobs/{job_id}/issue", put(link_job).delete(unlink_job))
}

/// The query parameter the link routes take.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct LinkQuery {
    /// Whether to replace a different issue the entity already links.
    #[serde(default, deserialize_with = "lax_bool::optional")]
    replace: Option<bool>,
}

impl Validate for LinkQuery {
    fn validate(&self) -> ApiResult<()> {
        Ok(())
    }
}

/// Links an issue to a Test.
///
/// # Errors
///
/// Answers 401 without the token, 404 for an unknown Test, 409 when another
/// issue is linked, 422 when a link rule fails, and 500 when a query fails.
#[utoipa::path(
    put,
    path = "/api/tests/{test_id}/issue",
    tag = "issues",
    params(
        ("x-api-key" = Option<String>, Header, description = "An API token secret"),
        ("test_id" = i64, Path, description = "The Test's id"),
        ("replace" = Option<bool>, Query, description = "Replace a different linked issue")
    ),
    request_body = IssueLinkIn,
    responses(
        (status = 200, body = TestOut),
        (status = 404, description = "Test not found"),
        (status = 409, description = "Test already links another issue"),
        (status = 422, description = "The number or url breaks a link rule")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn link_test(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<TestPath>,
    ApiQuery(query): ApiQuery<LinkQuery>,
    ApiJson(body): ApiJson<IssueLinkIn>,
) -> RouteResult<Json<LinkedOut>> {
    write_link(
        &state,
        &auth,
        EntityKind::Test,
        path.test_id,
        &body,
        query.replace,
    )
    .await
}

/// The two link routes' one write: the kind and the id name the row, and the answer
/// is that row as the read serves it.
///
/// The route owns only the status mapping and the documented path; which columns a
/// link writes, and what a refusal costs, are `issue_links`' — the same reason the
/// MCP tools answer with this file's text.
async fn write_link(
    state: &AppState,
    auth: &Auth,
    kind: EntityKind,
    id: i64,
    body: &IssueLinkIn,
    replace: Option<bool>,
) -> RouteResult<Json<LinkedOut>> {
    let target = format!("{}:{id}", kind.as_str());
    auth.require_write_level_for(state, "issue.link", None, Some(&target))
        .await?;
    let input = LinkInput {
        number: (body.number > 0 || (body.key.is_none() && body.url.is_none()))
            .then_some(body.number),
        key: body.key.as_deref(),
        url: body.url.as_deref(),
    };
    let out = match crate::trackers::links::link_issue(
        state.pool(),
        state.settings(),
        state.http(),
        &auth.caller.scope,
        &auth.caller,
        auth.client_ip.as_deref(),
        kind,
        id,
        input,
        replace.unwrap_or(false),
        &state.reads(),
    )
    .await
    {
        Ok(out) => out,
        Err(LinkServiceError::Link(LinkError::Refused(IssueLinkError::NotFound(detail)))) => {
            crate::refusals::deny_miss_on(
                state,
                &auth.caller,
                auth.client_ip.as_deref(),
                "issue.link",
                Target::from(kind),
                id,
            );
            return Err(crate::error::RouteError::NotFound(detail));
        }
        Err(LinkServiceError::Link(error)) => return Err(error.into()),
        Err(LinkServiceError::Unavailable(detail)) => {
            return Err(
                crate::error::ApiError::new(StatusCode::SERVICE_UNAVAILABLE, detail).into(),
            );
        }
    };
    name_linked(&out);
    Ok(Json(out))
}

/// Removes a Test's Issue link.
///
/// # Errors
///
/// Answers 401 without the token, 404 for an unknown Test, and 500 when a query
/// fails.
#[utoipa::path(
    delete,
    path = "/api/tests/{test_id}/issue",
    tag = "issues",
    params((
        "x-api-key" = Option<String>, Header, description = "An API token secret"
    ), ("test_id" = i64, Path, description = "The Test's id")),
    responses(
        (status = 200, body = TestOut),
        (status = 404, description = "Test not found")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn unlink_test(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<TestPath>,
) -> RouteResult<Json<LinkedOut>> {
    clear_link(&state, &auth, EntityKind::Test, path.test_id).await
}

/// Names the Repo of the row a link was written on.
fn name_linked(row: &LinkedOut) {
    match row {
        LinkedOut::Test(test) => spans::name_repo(&test.repo, Some(&test.project)),
        LinkedOut::Job(job) => spans::name_repo(&job.repo, None),
    }
}

/// The two unlink routes' one write, for the same reason [`write_link`] is one.
async fn clear_link(
    state: &AppState,
    auth: &Auth,
    kind: EntityKind,
    id: i64,
) -> RouteResult<Json<LinkedOut>> {
    let target = format!("{}:{id}", kind.as_str());
    auth.require_write_level_for(state, "issue.unlink", None, Some(&target))
        .await?;
    let out = match issue_links::unlink_issue(
        state.pool(),
        &auth.caller.scope,
        &auth.caller,
        auth.client_ip.as_deref(),
        kind,
        id,
        &state.reads(),
    )
    .await
    {
        Ok(out) => out,
        Err(LinkError::Refused(IssueLinkError::NotFound(detail))) => {
            crate::refusals::deny_miss_on(
                state,
                &auth.caller,
                auth.client_ip.as_deref(),
                "issue.unlink",
                Target::from(kind),
                id,
            );
            return Err(crate::error::RouteError::NotFound(detail));
        }
        Err(error) => return Err(error.into()),
    };
    name_linked(&out);
    Ok(Json(out))
}

/// Links an issue to a Job.
///
/// # Errors
///
/// Answers 401 without the token, 404 for an unknown Job, 409 when another
/// issue is linked, 422 when a link rule fails, and 500 when a query fails.
#[utoipa::path(
    put,
    path = "/api/jobs/{job_id}/issue",
    tag = "issues",
    params(
        ("x-api-key" = Option<String>, Header, description = "An API token secret"),
        ("job_id" = i64, Path, description = "The Job's id"),
        ("replace" = Option<bool>, Query, description = "Replace a different linked issue")
    ),
    request_body = IssueLinkIn,
    responses(
        (status = 200, body = JobOut),
        (status = 404, description = "Job not found"),
        (status = 409, description = "Job already links another issue"),
        (status = 422, description = "The number or url breaks a link rule")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn link_job(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<JobPath>,
    ApiQuery(query): ApiQuery<LinkQuery>,
    ApiJson(body): ApiJson<IssueLinkIn>,
) -> RouteResult<Json<LinkedOut>> {
    write_link(
        &state,
        &auth,
        EntityKind::Job,
        path.job_id,
        &body,
        query.replace,
    )
    .await
}

/// Removes a Job's Issue link.
///
/// # Errors
///
/// Answers 401 without the token, 404 for an unknown Job, and 500 when a query
/// fails.
#[utoipa::path(
    delete,
    path = "/api/jobs/{job_id}/issue",
    tag = "issues",
    params((
        "x-api-key" = Option<String>, Header, description = "An API token secret"
    ), ("job_id" = i64, Path, description = "The Job's id")),
    responses(
        (status = 200, body = JobOut),
        (status = 404, description = "Job not found")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn unlink_job(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<JobPath>,
) -> RouteResult<Json<LinkedOut>> {
    clear_link(&state, &auth, EntityKind::Job, path.job_id).await
}
