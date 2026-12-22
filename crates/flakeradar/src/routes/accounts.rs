//! The admin API for Users, API tokens and the Audit log.
//!
//! Every route here accepts an admin User session only. The writes and the Audit
//! entry they record commit in one transaction, so a change whose entry cannot be
//! written is refused and rolled back.

// Rust guideline compliant 2026-07-21

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{DateTime, NaiveDate, TimeZone as _, Utc};
use flakeradar_core::auth::{
    AccessLevel, ApiTokenCreatedOut, ApiTokenListOut, ApiTokenOut, AuditEventListOut, AuditOutcome,
    AuditReadListOut, CallerKind, UserListOut, UserOut,
};
use flakeradar_db::audit::{self, AuditFilter, AuditRecord};
use flakeradar_db::auth::{self, NewToken, NewUser, TokenPatch, UserPatch, default_token_expiry};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::app::AppState;
use crate::caller::Auth;
use crate::error::{ApiError, RouteResult};
use crate::extract::{ApiJson, ApiPath, ApiQuery, FromJsonObject, Validate, body_loc};

/// The largest page an admin list returns.
const ADMIN_LIMIT_MAX: i64 = 200;

/// The page size an admin list defaults to.
const ADMIN_LIMIT_DEFAULT: i64 = 50;

/// The admin routes for Users, API tokens and the Audit log.
pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/api/admin/users", get(list_users).post(create_user))
        .route(
            "/api/admin/users/{id}",
            get(get_user).patch(update_user).delete(delete_user),
        )
        .route("/api/admin/users/{id}/disable", post(disable_user))
        .route("/api/admin/users/{id}/enable", post(enable_user))
        .route("/api/admin/users/{id}/password", post(reset_password))
        .route("/api/admin/users/{id}/totp/reset", post(reset_totp))
        .route("/api/admin/tokens", get(list_tokens).post(create_token))
        .route("/api/admin/tokens/{id}", get(get_token).patch(update_token))
        .route("/api/admin/tokens/{id}/rotate", post(rotate_token))
        .route("/api/admin/tokens/{id}/revoke", post(revoke_token))
        .route("/api/admin/audit", get(list_audit))
        .route("/api/admin/audit/reads", get(list_audit_reads))
        .route("/api/admin/audit.csv", get(export_audit_csv))
}

/// The path parameter naming one User or token.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct AdminIdPath {
    /// The User's or token's id.
    pub id: i64,
}

/// The `limit` and `offset` pair a list takes.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct PageQuery {
    /// How many rows to return.
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    pub limit: Option<i64>,
    /// How many rows to skip.
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    pub offset: Option<i64>,
}

impl PageQuery {
    /// The limit and offset the query names, after the defaults.
    fn bounds(&self) -> (i64, i64) {
        (
            self.limit.unwrap_or(ADMIN_LIMIT_DEFAULT),
            self.offset.unwrap_or(0),
        )
    }
}

impl Validate for PageQuery {
    fn validate(&self) -> crate::error::ApiResult<()> {
        if let Some(limit) = self.limit
            && !(1..=ADMIN_LIMIT_MAX).contains(&limit)
        {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("limit must be between 1 and {ADMIN_LIMIT_MAX}"),
            ));
        }
        if let Some(offset) = self.offset
            && offset < 0
        {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "offset must be 0 or more",
            ));
        }
        Ok(())
    }
}

/// The Audit query parameters.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AuditQuery {
    /// Filter by Caller kind.
    #[serde(default)]
    pub caller_kind: Option<String>,
    /// Filter by Caller id.
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    pub caller_id: Option<i64>,
    /// Filter by Repo name.
    #[serde(default)]
    pub repo: Option<String>,
    /// Filter by action.
    #[serde(default)]
    pub action: Option<String>,
    /// Filter by outcome.
    #[serde(default)]
    pub outcome: Option<String>,
    /// Filter from this instant or day.
    #[serde(default)]
    pub from: Option<String>,
    /// Filter through this instant or day.
    #[serde(default)]
    pub to: Option<String>,
    /// Page size.
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    pub limit: Option<i64>,
    /// Page offset.
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    pub offset: Option<i64>,
}

impl Validate for AuditQuery {
    fn validate(&self) -> crate::error::ApiResult<()> {
        let page = PageQuery {
            limit: self.limit,
            offset: self.offset,
        };
        page.validate()?;
        self.validate_filters()
    }
}

impl AuditQuery {
    /// Checks the filter values shared with the CSV export.
    fn validate_filters(&self) -> crate::error::ApiResult<()> {
        if let Some(kind) = &self.caller_kind
            && CallerKind::from_wire(kind).is_none()
        {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "caller_kind must be one of user, api_token, cli, system or anonymous",
            ));
        }
        if let Some(outcome) = &self.outcome
            && AuditOutcome::from_wire(outcome).is_none()
        {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "outcome must be one of ok, denied or failed",
            ));
        }
        Ok(())
    }

    /// Builds the filter this query describes.
    fn filter(&self) -> Result<AuditFilter, ApiError> {
        Ok(AuditFilter {
            caller_kind: self.caller_kind.as_deref().and_then(CallerKind::from_wire),
            caller_id: self.caller_id,
            repo: self.repo.clone(),
            action: self.action.clone(),
            outcome: self.outcome.as_deref().and_then(AuditOutcome::from_wire),
            from: self
                .from
                .as_deref()
                .map(|text| parse_bound(text, false))
                .transpose()?,
            to: self
                .to
                .as_deref()
                .map(|text| parse_bound(text, true))
                .transpose()?,
        })
    }

    /// The page bounds the query names.
    fn bounds(&self) -> (i64, i64) {
        (
            self.limit.unwrap_or(ADMIN_LIMIT_DEFAULT),
            self.offset.unwrap_or(0),
        )
    }
}

/// The Audit CSV query: the filters only, because CSV ignores paging.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CsvAuditQuery {
    /// Filter by Caller kind.
    #[serde(default)]
    pub caller_kind: Option<String>,
    /// Filter by Caller id.
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    pub caller_id: Option<i64>,
    /// Filter by Repo name.
    #[serde(default)]
    pub repo: Option<String>,
    /// Filter by action.
    #[serde(default)]
    pub action: Option<String>,
    /// Filter by outcome.
    #[serde(default)]
    pub outcome: Option<String>,
    /// Filter from this instant or day.
    #[serde(default)]
    pub from: Option<String>,
    /// Filter through this instant or day.
    #[serde(default)]
    pub to: Option<String>,
}

impl Validate for CsvAuditQuery {
    fn validate(&self) -> crate::error::ApiResult<()> {
        let query = AuditQuery {
            caller_kind: self.caller_kind.clone(),
            caller_id: self.caller_id,
            repo: self.repo.clone(),
            action: self.action.clone(),
            outcome: self.outcome.clone(),
            from: self.from.clone(),
            to: self.to.clone(),
            limit: None,
            offset: None,
        };
        query.validate_filters()
    }
}

impl CsvAuditQuery {
    /// Builds the filter these query parameters describe.
    fn filter(&self) -> Result<AuditFilter, ApiError> {
        AuditQuery {
            caller_kind: self.caller_kind.clone(),
            caller_id: self.caller_id,
            repo: self.repo.clone(),
            action: self.action.clone(),
            outcome: self.outcome.clone(),
            from: self.from.clone(),
            to: self.to.clone(),
            limit: None,
            offset: None,
        }
        .filter()
    }
}

/// Parses an RFC 3339 instant or a `YYYY-MM-DD` day.
fn parse_bound(text: &str, end_of_day: bool) -> Result<DateTime<Utc>, ApiError> {
    let text = text.trim();
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Ok(parsed.with_timezone(&Utc));
    }
    let Ok(day) = NaiveDate::parse_from_str(text, "%Y-%m-%d") else {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "from and to must be an RFC 3339 instant or YYYY-MM-DD",
        ));
    };
    if end_of_day {
        let next = day.succ_opt().unwrap_or(day);
        let midnight = next
            .and_hms_opt(0, 0, 0)
            .ok_or_else(|| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "bad date"))?;
        Ok(Utc.from_utc_datetime(&midnight) - chrono::Duration::nanoseconds(1))
    } else {
        let midnight = day
            .and_hms_opt(0, 0, 0)
            .ok_or_else(|| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "bad date"))?;
        Ok(Utc.from_utc_datetime(&midnight))
    }
}

/// The create User request body.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateUserBody {
    /// The username.
    pub username: String,
    /// The initial password.
    pub password: String,
    /// The Access level.
    pub access_level: AccessLevel,
    /// Whether the Scope covers every Repo.
    #[serde(default)]
    pub all_repos: bool,
    /// The Repo names in a limited Scope.
    #[serde(default)]
    pub repos: Vec<String>,
}

impl std::fmt::Debug for CreateUserBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateUserBody")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("access_level", &self.access_level)
            .field("all_repos", &self.all_repos)
            .field("repos", &self.repos)
            .finish()
    }
}

impl FromJsonObject for CreateUserBody {
    fn from_object(object: &Map<String, Value>) -> crate::error::ApiResult<Self> {
        decode_object(object)
    }
}

/// The PATCH User request body.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchUserBody {
    /// A new Access level.
    #[serde(default)]
    pub access_level: Option<AccessLevel>,
    /// A new all-Repos flag.
    #[serde(default)]
    pub all_repos: Option<bool>,
    /// A replacement Repo list.
    #[serde(default)]
    pub repos: Option<Vec<String>>,
}

impl FromJsonObject for PatchUserBody {
    fn from_object(object: &Map<String, Value>) -> crate::error::ApiResult<Self> {
        decode_object(object)
    }
}

/// The admin password reset body.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResetPasswordBody {
    /// The new temporary password.
    pub new_password: String,
}

impl std::fmt::Debug for ResetPasswordBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResetPasswordBody")
            .field("new_password", &"<redacted>")
            .finish()
    }
}

impl FromJsonObject for ResetPasswordBody {
    fn from_object(object: &Map<String, Value>) -> crate::error::ApiResult<Self> {
        decode_object(object)
    }
}

/// What a create token request said about expiry.
#[derive(Debug, Clone)]
pub enum ExpiryInput {
    /// Omitted: the one-year default.
    Default,
    /// Explicit null: never expires.
    Never,
    /// A chosen instant.
    At(DateTime<Utc>),
}

/// The create token request body.
#[derive(Debug, Clone)]
pub struct CreateTokenBody {
    /// The token's name.
    pub name: String,
    /// What the token may do.
    pub access_level: AccessLevel,
    /// Whether the Scope covers every Repo.
    pub all_repos: bool,
    /// The Repo names in a limited Scope.
    pub repos: Vec<String>,
    /// The expiry the request asked for.
    pub expires_at: ExpiryInput,
}

impl FromJsonObject for CreateTokenBody {
    fn from_object(object: &Map<String, Value>) -> crate::error::ApiResult<Self> {
        let name = require_string(object, "name")?;
        let access_level = require_access(object, "access_level")?;
        let all_repos = optional_bool(object, "all_repos")?.unwrap_or(false);
        let repos = optional_string_list(object, "repos")?.unwrap_or_default();
        let expires_at = match object.get("expires_at") {
            None => ExpiryInput::Default,
            Some(Value::Null) => ExpiryInput::Never,
            Some(Value::String(text)) => ExpiryInput::At(parse_instant(text)?),
            Some(_) => {
                return Err(invalid_body(
                    "expires_at must be an RFC 3339 timestamp or null",
                ));
            }
        };
        Ok(Self {
            name,
            access_level,
            all_repos,
            repos,
            expires_at,
        })
    }
}

/// The PATCH token request body.
#[derive(Debug, Clone, Default)]
pub struct PatchTokenBody {
    /// A new name.
    pub name: Option<String>,
    /// A new Access level.
    pub access_level: Option<AccessLevel>,
    /// A new all-Repos flag.
    pub all_repos: Option<bool>,
    /// A replacement Repo list.
    pub repos: Option<Vec<String>>,
    /// `None` leaves expiry unchanged; `Some(None)` never expires.
    pub expires_at: Option<Option<DateTime<Utc>>>,
}

impl FromJsonObject for PatchTokenBody {
    fn from_object(object: &Map<String, Value>) -> crate::error::ApiResult<Self> {
        let name = optional_string(object, "name")?;
        let access_level = match object.get("access_level") {
            None => None,
            Some(value) => Some(parse_access(value)?),
        };
        let all_repos = optional_bool(object, "all_repos")?;
        let repos = optional_string_list(object, "repos")?;
        let expires_at = match object.get("expires_at") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(text)) => Some(Some(parse_instant(text)?)),
            Some(_) => {
                return Err(invalid_body(
                    "expires_at must be an RFC 3339 timestamp or null",
                ));
            }
        };
        Ok(Self {
            name,
            access_level,
            all_repos,
            repos,
            expires_at,
        })
    }
}

/// The rotate token request body.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RotateTokenBody {
    /// How many seconds the old secret remains valid.
    #[serde(default)]
    pub overlap_seconds: Option<i64>,
}

impl FromJsonObject for RotateTokenBody {
    fn from_object(object: &Map<String, Value>) -> crate::error::ApiResult<Self> {
        let overlap_seconds = match object.get("overlap_seconds") {
            None => None,
            Some(Value::Number(number)) => Some(
                number
                    .as_i64()
                    .ok_or_else(|| invalid_body("overlap_seconds must be an integer"))?,
            ),
            Some(Value::String(text)) => Some(
                text.parse::<i64>()
                    .map_err(|_error| invalid_body("overlap_seconds must be an integer"))?,
            ),
            Some(_) => return Err(invalid_body("overlap_seconds must be an integer")),
        };
        Ok(Self { overlap_seconds })
    }
}

/// Decodes an object into a serde type, naming the field on failure.
fn decode_object<T: serde::de::DeserializeOwned>(
    object: &Map<String, Value>,
) -> crate::error::ApiResult<T> {
    serde_json::from_value(Value::Object(object.clone()))
        .map_err(|error| invalid_body(&error.to_string()))
}

/// The 422 a malformed admin body answers with.
fn invalid_body(message: &str) -> ApiError {
    let loc = body_loc("body");
    ApiError::unprocessable(vec![flakeradar_core::dto::ValidationIssue {
        r#type: "value_error".to_owned(),
        loc,
        msg: message.to_owned(),
        input: None,
        ctx: None,
    }])
}

/// One required string field.
fn require_string(object: &Map<String, Value>, field: &str) -> Result<String, ApiError> {
    match object.get(field) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(invalid_body(&format!("{field} must be a string"))),
        None => Err(invalid_body(&format!("{field} is required"))),
    }
}

/// One optional string field.
fn optional_string(object: &Map<String, Value>, field: &str) -> Result<Option<String>, ApiError> {
    match object.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(invalid_body(&format!("{field} must be a string"))),
    }
}

/// One optional boolean field.
fn optional_bool(object: &Map<String, Value>, field: &str) -> Result<Option<bool>, ApiError> {
    match object.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(invalid_body(&format!("{field} must be a boolean"))),
    }
}

/// One optional list of strings.
fn optional_string_list(
    object: &Map<String, Value>,
    field: &str,
) -> Result<Option<Vec<String>>, ApiError> {
    match object.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => Ok(text.clone()),
                _ => Err(invalid_body(&format!("{field} must be a list of strings"))),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(invalid_body(&format!("{field} must be a list of strings"))),
    }
}

/// One required Access level field.
fn require_access(object: &Map<String, Value>, field: &str) -> Result<AccessLevel, ApiError> {
    match object.get(field) {
        Some(value) => parse_access(value),
        None => Err(invalid_body(&format!("{field} is required"))),
    }
}

/// Parses one Access level value.
fn parse_access(value: &Value) -> Result<AccessLevel, ApiError> {
    let Value::String(text) = value else {
        return Err(invalid_body("access_level must be read, write or admin"));
    };
    AccessLevel::from_wire(text)
        .ok_or_else(|| invalid_body("access_level must be read, write or admin"))
}

/// Parses one RFC 3339 instant.
fn parse_instant(text: &str) -> Result<DateTime<Utc>, ApiError> {
    DateTime::parse_from_rfc3339(text.trim())
        .map(|at| at.with_timezone(&Utc))
        .map_err(|_error| invalid_body("expires_at must be an RFC 3339 timestamp or null"))
}

/// Requires an admin User session for one route, recording a denial.
async fn admin(
    state: &AppState,
    auth: &Auth,
    action: &str,
    target: Option<&str>,
) -> Result<(), ApiError> {
    auth.require_admin_session_for(state, action, target).await
}

/// Lists Users.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/users", tag = "admin", responses((status = 200, body = UserListOut)))]
pub async fn list_users(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(page): ApiQuery<PageQuery>,
) -> RouteResult<Json<UserListOut>> {
    admin(&state, &auth, "user.update", None).await?;
    let (limit, offset) = page.bounds();
    let (items, total) = auth::list_users(state.pool(), limit, offset).await?;
    Ok(Json(UserListOut { items, total }))
}

/// Creates a User.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/users", tag = "admin", responses((status = 201, body = UserOut), (status = 409, description = "Username exists")))]
pub async fn create_user(
    State(state): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<CreateUserBody>,
) -> RouteResult<(StatusCode, Json<UserOut>)> {
    admin(&state, &auth, "user.create", None).await?;
    let new = NewUser {
        username: body.username,
        password: body.password,
        access_level: body.access_level,
        all_repos: body.all_repos,
        repos: body.repos,
        must_change_password: true,
        created_by: auth.caller.name.clone(),
    };
    let user = auth::create_user(
        state.pool(),
        &new,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(user)))
}

/// Reads one User.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/users/{id}", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 200, body = UserOut), (status = 404, description = "User not found")))]
pub async fn get_user(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
) -> RouteResult<Json<UserOut>> {
    admin(&state, &auth, "user.update", Some(&path.id.to_string())).await?;
    match auth::get_user(state.pool(), path.id).await? {
        Some(user) => Ok(Json(user)),
        None => Err(RouteError::NotFound("User not found".to_owned())),
    }
}

use crate::error::RouteError;

/// Updates a User.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(patch, path = "/api/admin/users/{id}", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 200, body = UserOut), (status = 404, description = "User not found"), (status = 409, description = "Last active admin")))]
pub async fn update_user(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
    ApiJson(body): ApiJson<PatchUserBody>,
) -> RouteResult<Json<UserOut>> {
    admin(&state, &auth, "user.update", Some(&path.id.to_string())).await?;
    let change = UserPatch {
        access_level: body.access_level,
        all_repos: body.all_repos,
        repos: body.repos,
    };
    let user = auth::update_user(
        state.pool(),
        path.id,
        &change,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok(Json(user))
}

/// Deletes a User.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(delete, path = "/api/admin/users/{id}", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 204, description = "Deleted"), (status = 409, description = "Last active admin")))]
pub async fn delete_user(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
) -> RouteResult<StatusCode> {
    admin(&state, &auth, "user.delete", Some(&path.id.to_string())).await?;
    auth::delete_user(
        state.pool(),
        path.id,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Disables a User.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/users/{id}/disable", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 200, body = UserOut), (status = 409, description = "Last active admin")))]
pub async fn disable_user(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
) -> RouteResult<Json<UserOut>> {
    admin(&state, &auth, "user.disable", Some(&path.id.to_string())).await?;
    let user = auth::disable_user(
        state.pool(),
        path.id,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok(Json(user))
}

/// Enables a User.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/users/{id}/enable", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 200, body = UserOut)))]
pub async fn enable_user(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
) -> RouteResult<Json<UserOut>> {
    admin(&state, &auth, "user.enable", Some(&path.id.to_string())).await?;
    let user = auth::enable_user(
        state.pool(),
        path.id,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok(Json(user))
}

/// Resets a User's password.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/users/{id}/password", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 204, description = "Password reset")))]
pub async fn reset_password(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
    ApiJson(body): ApiJson<ResetPasswordBody>,
) -> RouteResult<StatusCode> {
    admin(&state, &auth, "password.reset", Some(&path.id.to_string())).await?;
    auth::set_password(
        state.pool(),
        path.id,
        &body.new_password,
        true,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Clears a User's second factor.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/users/{id}/totp/reset", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 204, description = "Second factor cleared")))]
pub async fn reset_totp(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
) -> RouteResult<StatusCode> {
    admin(&state, &auth, "totp.disable", Some(&path.id.to_string())).await?;
    if auth::get_user(state.pool(), path.id).await?.is_none() {
        return Err(RouteError::NotFound("User not found".to_owned()));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Lists API tokens.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/tokens", tag = "admin", responses((status = 200, body = ApiTokenListOut)))]
pub async fn list_tokens(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(page): ApiQuery<PageQuery>,
) -> RouteResult<Json<ApiTokenListOut>> {
    admin(&state, &auth, "token.update", None).await?;
    let (limit, offset) = page.bounds();
    let (items, total) =
        auth::list_tokens(state.pool(), limit, offset, state.clock().now()).await?;
    Ok(Json(ApiTokenListOut { items, total }))
}

/// Creates an API token and returns its secret once.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/tokens", tag = "admin", responses((status = 201, body = ApiTokenCreatedOut)))]
pub async fn create_token(
    State(state): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<CreateTokenBody>,
) -> RouteResult<(StatusCode, Json<ApiTokenCreatedOut>)> {
    admin(&state, &auth, "token.create", None).await?;
    let now = state.clock().now();
    let expires_at = match body.expires_at {
        ExpiryInput::Default => Some(default_token_expiry(now)),
        ExpiryInput::Never => None,
        ExpiryInput::At(at) => Some(at),
    };
    let new = NewToken {
        name: body.name,
        access_level: body.access_level,
        all_repos: body.all_repos,
        repos: body.repos,
        expires_at,
    };
    let created = auth::create_token(
        state.pool(),
        &new,
        &auth.caller,
        auth.client_ip.as_deref(),
        now,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// Reads one API token.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/tokens/{id}", tag = "admin", params(("id" = i64, Path, description = "The token's id")), responses((status = 200, body = ApiTokenOut), (status = 404, description = "Token not found")))]
pub async fn get_token(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
) -> RouteResult<Json<ApiTokenOut>> {
    admin(&state, &auth, "token.update", Some(&path.id.to_string())).await?;
    match auth::get_token(state.pool(), path.id, state.clock().now()).await? {
        Some(token) => Ok(Json(token)),
        None => Err(RouteError::NotFound("Token not found".to_owned())),
    }
}

/// Updates an API token.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(patch, path = "/api/admin/tokens/{id}", tag = "admin", params(("id" = i64, Path, description = "The token's id")), responses((status = 200, body = ApiTokenOut), (status = 404, description = "Token not found")))]
pub async fn update_token(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
    ApiJson(body): ApiJson<PatchTokenBody>,
) -> RouteResult<Json<ApiTokenOut>> {
    admin(&state, &auth, "token.update", Some(&path.id.to_string())).await?;
    let change = TokenPatch {
        name: body.name,
        access_level: body.access_level,
        all_repos: body.all_repos,
        repos: body.repos,
        expires_at: body.expires_at,
    };
    let token = auth::update_token(
        state.pool(),
        path.id,
        &change,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok(Json(token))
}

/// Rotates an API token and returns the new secret once.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/tokens/{id}/rotate", tag = "admin", params(("id" = i64, Path, description = "The token's id")), responses((status = 200, body = ApiTokenCreatedOut), (status = 404, description = "Token not found")))]
pub async fn rotate_token(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
    ApiJson(body): ApiJson<RotateTokenBody>,
) -> RouteResult<Json<ApiTokenCreatedOut>> {
    admin(&state, &auth, "token.rotate", Some(&path.id.to_string())).await?;
    let overlap = body.overlap_seconds.unwrap_or(86_400);
    if !(0..=auth::ROTATION_OVERLAP_MAX_SECONDS).contains(&overlap) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "overlap_seconds must be between 0 and {}",
                auth::ROTATION_OVERLAP_MAX_SECONDS
            ),
        )
        .into());
    }
    let rotated = auth::rotate_token(
        state.pool(),
        path.id,
        overlap,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok(Json(rotated))
}

/// Revokes an API token.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/tokens/{id}/revoke", tag = "admin", params(("id" = i64, Path, description = "The token's id")), responses((status = 204, description = "Revoked")))]
pub async fn revoke_token(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
) -> RouteResult<StatusCode> {
    admin(&state, &auth, "token.revoke", Some(&path.id.to_string())).await?;
    auth::revoke_token(
        state.pool(),
        path.id,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Lists Audit entries.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/audit", tag = "admin", responses((status = 200, body = AuditEventListOut)))]
pub async fn list_audit(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<AuditQuery>,
) -> RouteResult<Json<AuditEventListOut>> {
    admin(&state, &auth, "audit.export", None).await?;
    let filter = query.filter()?;
    let (limit, offset) = query.bounds();
    let (items, total) = audit::list_events(state.pool(), &filter, limit, offset).await?;
    Ok(Json(AuditEventListOut { items, total }))
}

/// Lists daily read counts.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/audit/reads", tag = "admin", responses((status = 200, body = AuditReadListOut)))]
pub async fn list_audit_reads(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<AuditQuery>,
) -> RouteResult<Json<AuditReadListOut>> {
    admin(&state, &auth, "audit.export", None).await?;
    let filter = query.filter()?;
    let (limit, offset) = query.bounds();
    let (items, total) = audit::list_reads(state.pool(), &filter, limit, offset).await?;
    Ok(Json(AuditReadListOut { items, total }))
}

/// Exports Audit entries as CSV with spreadsheet formula cells escaped.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/audit.csv", tag = "admin", responses((status = 200, body = String, content_type = "text/csv")))]
pub async fn export_audit_csv(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<CsvAuditQuery>,
) -> RouteResult<Response> {
    admin(&state, &auth, "audit.export", None).await?;
    let filter = query.filter()?;
    audit::record(
        state.pool(),
        AuditRecord {
            caller: &auth.caller,
            ip: auth.client_ip.as_deref(),
            action: "audit.export",
            repo: filter.repo.as_deref(),
            target: None,
            outcome: AuditOutcome::Ok,
            detail: None,
            at: state.clock().now(),
        },
    )
    .await?;
    let initial = CsvState {
        pool: state.pool().clone(),
        filter,
        after: None,
        first: true,
        done: false,
    };
    let stream = futures_util::stream::unfold(initial, |mut csv| async move {
        if csv.done {
            return None;
        }
        let mut out = String::new();
        if csv.first {
            out.push_str(
                "id,at,caller_kind,caller_id,caller_name,client_name,secret_id,action,repo,target,outcome,ip,detail\n",
            );
            csv.first = false;
        }
        let batch = match audit::list_events_batch(&csv.pool, &csv.filter, csv.after, 500).await {
            Ok(batch) => batch,
            Err(error) => {
                csv.done = true;
                return Some((Err(std::io::Error::other(error.to_string())), csv));
            }
        };
        if batch.is_empty() {
            csv.done = true;
        } else {
            if let Some(last) = batch.last() {
                csv.after = Some((last.at, last.id));
            }
            if batch.len() < 500 {
                csv.done = true;
            }
            for item in batch {
                out.push_str(&csv_row(&item));
            }
        }
        Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(out)), csv))
    });
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"audit.csv\"",
            ),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

/// The paging state of the Audit CSV stream.
struct CsvState {
    pool: sea_orm::DatabaseConnection,
    filter: AuditFilter,
    after: Option<(DateTime<Utc>, i64)>,
    first: bool,
    done: bool,
}

/// One Audit entry as a CSV line.
fn csv_row(item: &flakeradar_core::auth::AuditEventOut) -> String {
    let cells = [
        item.id.to_string(),
        item.at.to_rfc3339(),
        item.caller_kind.as_str().to_owned(),
        item.caller_id.map_or_default(|id| id.to_string()),
        item.caller_name.clone(),
        item.client_name.clone().unwrap_or_default(),
        item.secret_id.map_or_default(|id| id.to_string()),
        item.action.clone(),
        item.repo.clone().unwrap_or_default(),
        item.target.clone().unwrap_or_default(),
        item.outcome.as_str().to_owned(),
        item.ip.clone().unwrap_or_default(),
        item.detail
            .clone()
            .map_or_default(|detail| detail.to_string()),
    ];
    let line: Vec<String> = cells.iter().map(|cell| csv_cell(cell)).collect();
    format!("{}\n", line.join(","))
}

/// One CSV cell, quoted and with a leading formula character escaped.
fn csv_cell(text: &str) -> String {
    let escaped = if text.starts_with(['=', '+', '-', '@']) {
        format!("'{text}")
    } else {
        text.to_owned()
    };
    if escaped.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", escaped.replace('"', "\"\""))
    } else {
        escaped
    }
}

#[cfg(test)]
mod tests {
    use super::{csv_cell, parse_bound};

    #[test]
    fn a_formula_cell_is_prefixed_with_an_apostrophe() {
        assert_eq!(csv_cell("=cmd"), "'=cmd");
        assert_eq!(csv_cell("+1"), "'+1");
        assert_eq!(csv_cell("-1"), "'-1");
        assert_eq!(csv_cell("@x"), "'@x");
        assert_eq!(csv_cell("plain"), "plain");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn a_day_bound_covers_the_whole_day() {
        let start = parse_bound("2026-07-21", false).expect("a day");
        let end = parse_bound("2026-07-21", true).expect("a day");
        assert_eq!(start.to_rfc3339(), "2026-07-21T00:00:00+00:00");
        assert!(end > start);
        let _ = parse_bound("nope", false).expect_err("a bad bound is refused");
    }
}
