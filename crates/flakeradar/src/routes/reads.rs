//! The dashboard read APIs: Repos, the two leaderboards, summaries, detail and
//! quarantine, plus the CI run failure listing.
//!
//! Every handler validates its query the way this API answers a bad one, calls
//! one function in `flakeradar_db::reads`, and serializes the DTO from
//! `flakeradar-core`. The 422 shapes are part of the wire.

// Rust guideline compliant 2026-07-21

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use flakeradar_core::{
    classify::FailureCategory, dto::AcknowledgeIn, dto::CiRunFailuresOut, dto::FinishIssues,
    dto::HistoryOut, dto::Issues, dto::JobHistoryOut, dto::JobOut, dto::JobPage,
    dto::JobSummaryOut, dto::NAME_MAX, dto::PATH_MAX, dto::PIPELINE_MAX, dto::PROJECT_MAX,
    dto::QuarantineIn, dto::QuarantineItem, dto::RepoOut, dto::SummaryOut, dto::TestOut,
    dto::TestPage, dto::ValidationIssue, identity::DEFAULT_PROJECT, identity::normalize_repo, lax,
    model::EntityKind, types::CiRunId,
};
use flakeradar_db::{
    decision::{self, DecisionOut},
    quarantine,
    reads::DEFAULT_EXECUTIONS_LIMIT,
    reads::EntityFilters,
    reads::FAILURES_LIMIT,
    reads::JobListFilters,
    reads::ListOptions,
    reads::Listing,
    reads::ListingItems,
    reads::ListingPage,
    reads::ReadSettings,
    reads::Scope,
    reads::SortKey,
    reads::TestListFilters,
    reads::ci_run_failures,
    reads::get_job,
    reads::get_test,
    reads::job_summary,
    reads::list,
    reads::list_repos,
    reads::summary,
};
use serde::Deserialize;
use serde_json::Value as JsonValue;

use crate::app::AppState;
use crate::args;
use crate::caller::Auth;
use crate::error::{ApiError, ApiResult, RouteError, RouteResult};
use crate::extract::{ApiJson, ApiPath, ApiQuery, Validate, query_loc};
use crate::routes::{JobPath, TestPath};
use crate::telemetry::spans;
use flakeradar_db::audit;

/// The dashboard's read routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/repos", get(repos))
        .route("/api/tests", get(tests))
        .route("/api/summary", get(test_summary))
        .route("/api/tests/{test_id}/history", get(test_history))
        .route("/api/tests/{test_id}/quarantine", post(quarantine_test))
        .route("/api/tests/{test_id}/acknowledge", post(acknowledge_test))
        .route("/api/quarantine", get(quarantine))
        // Declared before /api/jobs/{job_id}/... so "summary" is not read as an id.
        .route("/api/jobs/summary", get(jobs_summary))
        .route("/api/jobs", get(jobs))
        .route("/api/jobs/{job_id}/history", get(job_history))
        .route("/api/jobs/{job_id}/acknowledge", post(acknowledge_job))
        .route("/api/ci-runs/{ci_run_id}/failures", get(ci_run))
}

/// The read settings the configuration holds.
fn read_settings(state: &AppState) -> ReadSettings {
    state.reads()
}

/// A 422 message the route writes itself.
fn detail_error(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message)
}

/// The longest search term a leaderboard filter accepts, in code points.
///
/// `q` is matched as a substring of a name, a classname or a file, and 200 keeps
/// the pattern short enough for the index to help while admitting a full
/// `file::test` path. The bound is published on both leaderboards, which share
/// the filter.
const QUERY_MAX: usize = 200;

/// Records a string with a NUL in it, and one longer than its limit.
///
/// The length counts characters rather than bytes. A NUL is refused because a
/// PostgreSQL `text` column cannot store one, and a NUL that reached the column
/// answered 500 and logged at error level on an unauthenticated route.
fn check_max(value: Option<&String>, max: usize, field: &str, issues: &mut Vec<ValidationIssue>) {
    let Some(value) = value else {
        return;
    };
    lax::refuse_nul(value, query_loc(field), issues);
    if value.chars().count() > max {
        issues.push(ValidationIssue::string_too_long(
            query_loc(field),
            JsonValue::from(value.clone()),
            max,
        ));
    }
}

/// Records a number below its minimum.
fn check_ge(value: Option<i64>, min: i64, field: &str, issues: &mut Vec<ValidationIssue>) {
    if let Some(value) = value
        && value < min
    {
        issues.push(ValidationIssue::greater_than_equal(
            query_loc(field),
            JsonValue::from(value),
            min,
        ));
    }
}

/// The 422 issue a rulebook range refusal becomes, on the low side or the high.
pub(crate) fn refusal_issue(refusal: &args::RangeRefusal) -> ValidationIssue {
    let loc = query_loc(refusal.field);
    let input = JsonValue::from(refusal.value);
    if refusal.value < refusal.min {
        ValidationIssue::greater_than_equal(loc, input, refusal.min)
    } else {
        ValidationIssue::less_than_equal(loc, input, refusal.max)
    }
}

/// The 422 issue a rulebook name refusal becomes, listing its options.
pub(crate) fn name_refusal_issue(refusal: &args::NameRefusal) -> ValidationIssue {
    ValidationIssue::literal_error(
        query_loc(refusal.field),
        JsonValue::from(refusal.value.clone()),
        &expected_options(&refusal.options),
    )
}

/// A set of accepted spellings, as the 422 spells them: `'x', 'y' or 'z'`.
fn expected_options(options: &[&'static str]) -> String {
    let names: Vec<String> = options.iter().map(|option| format!("'{option}'")).collect();
    names
        .split_last()
        .map_or_default(|(last, rest)| format!("{} or {last}", rest.join(", ")))
}

/// Records a rulebook range refusal, if the rule answered with one.
fn record_range(result: Result<(), args::RangeRefusal>, issues: &mut Vec<ValidationIssue>) {
    if let Err(refusal) = result {
        issues.push(refusal_issue(&refusal));
    }
}

/// Records a rulebook name refusal, if the rule answered with one.
fn record_name<T>(result: Result<T, args::NameRefusal>, issues: &mut Vec<ValidationIssue>) {
    if let Err(refusal) = result {
        issues.push(name_refusal_issue(&refusal));
    }
}

/// The paging range both leaderboards share.
fn validate_paging(page: Option<i64>, page_size: Option<i64>, issues: &mut Vec<ValidationIssue>) {
    if let Some(page) = page {
        record_range(args::page(page), issues);
    }
    if let Some(page_size) = page_size {
        record_range(args::page_size(page_size), issues);
    }
}

/// The options the query names, spelling no default: the engine applies those.
fn list_options(
    include_stable: Option<bool>,
    sort: Option<&str>,
    page: Option<i64>,
    page_size: Option<i64>,
) -> ListOptions {
    ListOptions {
        include_stable: include_stable.unwrap_or(false),
        flaky_only: false,
        sort: sort.and_then(SortKey::parse),
        page,
        page_size,
    }
}

/// The `new_within_days` range both leaderboards share.
fn validate_new_within_days(value: Option<i64>, issues: &mut Vec<ValidationIssue>) {
    if let Some(value) = value {
        record_range(args::new_within_days(value), issues);
    }
}

/// Records a `sort` value that is not one of the four orders.
fn validate_sort(sort: Option<&String>, issues: &mut Vec<ValidationIssue>) {
    if let Some(sort) = sort {
        record_name(args::sort(sort), issues);
    }
}

/// Records a `category` value that is not one of the five.
fn validate_category(category: Option<&String>, issues: &mut Vec<ValidationIssue>) {
    if let Some(category) = category {
        record_name(args::category(category), issues);
    }
}

/// Records a `limit` outside the detail routes' range.
fn validate_limit(limit: Option<i64>, issues: &mut Vec<ValidationIssue>) {
    if let Some(limit) = limit {
        record_range(args::executions_limit(limit), issues);
    }
}

/// The optional `?repo=&project=` pair several routes take.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ScopeQuery {
    /// The Repo's `owner/name` or `group/subgroup/name`.
    #[serde(default)]
    repo: Option<String>,
    /// The Project's name, which needs a Repo.
    #[serde(default)]
    project: Option<String>,
}

impl Validate for ScopeQuery {
    fn validate(&self) -> ApiResult<()> {
        let mut issues = Issues::new();
        check_max(self.repo.as_ref(), NAME_MAX, "repo", &mut issues);
        check_max(self.project.as_ref(), PROJECT_MAX, "project", &mut issues);
        issues.finish().map_err(ApiError::unprocessable)
    }
}

/// Builds the Scope a query names, normalizing both names and carrying the
/// Caller's Access Scope.
fn scope_of(
    access: &flakeradar_core::auth::Scope,
    repo: Option<&str>,
    project: Option<&str>,
) -> RouteResult<Scope> {
    args::scope(repo, project)
        .map(|scope| scope.with_access(access.clone()))
        .map_err(|refusal| detail_error(refusal.to_string()).into())
}

/// Names the Repo of the row a decision was stored on.
fn name_decided(row: &DecisionOut) {
    match row {
        DecisionOut::Test(test) => spans::name_repo(&test.repo, Some(&test.project)),
        DecisionOut::Job(job) => spans::name_repo(&job.repo, None),
    }
}

/// Names the Repo a list was asked for, once the list answered a row of it: the
/// row shows that the Repo exists and that the Caller may read it.
fn name_listed(asked: Option<&str>, page: &ListingPage) {
    if asked.is_none() {
        return;
    }
    let repo = match page.items() {
        ListingItems::Test(items) => items.first().map(|item| item.repo.as_str()),
        ListingItems::Job(items) => items.first().map(|item| item.repo.as_str()),
    };
    if let Some(repo) = repo {
        spans::name_repo(repo, None);
    }
}

/// The query parameters of `GET /api/tests`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TestsQuery {
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_bool::optional")]
    include_stable: Option<bool>,
    #[serde(default)]
    sort: Option<String>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    page: Option<i64>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    page_size: Option<i64>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_bool::optional")]
    quarantined: Option<bool>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_bool::optional")]
    acknowledged: Option<bool>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_bool::optional")]
    has_issue: Option<bool>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    new_within_days: Option<i64>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_bool::optional")]
    broken: Option<bool>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_bool::optional")]
    new: Option<bool>,
}

impl Validate for TestsQuery {
    fn validate(&self) -> ApiResult<()> {
        let mut issues = Issues::new();
        check_max(self.repo.as_ref(), NAME_MAX, "repo", &mut issues);
        check_max(self.project.as_ref(), PROJECT_MAX, "project", &mut issues);
        validate_sort(self.sort.as_ref(), &mut issues);
        validate_paging(self.page, self.page_size, &mut issues);
        check_max(self.file.as_ref(), PATH_MAX, "file", &mut issues);
        validate_category(self.category.as_ref(), &mut issues);
        check_max(self.q.as_ref(), QUERY_MAX, "q", &mut issues);
        validate_new_within_days(self.new_within_days, &mut issues);
        issues.finish().map_err(ApiError::unprocessable)
    }
}

impl TestsQuery {
    /// The options the query names, spelling no default: the engine applies those.
    fn options(&self) -> ListOptions {
        list_options(
            self.include_stable,
            self.sort.as_deref(),
            self.page,
            self.page_size,
        )
    }

    /// The filters and options the query names, as a Tests listing.
    fn parts(&self) -> (EntityFilters, ListOptions) {
        let filters = EntityFilters::Test(TestListFilters {
            file: self.file.clone(),
            category: self
                .category
                .as_deref()
                .and_then(FailureCategory::from_wire),
            quarantined: self.quarantined,
            acknowledged: self.acknowledged,
            broken: self.broken.unwrap_or(false),
            new: self.new.unwrap_or(false),
            q: self.q.clone(),
            has_issue: self.has_issue,
            new_within_days: self.new_within_days,
        });
        (filters, self.options())
    }
}

/// The query parameters of `GET /api/jobs`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct JobsQuery {
    #[serde(default)]
    repo: Option<String>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_bool::optional")]
    include_stable: Option<bool>,
    #[serde(default)]
    sort: Option<String>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    page: Option<i64>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    page_size: Option<i64>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    pipeline: Option<String>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_bool::optional")]
    has_issue: Option<bool>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_bool::optional")]
    acknowledged: Option<bool>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    new_within_days: Option<i64>,
}

impl Validate for JobsQuery {
    fn validate(&self) -> ApiResult<()> {
        let mut issues = Issues::new();
        check_max(self.repo.as_ref(), NAME_MAX, "repo", &mut issues);
        validate_sort(self.sort.as_ref(), &mut issues);
        validate_paging(self.page, self.page_size, &mut issues);
        check_max(self.q.as_ref(), QUERY_MAX, "q", &mut issues);
        check_max(
            self.pipeline.as_ref(),
            PIPELINE_MAX,
            "pipeline",
            &mut issues,
        );
        validate_new_within_days(self.new_within_days, &mut issues);
        issues.finish().map_err(ApiError::unprocessable)
    }
}

impl JobsQuery {
    /// The options the query names, spelling no default: the engine applies those.
    fn options(&self) -> ListOptions {
        list_options(
            self.include_stable,
            self.sort.as_deref(),
            self.page,
            self.page_size,
        )
    }

    /// The filters and options the query names, as a Jobs listing.
    fn parts(&self) -> (EntityFilters, ListOptions) {
        let filters = EntityFilters::Job(JobListFilters {
            pipeline: self.pipeline.clone(),
            acknowledged: self.acknowledged,
            q: self.q.clone(),
            has_issue: self.has_issue,
            new_within_days: self.new_within_days,
        });
        (filters, self.options())
    }
}

/// The query parameters of the two detail routes.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HistoryQuery {
    /// How many Executions to return.
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    limit: Option<i64>,
}

impl Validate for HistoryQuery {
    fn validate(&self) -> ApiResult<()> {
        let mut issues = Issues::new();
        validate_limit(self.limit, &mut issues);
        issues.finish().map_err(ApiError::unprocessable)
    }
}

impl HistoryQuery {
    /// The limit the route lists Executions with.
    fn executions_limit(&self) -> i64 {
        self.limit.unwrap_or(DEFAULT_EXECUTIONS_LIMIT)
    }
}

/// The path parameter of `GET /api/ci-runs/{ci_run_id}/failures`.
#[derive(Debug, Clone, Deserialize)]
pub struct CiRunPath {
    /// The CI provider's run id.
    pub ci_run_id: String,
}

/// The query parameters of the CI run failure listing.
#[derive(Debug, Clone, Deserialize)]
pub struct CiRunFailuresQuery {
    /// The Repo's `owner/name` or `group/subgroup/name`; required.
    repo: String,
    /// Which attempt to read; the newest when absent.
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    ci_run_attempt: Option<i64>,
}

impl Validate for CiRunFailuresQuery {
    fn validate(&self) -> ApiResult<()> {
        let mut issues = Issues::new();
        check_max(Some(&self.repo), NAME_MAX, "repo", &mut issues);
        check_ge(self.ci_run_attempt, 1, "ci_run_attempt", &mut issues);
        issues.finish().map_err(ApiError::unprocessable)
    }
}

/// The query parameters of `GET /api/quarantine`.
#[derive(Debug, Clone, Deserialize)]
pub struct QuarantineQuery {
    /// The Repo's `owner/name` or `group/subgroup/name`; required.
    repo: String,
    /// The Project's name; `default` when absent.
    #[serde(default)]
    project: Option<String>,
}

impl Validate for QuarantineQuery {
    fn validate(&self) -> ApiResult<()> {
        let mut issues = Issues::new();
        check_max(Some(&self.repo), NAME_MAX, "repo", &mut issues);
        check_max(self.project.as_ref(), PROJECT_MAX, "project", &mut issues);
        issues.finish().map_err(ApiError::unprocessable)
    }
}

/// Every Repo with its Projects.
///
/// # Errors
///
/// Answers 500 when the query fails.
#[utoipa::path(
    get,
    path = "/api/repos",
    tag = "reads",
    responses((status = 200, body = Vec<RepoOut>))
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn repos(State(state): State<AppState>, auth: Auth) -> RouteResult<Json<Vec<RepoOut>>> {
    let query_scope = Scope::for_access(auth.caller.scope.clone());
    let repos = list_repos(state.pool(), &query_scope).await?;
    audit::record_read(
        state.pool(),
        &auth.caller,
        None,
        "read.repos",
        state.clock().now(),
    )
    .await;
    Ok(Json(repos))
}

/// The Tests leaderboard.
///
/// # Errors
///
/// Answers 422 for a bad filter or range, and 500 when a query fails.
#[utoipa::path(
    get,
    path = "/api/tests",
    tag = "reads",
    params(
        ("repo" = Option<String>, Query, description = "The Repo's name, such as owner/name or group/subgroup/name"),
        ("project" = Option<String>, Query, description = "The Project's name, which needs a repo"),
        ("include_stable" = Option<bool>, Query, description = "Include Tests with a zero score"),
        ("sort" = Option<String>, Query, description = "score, last_seen, proven or impact"),
        ("page" = Option<i64>, Query, description = "The page number, from 1"),
        ("page_size" = Option<i64>, Query, description = "How many Tests a page holds, 1-100"),
        ("file" = Option<String>, Query, description = "A literal substring of the Test's file"),
        ("category" = Option<String>, Query, description = "A Failure category"),
        ("q" = Option<String>, Query, description = "A literal substring of name, classname or file"),
        ("quarantined" = Option<bool>, Query, description = "The quarantine state to list"),
        ("acknowledged" = Option<bool>, Query, description = "The acknowledgement state to list"),
        ("has_issue" = Option<bool>, Query, description = "Whether an issue is linked"),
        ("new_within_days" = Option<i64>, Query, description = "Only Tests that became flaky in this many days, 1-90"),
        ("new" = Option<bool>, Query, description = "Only Tests first seen within the new-test window"),
        ("broken" = Option<bool>, Query, description = "Only Tests whose Fail streak reached the broken threshold")
    ),
    responses((status = 200, body = TestPage))
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn tests(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<TestsQuery>,
) -> RouteResult<Json<ListingPage>> {
    let scope = scope_of(
        &auth.caller.scope,
        query.repo.as_deref(),
        query.project.as_deref(),
    )?;
    let (filters, options) = query.parts();
    let listing = Listing {
        scope,
        options,
        filters,
    };
    let page = list(state.pool(), &listing, &read_settings(&state)).await?;
    name_listed(query.repo.as_deref(), &page);
    audit::record_read(
        state.pool(),
        &auth.caller,
        query.repo.as_deref(),
        "read.tests",
        state.clock().now(),
    )
    .await;
    Ok(Json(page))
}

/// The dashboard's headline counts.
///
/// # Errors
///
/// Answers 422 for a bad scope and 500 when a query fails.
#[utoipa::path(
    get,
    path = "/api/summary",
    tag = "reads",
    params(
        ("repo" = Option<String>, Query, description = "The Repo's name, such as owner/name or group/subgroup/name"),
        ("project" = Option<String>, Query, description = "The Project's name, which needs a repo")
    ),
    responses((status = 200, body = SummaryOut))
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn test_summary(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<ScopeQuery>,
) -> RouteResult<Json<SummaryOut>> {
    let scope = scope_of(
        &auth.caller.scope,
        query.repo.as_deref(),
        query.project.as_deref(),
    )?;
    let out = summary(state.pool(), &scope, &read_settings(&state)).await?;
    audit::record_read(
        state.pool(),
        &auth.caller,
        query.repo.as_deref(),
        "read.summary",
        state.clock().now(),
    )
    .await;
    Ok(Json(out))
}

/// One Test's detail page.
///
/// # Errors
///
/// Answers 404 for an id that names no Test, 422 for a bad limit or path, and 500
/// when a query fails.
#[utoipa::path(
    get,
    path = "/api/tests/{test_id}/history",
    tag = "reads",
    params(
        ("test_id" = i64, Path, description = "The Test's id"),
        ("limit" = Option<i64>, Query, description = "How many Executions to return, 1-500")
    ),
    responses(
        (status = 200, body = HistoryOut),
        (status = 404, description = "Test not found")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn test_history(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<TestPath>,
    ApiQuery(query): ApiQuery<HistoryQuery>,
) -> RouteResult<Json<HistoryOut>> {
    let query_scope = Scope::for_access(auth.caller.scope.clone());
    let history = get_test(
        state.pool(),
        &query_scope,
        path.test_id,
        &read_settings(&state),
        query.executions_limit(),
    )
    .await?;
    if let Some(history) = history {
        spans::name_repo(&history.test.repo, Some(&history.test.project));
        audit::record_read(
            state.pool(),
            &auth.caller,
            Some(&history.test.repo),
            "read.tests",
            state.clock().now(),
        )
        .await;
        Ok(Json(history))
    } else {
        crate::refusals::deny_miss_on(
            &state,
            &auth.caller,
            auth.client_ip.as_deref(),
            "read.tests",
            audit::Target::Test,
            path.test_id,
        );
        Err(RouteError::NotFound("Test not found".to_owned()))
    }
}

/// Stores a human's quarantine decision for one Test.
///
/// # Errors
///
/// Answers 404 for an id that names no Test, 422 for a body the schema refuses,
/// and 500 when a query fails.
#[utoipa::path(
    post,
    path = "/api/tests/{test_id}/quarantine",
    tag = "reads",
    params(("test_id" = i64, Path, description = "The Test's id")),
    request_body = QuarantineIn,
    responses(
        (status = 200, body = TestOut),
        (status = 404, description = "Test not found"),
        (status = 422, description = "A reason over 500 characters or an expiry outside 1-365 days")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn quarantine_test(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<TestPath>,
    ApiJson(body): ApiJson<QuarantineIn>,
) -> RouteResult<Json<DecisionOut>> {
    auth.require_human_write_for(
        &state,
        "test.quarantine",
        None,
        Some(&format!("test:{}", path.test_id)),
    )
    .await?;
    auth.require_write_level_for(
        &state,
        "test.quarantine",
        None,
        Some(&format!("test:{}", path.test_id)),
    )
    .await?;
    let decision = decision::decision(body);
    let action = decision.action(EntityKind::Test);
    let stored = decision::set_decision(
        state.pool(),
        &auth.caller.scope,
        &auth.caller,
        auth.client_ip.as_deref(),
        EntityKind::Test,
        path.test_id,
        decision,
        &read_settings(&state),
    )
    .await?;
    if let Some(test) = stored {
        name_decided(&test);
        Ok(Json(test))
    } else {
        crate::refusals::deny_miss_on(
            &state,
            &auth.caller,
            auth.client_ip.as_deref(),
            action,
            audit::Target::Test,
            path.test_id,
        );
        Err(RouteError::NotFound("Test not found".to_owned()))
    }
}

/// Stores a human's acknowledgement decision for one Test.
///
/// # Errors
///
/// Answers 404 for an id that names no Test, 422 for a body the schema refuses,
/// and 500 when a query fails.
#[utoipa::path(
    post,
    path = "/api/tests/{test_id}/acknowledge",
    tag = "reads",
    params(("test_id" = i64, Path, description = "The Test's id")),
    request_body = AcknowledgeIn,
    responses(
        (status = 200, body = TestOut),
        (status = 404, description = "Test not found"),
        (status = 422, description = "A reason over 500 characters or a day count outside 1-30 days")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn acknowledge_test(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<TestPath>,
    ApiJson(body): ApiJson<AcknowledgeIn>,
) -> RouteResult<Json<DecisionOut>> {
    auth.require_human_write_for(
        &state,
        "test.acknowledge",
        None,
        Some(&format!("test:{}", path.test_id)),
    )
    .await?;
    auth.require_write_level_for(
        &state,
        "test.acknowledge",
        None,
        Some(&format!("test:{}", path.test_id)),
    )
    .await?;
    write_acknowledge(
        &state,
        &auth,
        EntityKind::Test,
        path.test_id,
        body,
        "Test not found",
    )
    .await
}

/// The two acknowledge routes' one write: the kind and the id name the row, and
/// the answer is that row as the read serves it.
///
/// The route owns only the 404 text and the documented path; how a body becomes
/// a decision and what the write stores are both `decision`'s, the columns the
/// entity descriptor's.
async fn write_acknowledge(
    state: &AppState,
    auth: &Auth,
    kind: EntityKind,
    id: i64,
    body: AcknowledgeIn,
    not_found: &str,
) -> RouteResult<Json<DecisionOut>> {
    let decision = decision::decision(body);
    let action = decision.action(kind);
    let stored = decision::set_decision(
        state.pool(),
        &auth.caller.scope,
        &auth.caller,
        auth.client_ip.as_deref(),
        kind,
        id,
        decision,
        &read_settings(state),
    )
    .await?;
    if let Some(out) = stored {
        name_decided(&out);
        Ok(Json(out))
    } else {
        crate::refusals::deny_miss_on(
            state,
            &auth.caller,
            auth.client_ip.as_deref(),
            action,
            audit::Target::from(kind),
            id,
        );
        Err(RouteError::NotFound(not_found.to_owned()))
    }
}

/// For test runners: the Tests to skip in one Repo and Project.
///
/// # Errors
///
/// Answers 401 without the token, 422 for an unusable Repo or Project name, and
/// 500 when the query fails.
#[utoipa::path(
    get,
    path = "/api/quarantine",
    tag = "reads",
    params(
        ("x-api-key" = Option<String>, Header, description = "An API token secret"),
        ("repo" = String, Query, description = "The Repo's name, such as owner/name or group/subgroup/name"),
        ("project" = Option<String>, Query, description = "The Project's name; default when omitted")
    ),
    responses((status = 200, body = Vec<QuarantineItem>))
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn quarantine(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<QuarantineQuery>,
) -> RouteResult<Json<Vec<QuarantineItem>>> {
    // This door spells its own `default` Project: an omitted or blank `?project=`
    // means that one Project, not the whole Repo a `None` would name.
    let scope = scope_of(
        &auth.caller.scope,
        Some(&query.repo),
        Some(query.project.as_deref().unwrap_or(DEFAULT_PROJECT)),
    )?;
    let items = quarantine::quarantine_list(state.pool(), &scope).await?;
    // An empty answer does not show that the Repo exists.
    if !items.is_empty()
        && let Ok(repo) = normalize_repo(&query.repo)
    {
        spans::name_repo(&repo, None);
    }
    audit::record_read(
        state.pool(),
        &auth.caller,
        Some(&query.repo),
        "read.quarantine",
        state.clock().now(),
    )
    .await;
    Ok(Json(items))
}

/// The Jobs leaderboard.
///
/// # Errors
///
/// Answers 422 for a bad filter or range and 500 when a query fails.
///
/// # Panics
///
/// Never: the scope this route builds names no Project, which is the one thing the
/// `Scope` constructor refuses.
#[utoipa::path(
    get,
    path = "/api/jobs",
    tag = "reads",
    params(
        ("repo" = Option<String>, Query, description = "The Repo's name, such as owner/name or group/subgroup/name"),
        ("include_stable" = Option<bool>, Query, description = "Include Jobs with a zero score"),
        ("sort" = Option<String>, Query, description = "score, last_seen, proven or impact"),
        ("page" = Option<i64>, Query, description = "The page number, from 1"),
        ("page_size" = Option<i64>, Query, description = "How many Jobs a page holds, 1-100"),
        ("q" = Option<String>, Query, description = "A literal substring of the Job or Pipeline name"),
        ("pipeline" = Option<String>, Query, description = "An exact Pipeline name"),
        ("has_issue" = Option<bool>, Query, description = "Whether an issue is linked"),
        ("acknowledged" = Option<bool>, Query, description = "The acknowledgement state to list"),
        ("new_within_days" = Option<i64>, Query, description = "Only Jobs that became flaky in this many days, 1-90")
    ),
    responses((status = 200, body = JobPage))
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn jobs(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<JobsQuery>,
) -> RouteResult<Json<ListingPage>> {
    let (filters, options) = query.parts();
    // A Job belongs to its Repo through its Pipeline, so the Repo is the whole
    // scope: with no Project named, the scope names nothing this read cannot bind.
    let scope = scope_of(&auth.caller.scope, query.repo.as_deref(), None)?;
    let listing = Listing {
        scope,
        options,
        filters,
    };
    let page = list(state.pool(), &listing, &read_settings(&state)).await?;
    name_listed(query.repo.as_deref(), &page);
    audit::record_read(
        state.pool(),
        &auth.caller,
        query.repo.as_deref(),
        "read.jobs",
        state.clock().now(),
    )
    .await;
    Ok(Json(page))
}

/// The Jobs dashboard's headline counts.
///
/// # Errors
///
/// Answers 422 for an unusable Repo name and 500 when a query fails.
#[utoipa::path(
    get,
    path = "/api/jobs/summary",
    tag = "reads",
    params(("repo" = Option<String>, Query, description = "The Repo's name, such as owner/name or group/subgroup/name")),
    responses((status = 200, body = JobSummaryOut))
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn jobs_summary(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<ScopeQuery>,
) -> RouteResult<Json<JobSummaryOut>> {
    // Repo only, exactly as today: this read takes no Project, so a stray
    // `?project=` stays ignored rather than starting to answer a 422.
    let scope = scope_of(&auth.caller.scope, query.repo.as_deref(), None)?;
    let out = job_summary(state.pool(), &scope, &read_settings(&state)).await?;
    audit::record_read(
        state.pool(),
        &auth.caller,
        query.repo.as_deref(),
        "read.summary",
        state.clock().now(),
    )
    .await;
    Ok(Json(out))
}

/// One Job's detail page.
///
/// # Errors
///
/// Answers 404 for an id that names no Job, 422 for a bad limit or path, and 500
/// when a query fails.
#[utoipa::path(
    get,
    path = "/api/jobs/{job_id}/history",
    tag = "reads",
    params(
        ("job_id" = i64, Path, description = "The Job's id"),
        ("limit" = Option<i64>, Query, description = "How many executions to return, 1-500")
    ),
    responses(
        (status = 200, body = JobHistoryOut),
        (status = 404, description = "Job not found")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn job_history(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<JobPath>,
    ApiQuery(query): ApiQuery<HistoryQuery>,
) -> RouteResult<Json<JobHistoryOut>> {
    let query_scope = Scope::for_access(auth.caller.scope.clone());
    let history = get_job(
        state.pool(),
        &query_scope,
        path.job_id,
        &read_settings(&state),
        query.executions_limit(),
    )
    .await?;
    if let Some(history) = history {
        spans::name_repo(&history.job.repo, None);
        audit::record_read(
            state.pool(),
            &auth.caller,
            Some(&history.job.repo),
            "read.jobs",
            state.clock().now(),
        )
        .await;
        Ok(Json(history))
    } else {
        crate::refusals::deny_miss_on(
            &state,
            &auth.caller,
            auth.client_ip.as_deref(),
            "read.jobs",
            audit::Target::Job,
            path.job_id,
        );
        Err(RouteError::NotFound("Job not found".to_owned()))
    }
}

/// Stores a human's acknowledgement decision for one Job.
///
/// # Errors
///
/// Answers 404 for an id that names no Job, 422 for a body the schema refuses,
/// and 500 when a query fails.
#[utoipa::path(
    post,
    path = "/api/jobs/{job_id}/acknowledge",
    tag = "reads",
    params(("job_id" = i64, Path, description = "The Job's id")),
    request_body = AcknowledgeIn,
    responses(
        (status = 200, body = JobOut),
        (status = 404, description = "Job not found"),
        (status = 422, description = "A reason over 500 characters or a day count outside 1-30 days")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn acknowledge_job(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<JobPath>,
    ApiJson(body): ApiJson<AcknowledgeIn>,
) -> RouteResult<Json<DecisionOut>> {
    auth.require_human_write_for(
        &state,
        "job.acknowledge",
        None,
        Some(&format!("job:{}", path.job_id)),
    )
    .await?;
    auth.require_write_level_for(
        &state,
        "job.acknowledge",
        None,
        Some(&format!("job:{}", path.job_id)),
    )
    .await?;
    write_acknowledge(
        &state,
        &auth,
        EntityKind::Job,
        path.job_id,
        body,
        "Job not found",
    )
    .await
}

/// The failing Tests and failed Jobs of one CI run attempt.
///
/// # Errors
///
/// Answers 404 for an unknown Repo, CI run or attempt, 422 for an unusable Repo
/// name or a path or attempt outside its rules, and 500 when a query fails.
#[utoipa::path(
    get,
    path = "/api/ci-runs/{ci_run_id}/failures",
    tag = "reads",
    params(
        ("ci_run_id" = String, Path, description = "The CI provider's run id"),
        ("repo" = String, Query, description = "The Repo's name, such as owner/name or group/subgroup/name"),
        ("ci_run_attempt" = Option<i64>, Query, description = "Which attempt to read; the newest when absent")
    ),
    responses(
        (status = 200, body = CiRunFailuresOut),
        (status = 404, description = "Repo, CI run or CI run attempt not found")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn ci_run(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<CiRunPath>,
    ApiQuery(query): ApiQuery<CiRunFailuresQuery>,
) -> RouteResult<Json<CiRunFailuresOut>> {
    // `/api/ci-runs//failures` matches no route, so it answers the 404 body
    // rather than a `min_length=1` 422.
    if path.ci_run_id.is_empty() {
        return Err(RouteError::NotFound("Not Found".to_owned()));
    }
    // The CI run id's own type is the bound: an id past it is not one the column
    // can hold, so it is refused with the 422 this route already answers for a too
    // long path text, and no read has to guard against a value it cannot match.
    let Ok(ci_run_id) = CiRunId::new(&path.ci_run_id) else {
        return Err(
            ApiError::unprocessable(vec![ValidationIssue::string_too_long(
                vec![
                    flakeradar_core::dto::LocSegment::Field("path".to_owned()),
                    flakeradar_core::dto::LocSegment::Field("ci_run_id".to_owned()),
                ],
                JsonValue::from(path.ci_run_id.clone()),
                CiRunId::MAX_LEN,
            )])
            .into(),
        );
    };
    let scope = scope_of(&auth.caller.scope, Some(&query.repo), None)?;
    let out = ci_run_failures(
        state.pool(),
        &scope,
        &ci_run_id,
        query.ci_run_attempt,
        &read_settings(&state),
        FAILURES_LIMIT,
    )
    .await?;
    spans::name_repo(&out.repo, None);
    audit::record_read(
        state.pool(),
        &auth.caller,
        Some(&query.repo),
        "read.ci_runs",
        state.clock().now(),
    )
    .await;
    Ok(Json(out))
}
