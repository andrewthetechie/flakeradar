//! Ingest and the Report status routes (ADR 0002, accept-then-process).
//!
//! `POST /api/ingest` validates an uploaded JUnit XML report, stores it as a
//! pending Report and answers 202; the processor turns it into a Run later.
//! `POST /api/ingest/pipeline` does the same for one attempt of a Pipeline run.
//! The rest read the queue, summarise it, retry a failed Report or dismiss one.
//! Every write is `flakeradar_db`'s — the two accepts, the manual retry and the
//! dismiss in `report_intake` — and this module validates, normalizes and maps
//! the answers.
//! The bodies, status codes and `detail` texts are the wire contract.

// Rust guideline compliant 2026-07-21

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use flakeradar_core::{
    dto::AttemptIn, dto::COMMIT_SHA_MAX, dto::FinishIssues, dto::IngestAccepted, dto::Issues,
    dto::NAME_MAX, dto::PATH_MAX, dto::PIPELINE_MAX, dto::PROJECT_MAX, dto::PipelineReportIn,
    dto::ReportOut, dto::ReportSummaryOut, dto::ValidationIssue, dto::ci_run_attempt_too_large,
    dto::pipeline_body, dto::read_ci_run_attempt, identity::normalize_project,
    identity::normalize_repo, identity::normalize_root, lax, model::ReportStatus,
    parsing::ParseError, parsing::classify_report, text::strip_wire_whitespace, tracker::ForgeKind,
};
use flakeradar_db::audit;
use flakeradar_db::list_reports as report_queue;
use flakeradar_db::trackers::RepoForge;
use flakeradar_db::{
    DismissAnswer, NewJunitReport, NewPipelineReport, RetryAnswer, accept_junit_report,
    accept_pipeline_report, dismiss_failed_report, report_summary, retry_failed_report,
    stored_ci_run_attempt, stored_report,
};
use serde::Deserialize;
use serde_json::Value as JsonValue;

use crate::app::AppState;
use crate::caller::Auth;
use crate::error::{ApiError, ApiResult, RouteError, RouteResult, identity_error};
use crate::extract::{ApiJson, ApiPath, ApiQuery, Validate, off_thread, query_loc};
use crate::multipart::{MalformedHeaders, REPORT_FIELD, file_field};
use crate::telemetry::spans;
use crate::trackers::http::validate_address;

/// The largest Report body accepted, in bytes.
///
/// A larger upload is refused with 413 before it is parsed or stored, because a
/// report nobody can process is not worth a row in the queue. The bound is the one
/// this API publishes, and `actions/report` reads the client-side copy.
pub const MAX_REPORT_BYTES: usize = 20 * 1024 * 1024;

/// How much framing a multipart upload may add over [`MAX_REPORT_BYTES`].
///
/// The limit applies to the uploaded file, and a multipart body carries a
/// boundary, a header block and a trailer around it. The allowance is far
/// smaller than a second file, so a body that carries one is still refused while
/// it is being read.
pub const MULTIPART_ALLOWANCE: usize = 64 * 1024;

/// The number of body bytes the ingest route buffers at most.
///
/// The route disables the app's own limit and reads under this one, so an
/// oversized upload is cut off instead of buffered whole. A raw body up to this
/// size is then judged against [`MAX_REPORT_BYTES`] itself, which is what makes
/// the answer 413 rather than a body that merely stops.
pub const INGEST_BODY_LIMIT: usize = MAX_REPORT_BYTES + MULTIPART_ALLOWANCE;

/// The `limit` a Report list request defaults to.
///
/// `GET /api/reports` is the queue view an operator opens when uploads stall, so
/// one page is a screen of Reports at a time; the frontend reads this default
/// when it sends no `limit`. Raising it makes every unpaged read heavier;
/// lowering it pushes a queue of pending uploads onto several pages.
const DEFAULT_REPORT_LIMIT: i64 = 50;

/// The most Reports one list request returns.
///
/// A request above it is refused with a 422 rather than answered with a body of
/// unbounded size, and a Report row carries its whole JUnit payload, so
/// a page of 200 is already a large answer. Raising it multiplies the largest
/// response the database builds; lowering it refuses a page the frontend can ask
/// for.
const MAX_REPORT_LIMIT: i64 = 200;

/// The Report routes.
pub fn router() -> Router<AppState> {
    Router::new()
        // The body limit is per route: every other route keeps the app's own.
        .route(
            "/api/ingest",
            post(ingest).layer(DefaultBodyLimit::max(INGEST_BODY_LIMIT)),
        )
        .route("/api/ingest/pipeline", post(ingest_pipeline))
        // Declared before /api/reports/{report_id} so "summary" is not read as an id.
        .route("/api/reports/summary", get(summary))
        .route("/api/reports", get(list_reports))
        .route(
            "/api/reports/{report_id}",
            get(get_report).delete(delete_report),
        )
        .route("/api/reports/{report_id}/retry", post(retry_report))
}

/// The query parameters of `POST /api/ingest`.
#[derive(Debug, Clone, Deserialize)]
pub struct IngestQuery {
    /// The Repo's `owner/name` or `group/subgroup/name`, normalized on the way in.
    repo: String,
    /// The Project's name; `default` when the upload names none.
    #[serde(default)]
    project: Option<String>,
    /// The Project root, repo-relative.
    #[serde(default)]
    root: Option<String>,
    /// The base the runner used for line numbers: `1` or `0`.
    #[serde(
        default = "default_line_base",
        deserialize_with = "flakeradar_core::dto::lax_int::value"
    )]
    line_base: i64,
    /// The commit the Report covers.
    commit_sha: String,
    /// The branch the commit is on.
    #[serde(default = "default_branch_name")]
    branch: String,
    /// The CI provider's run id.
    #[serde(default)]
    ci_run_id: String,
    /// The Repo's Default branch, when the upload names it.
    #[serde(default)]
    default_branch: Option<String>,
    /// The CI provider's Job id, when the upload names one.
    #[serde(default)]
    ci_job_id: Option<String>,
    /// Which attempt of the CI run this is, numbered from 1.
    ///
    /// Parsed by [`read_attempt_query`] into the value it spells and the rule it
    /// breaks, so the upload is parsed once and the range is one rule.
    #[serde(default, deserialize_with = "read_attempt_query")]
    ci_run_attempt: Option<AttemptQuery>,
    /// The Pipeline the Job belongs to.
    #[serde(default)]
    pipeline: Option<String>,
    /// The Forge kind the upload names: `github`, `gitlab` or `forgejo`.
    #[serde(default)]
    forge_kind: Option<String>,
    /// The Forge web base the upload names.
    #[serde(default)]
    forge_address: Option<String>,
}

/// Reads the optional upload Forge pair, refusing half a pair or a bad value.
fn upload_forge(
    kind: Option<&str>,
    address: Option<&str>,
) -> Result<Option<(ForgeKind, String)>, Box<ValidationIssue>> {
    let kind = kind
        .map(strip_wire_whitespace)
        .filter(|value| !value.is_empty());
    let address = address
        .map(strip_wire_whitespace)
        .filter(|value| !value.is_empty());
    match (kind, address) {
        (None, None) => Ok(None),
        (Some(kind), Some(address)) => {
            let Some(kind) = ForgeKind::from_wire(kind) else {
                return Err(Box::new(ValidationIssue::literal_error(
                    query_loc("forge_kind"),
                    JsonValue::from(kind),
                    "'github', 'gitlab' or 'forgejo'",
                )));
            };
            match validate_address(address) {
                Ok(address) => Ok(Some((kind, address))),
                Err(error) => Err(Box::new(ValidationIssue {
                    r#type: "value_error".to_owned(),
                    loc: query_loc("forge_address"),
                    msg: error.to_string(),
                    input: Some(JsonValue::from(address)),
                    ctx: None,
                })),
            }
        }
        _ => Err(Box::new(ValidationIssue {
            r#type: "value_error".to_owned(),
            loc: query_loc("forge_kind"),
            msg: "forge_kind and forge_address must be set together".to_owned(),
            input: None,
            ctx: None,
        })),
    }
}

/// The upload Forge pair `Validate` has already accepted.
///
/// # Panics
///
/// Panics only when `Validate` accepted a pair that [`upload_forge`] refuses,
/// which is a programming error.
#[expect(
    clippy::expect_used,
    reason = "Validate has already refused a bad upload Forge pair, so the second check cannot fail"
)]
fn accepted_upload_forge(query: &IngestQuery) -> Option<RepoForge> {
    upload_forge(query.forge_kind.as_deref(), query.forge_address.as_deref())
        .expect("Validate has already refused a bad upload Forge pair")
        .map(|(kind, address)| RepoForge { kind, address })
}

/// The `line_base` an upload that names none means: the runner's own default.
fn default_line_base() -> i64 {
    1
}

/// The branch an upload that names none is on.
fn default_branch_name() -> String {
    "main".to_owned()
}

/// The `limit` a list request that names none means.
fn default_report_limit() -> i64 {
    DEFAULT_REPORT_LIMIT
}

impl Validate for IngestQuery {
    /// Checks the lengths and ranges the ingest query parameters carry.
    ///
    /// The check runs before the handler, so a query that breaks one answers 422
    /// before the body is read, and the issues come in the order the parameters are
    /// declared.
    #[expect(
        clippy::too_many_lines,
        reason = "one rule per recorder call, in the order the query declares its parameters"
    )]
    fn validate(&self) -> ApiResult<()> {
        let mut issues = Issues::new();
        let value = RuleValue::Text(&self.repo);
        record(&mut issues, Rule::NulCharacter, "repo", value);
        record(&mut issues, Rule::TooLong { max: NAME_MAX }, "repo", value);
        if let Some(project) = &self.project {
            let value = RuleValue::Text(project);
            record(&mut issues, Rule::NulCharacter, "project", value);
            record(
                &mut issues,
                Rule::TooLong { max: PROJECT_MAX },
                "project",
                value,
            );
        }
        if let Some(root) = &self.root {
            let value = RuleValue::Text(root);
            record(&mut issues, Rule::NulCharacter, "root", value);
            record(&mut issues, Rule::TooLong { max: PATH_MAX }, "root", value);
        }
        let value = RuleValue::Number(self.line_base);
        record(
            &mut issues,
            Rule::BelowMinimum { min: 0 },
            "line_base",
            value,
        );
        record(
            &mut issues,
            Rule::AboveMaximum { max: 1 },
            "line_base",
            value,
        );
        let value = RuleValue::Text(&self.commit_sha);
        record(&mut issues, Rule::TooShort { min: 1 }, "commit_sha", value);
        record(&mut issues, Rule::NulCharacter, "commit_sha", value);
        record(
            &mut issues,
            Rule::TooLong {
                max: COMMIT_SHA_MAX,
            },
            "commit_sha",
            value,
        );
        let value = RuleValue::Text(&self.branch);
        record(&mut issues, Rule::NulCharacter, "branch", value);
        record(
            &mut issues,
            Rule::TooLong { max: NAME_MAX },
            "branch",
            value,
        );
        let value = RuleValue::Text(&self.ci_run_id);
        record(&mut issues, Rule::NulCharacter, "ci_run_id", value);
        record(
            &mut issues,
            Rule::TooLong { max: NAME_MAX },
            "ci_run_id",
            value,
        );
        if let Some(default_branch) = &self.default_branch {
            let value = RuleValue::Text(default_branch);
            record(&mut issues, Rule::NulCharacter, "default_branch", value);
            record(
                &mut issues,
                Rule::TooLong { max: NAME_MAX },
                "default_branch",
                value,
            );
        }
        if let Some(ci_job_id) = &self.ci_job_id {
            let value = RuleValue::Text(ci_job_id);
            record(&mut issues, Rule::NulCharacter, "ci_job_id", value);
            record(
                &mut issues,
                Rule::TooLong { max: NAME_MAX },
                "ci_job_id",
                value,
            );
        }
        let attempt_over_range = match &self.ci_run_attempt {
            Some(AttemptQuery(reading)) => {
                if let Some(issue) = reading.issue(query_loc("ci_run_attempt")) {
                    issues.push(issue);
                }
                *reading == AttemptIn::PastColumn
            }
            None => false,
        };
        if let Some(pipeline) = &self.pipeline {
            let value = RuleValue::Text(pipeline);
            record(&mut issues, Rule::NulCharacter, "pipeline", value);
            record(
                &mut issues,
                Rule::TooLong { max: PIPELINE_MAX },
                "pipeline",
                value,
            );
        }
        if let Err(issue) = upload_forge(self.forge_kind.as_deref(), self.forge_address.as_deref())
        {
            issues.push(*issue);
        }
        issues.finish().map_err(ApiError::unprocessable)?;
        // An attempt past the column's range is not a body this server can store,
        // and answering it late crashed after creating rows the Request would have
        // to undo. It is refused with 400, the same way an unparsable `time` is,
        // rather than rewritten into a value CI never sent.
        if attempt_over_range {
            return Err(too_large_attempt());
        }
        Ok(())
    }
}

/// The `ci_run_attempt` an upload named, parsed once.
#[derive(Debug, Clone)]
struct AttemptQuery(AttemptIn);

/// Reads a query `ci_run_attempt` as the value it spells.
///
/// The reading is never a parse error: a value that is no integer is a 422 with
/// its own kind, and one past the `int4` column is the 400 both ingest routes
/// answer, so the rule runs in `Validate` where the route can say which.
fn read_attempt_query<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<AttemptQuery>, D::Error> {
    let text = Option::<String>::deserialize(deserializer)?;
    Ok(text.map(|text| AttemptQuery(read_ci_run_attempt(&JsonValue::from(text)))))
}

/// The 400 for a `ci_run_attempt` the `int4` column cannot hold.
fn too_large_attempt() -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, ci_run_attempt_too_large())
}

/// The attempt to store, once `Validate` has accepted the upload.
fn accepted_ci_run_attempt(attempt: Option<&AttemptQuery>) -> Option<i32> {
    match attempt {
        Some(AttemptQuery(AttemptIn::Number(number))) => Some(*number),
        _ => None,
    }
}

/// The `line_base` column value, which `Validate` has already bounded to 0 or 1.
fn line_base_value(line_base: i64) -> i32 {
    i32::try_from(line_base).unwrap_or(1)
}

/// A field rule a query parameter can break, with the bound the 422 reports.
#[derive(Debug, Clone, Copy)]
enum Rule {
    /// Text holding a NUL: `nul_character`.
    NulCharacter,
    /// Text above its maximum length: `string_too_long`.
    TooLong { max: usize },
    /// Text below its minimum length: `string_too_short`.
    TooShort { min: usize },
    /// A number below its minimum: `greater_than_equal`.
    BelowMinimum { min: i64 },
    /// A number above its maximum: `less_than_equal`.
    AboveMaximum { max: i64 },
}

/// The value a rule was read from, as the 422 reports it.
#[derive(Debug, Clone, Copy)]
enum RuleValue<'a> {
    /// The text a string rule checked, reported as a JSON string.
    Text(&'a str),
    /// The number a range rule checked, reported as a JSON number.
    Number(i64),
}

/// Records the issue `rule` answers for `field`, if it answers one.
///
/// The five kinds are `nul_character`, `string_too_long`, `string_too_short`,
/// `greater_than_equal` and `less_than_equal`, each at `query_loc(field)`. A
/// string rule records the NUL kind before the length kind, so text that holds a
/// NUL and is also too long reports the NUL first.
///
/// The length counts characters rather than bytes. A NUL is refused because a
/// PostgreSQL `text` column cannot store one, and one that reached the column
/// answered 500 after creating the Repo and Project rows. A `Rule` paired with
/// the wrong kind of value answers nothing.
fn record(issues: &mut Vec<ValidationIssue>, rule: Rule, field: &str, value: RuleValue<'_>) {
    let loc = query_loc(field);
    let issue = match (rule, &value) {
        (Rule::TooLong { max }, RuleValue::Text(text)) if text.chars().count() > max => Some(
            ValidationIssue::string_too_long(loc, JsonValue::from(*text), max),
        ),
        (Rule::TooShort { min }, RuleValue::Text(text)) if text.chars().count() < min => Some(
            ValidationIssue::string_too_short(loc, JsonValue::from(*text), min),
        ),
        (Rule::BelowMinimum { min }, RuleValue::Number(number)) if *number < min => Some(
            ValidationIssue::greater_than_equal(loc, JsonValue::from(*number), min),
        ),
        (Rule::AboveMaximum { max }, RuleValue::Number(number)) if *number > max => Some(
            ValidationIssue::less_than_equal(loc, JsonValue::from(*number), max),
        ),
        (Rule::NulCharacter, RuleValue::Text(text)) => {
            lax::refuse_nul(text, loc, issues);
            None
        }
        _ => None,
    };
    if let Some(issue) = issue {
        issues.push(issue);
    }
}

/// The path parameters of a Report route.
///
/// The field is named, so a path that is not an integer reports `loc`
/// `["path", "report_id"]`, naming the parameter rather than the whole path.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct ReportPath {
    /// The Report's id.
    pub report_id: i64,
}

/// The query parameters of `GET /api/reports`.
#[derive(Debug, Clone, Deserialize)]
pub struct ListQuery {
    /// The status to filter by, one of the three [`ReportStatus`] spellings.
    #[serde(default)]
    status: Option<String>,
    /// How many Reports to return.
    #[serde(
        default = "default_report_limit",
        deserialize_with = "flakeradar_core::dto::lax_int::value"
    )]
    limit: i64,
}

impl Validate for ListQuery {
    /// Checks the range `limit` allows.
    ///
    /// The `status` membership check is the handler's own, and answers a
    /// hand-written detail rather than a list of issues.
    fn validate(&self) -> ApiResult<()> {
        let mut issues = Issues::new();
        let value = RuleValue::Number(self.limit);
        record(&mut issues, Rule::BelowMinimum { min: 1 }, "limit", value);
        record(
            &mut issues,
            Rule::AboveMaximum {
                max: MAX_REPORT_LIMIT,
            },
            "limit",
            value,
        );
        issues.finish().map_err(ApiError::unprocessable)
    }
}

/// Accepts a JUnit XML report as a multipart upload or a raw body.
///
/// Only validation happens here: the Report is queued, and the processor turns
/// it into a Run later. A duplicate of a stored upload answers the stored
/// Report's id and status instead of queueing a second Run.
///
/// # Errors
///
/// Answers 400 for an empty body, for a `<testcase time>` that is not a number
/// and for a `ci_run_attempt` past the column's range, 413 for an upload over
/// [`MAX_REPORT_BYTES`], 422 for an unusable Repo, Project or root name and for
/// a body that is not a JUnit XML report, 401 without the token, and 500 when a
/// query fails.
#[utoipa::path(
    post,
    path = "/api/ingest",
    tag = "reports",
    params(
        ("x-api-key" = Option<String>, Header, description = "An API token secret"),
        ("repo" = String, Query, description = "The Repo's name, such as owner/name or group/subgroup/name"),
        ("project" = Option<String>, Query, description = "The Project's name; default when omitted"),
        ("root" = Option<String>, Query, description = "The Project root, repo-relative"),
        ("line_base" = Option<i64>, Query, description = "The runner's line numbering: 1 or 0"),
        ("commit_sha" = String, Query, description = "The commit the Report covers"),
        ("branch" = Option<String>, Query, description = "The branch the commit is on"),
        ("ci_run_id" = Option<String>, Query, description = "The CI provider's run id"),
        ("default_branch" = Option<String>, Query, description = "The Repo's Default branch"),
        ("ci_job_id" = Option<String>, Query, description = "The CI provider's Job id"),
        ("ci_run_attempt" = Option<i64>, Query, description = "Which attempt of the CI run this is, from 1 to 2147483647"),
        ("pipeline" = Option<String>, Query, description = "The Pipeline the Job belongs to"),
        ("forge_kind" = Option<String>, Query, description = "The Forge kind the upload names: github, gitlab or forgejo"),
        ("forge_address" = Option<String>, Query, description = "The Forge web base the upload names")
    ),
    responses(
        (status = 202, body = IngestAccepted),
        (status = 400, description = "Empty body, a testcase time that is not a number, or a ci_run_attempt past the column's range"),
        (status = 413, description = "The upload exceeds 20 MB"),
        (status = 422, description = "An unusable name, a bad Forge pair, or a body that is not JUnit XML")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn ingest(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<IngestQuery>,
    request: Request,
) -> RouteResult<Response> {
    let repo_name = normalize_repo(&query.repo).map_err(|error| identity_error(&error))?;
    let project_name =
        normalize_project(query.project.as_deref()).map_err(|error| identity_error(&error))?;
    let root = normalize_root(query.root.as_deref()).map_err(|error| identity_error(&error))?;
    auth.require_write_for(&state, "report.upload", None, &repo_name)
        .await?;
    spans::name_repo(&repo_name, Some(&project_name));
    let content = report_body(request).await?;
    if content.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "Empty report body").into());
    }
    if content.len() > MAX_REPORT_BYTES {
        return Err(
            ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "Report exceeds 20 MB limit").into(),
        );
    }
    let line_base = query.line_base;
    parse_report_body(content.clone(), line_base).await?;
    // The number `validate` already accepted, or nothing at all: a value past the
    // column's range is refused there, so this only picks the reading apart.
    let ci_run_attempt = accepted_ci_run_attempt(query.ci_run_attempt.as_ref());
    let upload_forge = accepted_upload_forge(&query);

    let now = state.clock().now();
    let candidate = NewJunitReport {
        // The accept names the Repo and Project, so the ids it stores are
        // resolved there; this row carries the attribution and the body only.
        project_id: 0,
        repo_id: 0,
        // The row takes the bytes as they are: the parse above borrowed them.
        body: content.to_vec(),
        commit_sha: query.commit_sha,
        branch: query.branch,
        ci_run_id: query.ci_run_id,
        root,
        line_base: Some(line_base_value(line_base)),
        ci_job_id: blank_to_none(query.ci_job_id),
        ci_run_attempt,
        pipeline: blank_to_none(query.pipeline),
        default_branch: blank_to_none(query.default_branch),
        trace_context: spans::current_traceparent(),
        upload_forge,
    };
    let answer = accept_junit_report(
        state.pool(),
        &auth.caller.scope,
        &auth.caller,
        auth.client_ip.as_deref(),
        &repo_name,
        &project_name,
        candidate,
        now,
    )
    .await?;
    Ok(accepted(answer))
}

/// The 202 every accepted upload answers with, and its body.
fn accepted(body: IngestAccepted) -> Response {
    (StatusCode::ACCEPTED, Json(body)).into_response()
}

/// The uploaded bytes: the `report` file of a multipart body, else the raw body.
///
/// The `Content-Type` decides, and nothing else: `application/x-www-form-urlencoded`
/// carries raw XML too, because that is curl's default for `--data-binary`.
/// The body stays a [`Bytes`] so the parse and the store copy it at most once.
async fn report_body(request: Request) -> Result<Bytes, ApiError> {
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map_or_default(str::to_owned);
    let bytes = Bytes::from_request(request, &())
        .await
        .map_err(|rejection| report_body_error(&rejection))?;
    if !content_type.starts_with("multipart/form-data") {
        return Ok(bytes);
    }
    // Finding the field reads the whole body, which can be 20 MiB, so it runs
    // on a blocking thread rather than on the one serving every other request.
    let found = tokio::task::spawn_blocking(move || {
        file_field(&bytes, &content_type, REPORT_FIELD).map(|found| found.map(<[u8]>::to_vec))
    })
    .await
    .map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The multipart scan did not finish: {error}"),
        )
    })?;
    match found {
        Ok(found) => Ok(found.map_or_else(Bytes::new, Bytes::from)),
        // A part whose headers are no headers is refused with this detail, which is
        // the text a client already reads.
        Err(MalformedHeaders) => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Invalid multipart data.",
        )),
    }
}

/// The 413 or 500 for an upload that could not be read.
///
/// The route's own limit is what a body over [`INGEST_BODY_LIMIT`] hits, so the
/// published "Report exceeds 20 MB limit" is the answer rather than Axum's generic
/// one.
fn report_body_error(rejection: &axum::extract::rejection::BytesRejection) -> ApiError {
    use axum::extract::rejection::{BytesRejection, FailedToBufferBody};

    match rejection {
        BytesRejection::FailedToBufferBody(FailedToBufferBody::LengthLimitError(_)) => {
            ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "Report exceeds 20 MB limit")
        }
        _ => ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Reading the report body failed: {rejection}"),
        ),
    }
}

/// Parses the upload off the request's thread, so a large report never blocks it.
///
/// Parsing is CPU-bound, so it runs in a blocking task rather than on an async
/// worker. A `<testcase time>` that is not a number answers 400, and every other
/// parse failure answers 422.
async fn parse_report_body(content: Bytes, line_base: i64) -> ApiResult<()> {
    let parsed = tokio::task::spawn_blocking(move || classify_report(&content, line_base))
        .await
        .map_err(|error| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("The report parser did not finish: {error}"),
            )
        })?;
    match parsed {
        Ok(_) => Ok(()),
        Err(error @ ParseError::InvalidTime { .. }) => {
            Err(ApiError::new(StatusCode::BAD_REQUEST, error.to_string()))
        }
        Err(error) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            error.to_string(),
        )),
    }
}

/// A query parameter's value with the surrounding whitespace trimmed, or `None`
/// when nothing is left.
///
/// An empty or whitespace-only value becomes NULL in the database, so a query
/// parameter left blank stores nothing rather than an empty string.
fn blank_to_none(value: Option<String>) -> Option<String> {
    value
        .map(|value| strip_wire_whitespace(&value).to_owned())
        .filter(|value| !value.is_empty())
}

/// A Caller with write Access, checked before a JSON upload body is read.
///
/// The Pipeline body names its Repo, so the Scope check waits for the parsed
/// body, but the Access level is known from the credential and is refused
/// before the server buffers a body that cannot be accepted.
pub(crate) struct WriteUpload(Auth);

impl FromRequestParts<AppState> for WriteUpload {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let auth = Auth::from_request_parts(parts, state).await?;
        if !auth.caller.access.can_write() {
            auth.record_denial(state, "report.upload", None, None).await;
            return Err(ApiError::new(StatusCode::FORBIDDEN, "Forbidden"));
        }
        Ok(Self(auth))
    }
}

/// Accepts one attempt of one Pipeline run as a JSON report.
///
/// The body already validated and normalized, so the stored body is canonical
/// and the processor can trust it. Pipeline Reports are never compared for
/// duplicates: a retried attempt is a second attempt, not the same one.
///
/// # Errors
///
/// Answers 422 for a body that breaks the payload's rules, 401 without the
/// token, and 500 when a query fails.
#[utoipa::path(
    post,
    path = "/api/ingest/pipeline",
    tag = "reports",
    params(("x-api-key" = Option<String>, Header, description = "An API token secret")),
    request_body = PipelineReportIn,
    responses(
        (status = 202, body = IngestAccepted),
        (status = 422, description = "The payload breaks one of its rules")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub(crate) async fn ingest_pipeline(
    State(state): State<AppState>,
    WriteUpload(auth): WriteUpload,
    ApiJson(payload): ApiJson<PipelineReportIn>,
) -> RouteResult<Response> {
    let repo_name = normalize_repo(&payload.repo).map_err(|error| identity_error(&error))?;
    auth.require_write_for(&state, "report.upload", None, &repo_name)
        .await?;
    spans::name_repo(&repo_name, None);
    let now = state.clock().now();
    // The stored body is the whole Report as canonical JSON, which is CPU work
    // proportional to a body that can be 20 MiB: it runs off the async worker, and
    // before the transaction opens so no connection is held while it runs.
    let (body, payload) = off_thread("The pipeline Report body", move || {
        Ok((pipeline_body(&payload), payload))
    })
    .await?;
    // The Repo and the Report are one unit of work, committed once by the accept:
    // a failed insert leaves no Repo behind.
    let report = NewPipelineReport {
        // The accept names the Repo, so it resolves the id this row is stored with.
        repo_id: 0,
        body,
        commit_sha: payload.commit_sha.clone(),
        branch: payload.branch.clone(),
        ci_run_id: payload.ci_run_id.clone().into_string(),
        ci_run_attempt: stored_ci_run_attempt(payload.ci_run_attempt),
        pipeline: Some(payload.pipeline.clone()),
        default_branch: payload.default_branch.clone(),
        trace_context: spans::current_traceparent(),
    };
    let answer = accept_pipeline_report(
        state.pool(),
        &auth.caller.scope,
        &auth.caller,
        auth.client_ip.as_deref(),
        &repo_name,
        report,
        now,
    )
    .await?;
    Ok(accepted(answer))
}

/// How many Reports are pending and how many failed.
///
/// # Errors
///
/// Answers 500 when the query fails.
#[utoipa::path(
    get,
    path = "/api/reports/summary",
    tag = "reports",
    responses((status = 200, body = ReportSummaryOut))
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn summary(
    State(state): State<AppState>,
    auth: Auth,
) -> RouteResult<Json<ReportSummaryOut>> {
    let out = report_summary(state.pool(), &auth.caller.scope).await?;
    audit::record_read(
        state.pool(),
        &auth.caller,
        None,
        "read.reports",
        state.clock().now(),
    )
    .await;
    Ok(Json(out))
}

/// The Report queue, newest first.
///
/// # Errors
///
/// Answers 422 for a `status` that is not one of [`ReportStatus`]'s spellings and for a
/// `limit` outside 1–200, and 500 when the query fails.
#[utoipa::path(
    get,
    path = "/api/reports",
    tag = "reports",
    params(
        ("status" = Option<String>, Query, description = "pending, processed or failed"),
        ("limit" = Option<i64>, Query, description = "How many Reports to return, 1-200")
    ),
    responses((status = 200, body = Vec<ReportOut>))
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn list_reports(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> RouteResult<Json<Vec<ReportOut>>> {
    if let Some(status) = &query.status
        && ReportStatus::from_wire(status).is_none()
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "status must be one of {}",
                ReportStatus::ALL.map(ReportStatus::as_str).join(", ")
            ),
        )
        .into());
    }
    let reports = report_queue(
        state.pool(),
        &auth.caller.scope,
        query.status.as_deref(),
        query.limit,
    )
    .await?;
    audit::record_read(
        state.pool(),
        &auth.caller,
        None,
        "read.reports",
        state.clock().now(),
    )
    .await;
    Ok(Json(reports))
}

/// One Report, by its id.
///
/// # Errors
///
/// Answers 404 for an id that names no Report, 422 for a path that is not an
/// integer, and 500 when the query fails.
#[utoipa::path(
    get,
    path = "/api/reports/{report_id}",
    tag = "reports",
    params(("report_id" = i64, Path, description = "The Report's id")),
    responses((status = 200, body = ReportOut), (status = 404, description = "Report not found"))
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn get_report(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<ReportPath>,
) -> RouteResult<Json<ReportOut>> {
    let stored = stored_report(state.pool(), &auth.caller.scope, path.report_id).await?;
    if let Some(stored) = stored {
        let out = stored.into_out()?;
        spans::name_repo(&out.repo, out.project.as_deref());
        audit::record_read(
            state.pool(),
            &auth.caller,
            Some(&out.repo),
            "read.reports",
            state.clock().now(),
        )
        .await;
        Ok(Json(out))
    } else {
        crate::refusals::deny_miss_on(
            &state,
            &auth.caller,
            auth.client_ip.as_deref(),
            "read.reports",
            audit::Target::Report,
            path.report_id,
        );
        Err(not_found())
    }
}

/// Puts a failed Report back in the queue with a fresh automatic-retry budget.
///
/// A manual retry is a human decision, so it works even when the automatic
/// retries are spent: `retry_count` goes back to 0.
///
/// # Errors
///
/// Answers 404 for an id that names no Report, 409 for a Report that has not
/// failed, 401 without the token, and 500 when a query fails.
#[utoipa::path(
    post,
    path = "/api/reports/{report_id}/retry",
    tag = "reports",
    params(
        ("x-api-key" = Option<String>, Header, description = "An API token secret"),
        ("report_id" = i64, Path, description = "The Report's id")
    ),
    responses(
        (status = 200, body = ReportOut),
        (status = 404, description = "Report not found"),
        (status = 409, description = "Only failed reports can be retried")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn retry_report(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<ReportPath>,
) -> RouteResult<Json<ReportOut>> {
    auth.require_write_level_for(
        &state,
        "report.retry",
        None,
        Some(&path.report_id.to_string()),
    )
    .await?;
    match retry_failed_report(
        state.pool(),
        &auth.caller.scope,
        &auth.caller,
        auth.client_ip.as_deref(),
        path.report_id,
        state.clock().now(),
    )
    .await?
    {
        RetryAnswer::Retried(stored) => {
            let out = stored.into_out()?;
            spans::name_repo(&out.repo, out.project.as_deref());
            Ok(Json(out))
        }
        RetryAnswer::NotFailed => {
            Err(ApiError::new(StatusCode::CONFLICT, "Only failed reports can be retried").into())
        }
        RetryAnswer::NotFound => {
            crate::refusals::deny_miss_on(
                &state,
                &auth.caller,
                auth.client_ip.as_deref(),
                "report.retry",
                audit::Target::Report,
                path.report_id,
            );
            Err(not_found())
        }
    }
}

/// Dismisses a failed Report by deleting it.
///
/// # Errors
///
/// Answers 404 for an id that names no Report, 409 for a Report that has not
/// failed, 401 without the token, and 500 when a query fails.
#[utoipa::path(
    delete,
    path = "/api/reports/{report_id}",
    tag = "reports",
    params(
        ("x-api-key" = Option<String>, Header, description = "An API token secret"),
        ("report_id" = i64, Path, description = "The Report's id")
    ),
    responses(
        (status = 204, description = "The Report is gone"),
        (status = 404, description = "Report not found"),
        (status = 409, description = "Only failed reports can be deleted")
    )
,
    security(("session" = []), ("api_token" = []), ("bearer" = []))
)]
pub async fn delete_report(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<ReportPath>,
) -> RouteResult<StatusCode> {
    auth.require_write_level_for(
        &state,
        "report.delete",
        None,
        Some(&path.report_id.to_string()),
    )
    .await?;
    match dismiss_failed_report(
        state.pool(),
        &auth.caller.scope,
        &auth.caller,
        auth.client_ip.as_deref(),
        path.report_id,
        state.clock().now(),
    )
    .await?
    {
        DismissAnswer::Dismissed => Ok(StatusCode::NO_CONTENT),
        DismissAnswer::NotFailed => {
            Err(ApiError::new(StatusCode::CONFLICT, "Only failed reports can be deleted").into())
        }
        DismissAnswer::NotFound => {
            crate::refusals::deny_miss_on(
                &state,
                &auth.caller,
                auth.client_ip.as_deref(),
                "report.delete",
                audit::Target::Report,
                path.report_id,
            );
            Err(not_found())
        }
    }
}

/// The 404 a Report route answers for an id that names no Report.
fn not_found() -> RouteError {
    ApiError::new(StatusCode::NOT_FOUND, "Report not found").into()
}
