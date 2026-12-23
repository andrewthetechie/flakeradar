//! The admin API for Users, API tokens and the Audit log.
//!
//! Every route here accepts an admin User session only. The writes and the Audit
//! entry they record commit in one transaction, so a change whose entry cannot be
//! written is refused and rolled back.

// Rust guideline compliant 2026-07-21

use axum::http::StatusCode;
use axum::routing::{get, post};
use chrono::{DateTime, NaiveDate, TimeZone as _, Utc};
use flakeradar_core::auth::{AccessLevel, AuditOutcome, CallerKind};
use flakeradar_db::audit::AuditFilter;
use serde::Deserialize;
use serde_json::{Map, Value};
use utoipa::ToSchema;

use crate::app::AppState;
use crate::caller::Auth;
use crate::error::{ApiError, RouteError, RouteResult};
use crate::extract::{ApiJson, ApiPath, ApiQuery, FromJsonObject, Validate, body_loc};

pub mod admin_audit;
pub mod admin_tokens;
pub mod admin_users;
pub mod group_mappings;

use admin_audit::{export_audit_csv, list_audit, list_audit_reads};
use admin_tokens::{
    create_token, get_token, list_tokens, revoke_token, rotate_token, update_token,
};
use admin_users::{
    cancel_user_link, create_user, create_user_link, delete_user, disable_user, enable_user,
    get_user, list_users, reset_password, reset_totp, update_user,
};
use group_mappings::{list_group_mappings, preview_group_mappings, save_group_mappings};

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
        .route(
            "/api/admin/users/{id}/link",
            post(create_user_link).delete(cancel_user_link),
        )
        .route("/api/admin/tokens", get(list_tokens).post(create_token))
        .route("/api/admin/tokens/{id}", get(get_token).patch(update_token))
        .route("/api/admin/tokens/{id}/rotate", post(rotate_token))
        .route("/api/admin/tokens/{id}/revoke", post(revoke_token))
        .route(
            "/api/admin/group-mappings",
            get(list_group_mappings).put(save_group_mappings),
        )
        .route(
            "/api/admin/group-mappings/preview",
            post(preview_group_mappings),
        )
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

/// The Audit filter parameters shared by the paged and CSV endpoints.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AuditFilters {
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

impl AuditFilters {
    /// Checks the filter values.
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

    /// Builds the filter these parameters describe.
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
}

/// The paged Audit query parameters.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AuditQuery {
    /// The shared Audit filters.
    #[serde(flatten)]
    pub filters: AuditFilters,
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
        self.filters.validate_filters()
    }
}

impl AuditQuery {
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
    /// The shared Audit filters.
    #[serde(flatten)]
    pub filters: AuditFilters,
}

impl Validate for CsvAuditQuery {
    fn validate(&self) -> crate::error::ApiResult<()> {
        self.filters.validate_filters()
    }
}

/// Parses an RFC 3339 instant or a `YYYY-MM-DD` day.
pub(super) fn parse_bound(text: &str, end_of_day: bool) -> Result<DateTime<Utc>, ApiError> {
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
#[derive(Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateUserBody {
    /// The username.
    pub username: String,
    /// The initial password; absent or null creates a federated User.
    #[serde(default)]
    pub password: Option<String>,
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
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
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

fn default_expiry_input() -> ExpiryInput {
    ExpiryInput::Default
}

impl<'de> Deserialize<'de> for ExpiryInput {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Option::<String>::deserialize(deserializer)? {
            None => Ok(Self::Never),
            Some(text) => DateTime::parse_from_rfc3339(text.trim())
                .map(|at| Self::At(at.with_timezone(&Utc)))
                .map_err(|_error| {
                    serde::de::Error::custom("expires_at must be an RFC 3339 timestamp or null")
                }),
        }
    }
}

/// The create token request body.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTokenBody {
    /// The token's name.
    pub name: String,
    /// What the token may do.
    pub access_level: AccessLevel,
    /// Whether the Scope covers every Repo.
    #[serde(default)]
    pub all_repos: bool,
    /// The Repo names in a limited Scope.
    #[serde(default)]
    pub repos: Vec<String>,
    /// The expiry the request asked for.
    #[serde(
        default = "default_expiry_input",
        deserialize_with = "deserialize_expires_at"
    )]
    pub expires_at: ExpiryInput,
}

fn deserialize_expires_at<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<ExpiryInput, D::Error> {
    ExpiryInput::deserialize(deserializer)
}

impl FromJsonObject for CreateTokenBody {
    fn from_object(object: &Map<String, Value>) -> crate::error::ApiResult<Self> {
        decode_object(object)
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::option_option,
    reason = "None leaves expiry unchanged while Some(None) removes it"
)]
struct RawPatchTokenBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    access_level: Option<AccessLevel>,
    #[serde(default)]
    all_repos: Option<bool>,
    #[serde(default)]
    repos: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_expiry")]
    expires_at: Option<Option<DateTime<Utc>>>,
}

#[expect(
    clippy::option_option,
    reason = "None leaves expiry unchanged while Some(None) removes it"
)]
fn deserialize_patch_expiry<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<DateTime<Utc>>>, D::Error> {
    match Option::<String>::deserialize(deserializer)? {
        None => Ok(Some(None)),
        Some(text) => DateTime::parse_from_rfc3339(text.trim())
            .map(|at| Some(Some(at.with_timezone(&Utc))))
            .map_err(|_error| {
                serde::de::Error::custom("expires_at must be an RFC 3339 timestamp or null")
            }),
    }
}

impl FromJsonObject for PatchTokenBody {
    fn from_object(object: &Map<String, Value>) -> crate::error::ApiResult<Self> {
        let raw: RawPatchTokenBody = decode_object(object)?;
        Ok(Self {
            name: raw.name,
            access_level: raw.access_level,
            all_repos: raw.all_repos,
            repos: raw.repos,
            expires_at: raw.expires_at,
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
        decode_object(object)
    }
}

/// Decodes an object into a serde type, naming the field on failure.
pub(super) fn decode_object<T: serde::de::DeserializeOwned>(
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

/// Requires an admin User session for one route, recording a denial.
async fn admin(
    state: &AppState,
    auth: &Auth,
    action: &'static str,
    target: Option<&str>,
) -> Result<(), ApiError> {
    auth.require_admin_session_for(state, action, target).await
}
