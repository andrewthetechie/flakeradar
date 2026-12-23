//! A signed-in User's own account: password, 2FA, sessions and activity.
//!
//! Every route here needs a User session; an API token has no account.

// Rust guideline compliant 2026-07-21

use axum::extract::{DefaultBodyLimit, FromRequestParts, State};
use axum::http::StatusCode;
use axum::http::header::CACHE_CONTROL;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use flakeradar_core::account::{RecoveryCodesOut, SessionListOut, SessionOut, TotpStartOut};
use flakeradar_core::auth::{AuditEventListOut, AuditOutcome, Caller, validate_password};
use flakeradar_db::login::{self, Credentials};
use flakeradar_db::totp as totp_store;
use serde::Deserialize;
use serde_json::json;

use crate::app::AppState;
use crate::caller::Auth;
use crate::error::{ApiError, ApiResult, RouteError, RouteResult};
use crate::extract::SecretJson;
use crate::extract::{ApiPath, ApiQuery, Validate};
use crate::login_guard::{Key, Limit, Route};
use crate::routes::login::{BODY_LIMIT, Client, bounded, internal, record, throttle};
use crate::totp;

/// The page size the activity list defaults to.
const LIMIT_DEFAULT: i64 = 50;

/// The largest activity page.
const LIMIT_MAX: i64 = 200;

/// The account routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/account/password", post(change_password))
        .route("/api/account/totp/start", post(totp_start))
        .route("/api/account/totp/confirm", post(totp_confirm))
        .route("/api/account/totp/disable", post(totp_disable))
        .route("/api/account/sessions", get(sessions))
        .route("/api/account/sessions/{id}", delete(end_session))
        .route("/api/account/activity", get(activity))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

/// The User whose session the request carries.
#[derive(Debug, Clone)]
pub(crate) struct Signed {
    user_id: i64,
    caller: Caller,
    client_ip: Option<String>,
}

impl FromRequestParts<AppState> for Signed {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let auth = Auth::from_request_parts(parts, state).await?;
        match auth.caller.id {
            // Only a User signs in with a cookie, so the cookie says which kind.
            Some(user_id) if auth.via_cookie => Ok(Self {
                user_id,
                caller: auth.caller,
                client_ip: auth.client_ip,
            }),
            _ => Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "A User session is required",
            )),
        }
    }
}

/// A User whose current password matched, with the stored hash it matched.
struct Confirmed {
    user: Credentials,
    password_hash: String,
}

/// Checks the password a change asks for, under the login limits.
///
/// Answers the confirmed User and stored hash, or the response that refuses
/// the request.
async fn confirm_password(
    state: &AppState,
    signed: &Signed,
    password: String,
    action: &str,
) -> RouteResult<Result<Confirmed, Response>> {
    bounded(&password)?;
    let user = login::by_id(state.pool(), signed.user_id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "Authentication required"))?;
    let Some(password_hash) = user.password_hash.clone() else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "This User signs in through the identity provider",
        )
        .into());
    };
    let ip = signed.client_ip.as_deref();
    let name = flakeradar_db::auth::username_key(&user.username);
    for limit in [Limit::Address(ip), Limit::Pair(&name, ip)] {
        if let Some(response) =
            throttle(state, Route::Account, limit, &signed.caller, ip, action).await?
        {
            return Ok(Err(response));
        }
    }
    let matches = state
        .signin()
        .passwords
        .verify(password, Some(password_hash.clone()))
        .await?;
    if matches {
        return Ok(Ok(Confirmed {
            user,
            password_hash,
        }));
    }
    let now = state.clock().now();
    state.signin().guard.fail(Key::Address(ip), now);
    state.signin().guard.fail(Key::Username(&name), now);
    let detail = json!({ "reason": "wrong_password" });
    record(
        state,
        &signed.caller,
        ip,
        action,
        AuditOutcome::Failed,
        detail,
    )
    .await?;
    // 403, not 401: the session is good, so the page must not sign out.
    Ok(Err(ApiError::new(
        StatusCode::FORBIDDEN,
        "The current password is wrong",
    )
    .into_response()))
}

/// The body of `POST /api/account/password`.
#[derive(Deserialize)]
pub struct PasswordBody {
    current_password: String,
    new_password: String,
}

impl std::fmt::Debug for PasswordBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasswordBody").finish_non_exhaustive()
    }
}

/// Changes the User's password and ends their other sessions.
///
/// # Errors
///
/// Answers 422 for a password that breaks the policy or matches the current
/// one, 403 for a wrong current password, or a database failure.
#[utoipa::path(post, path = "/api/account/password", tag = "account", responses((status = 204, description = "Changed"), (status = 403, description = "The current password is wrong"), (status = 422, description = "The new password breaks the policy or matches the current one")),
    security(("session" = []))
)]
pub(crate) async fn change_password(
    State(state): State<AppState>,
    signed: Signed,
    client: Client,
    SecretJson(body): SecretJson<PasswordBody>,
) -> RouteResult<Response> {
    bounded(&body.new_password)?;
    validate_password(&body.new_password)
        .map_err(|error| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, error.to_string()))?;
    if body.new_password == body.current_password {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The new password must differ from the current password",
        )
        .into());
    }
    let Confirmed {
        user,
        password_hash: old_hash,
    } = match confirm_password(&state, &signed, body.current_password, "password.change").await? {
        Ok(confirmed) => confirmed,
        Err(response) => return Ok(response),
    };
    let hash = state.signin().passwords.hash(body.new_password).await?;
    let changed = login::change_password(
        state.pool(),
        user.user_id,
        &old_hash,
        &hash,
        client.cookie.as_deref().unwrap_or_default(),
        &signed.caller,
        signed.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    if !changed {
        return Err(ApiError::new(StatusCode::CONFLICT, "The password changed meanwhile").into());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The body of the two routes that ask for the password alone.
#[derive(Deserialize)]
pub struct CurrentPasswordBody {
    current_password: String,
}

impl std::fmt::Debug for CurrentPasswordBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CurrentPasswordBody")
            .finish_non_exhaustive()
    }
}

/// The 409 an enrollment gets when 2FA is already on.
fn already_on() -> RouteError {
    ApiError::new(StatusCode::CONFLICT, "2FA is already on").into()
}

/// Begins a 2FA enrollment with a new secret.
///
/// # Errors
///
/// Answers 409 when no key is configured or 2FA is already on, or a database
/// failure.
#[utoipa::path(post, path = "/api/account/totp/start", tag = "account", responses((status = 200, body = TotpStartOut), (status = 409, description = "2FA is not available or already on")),
    security(("session" = []))
)]
pub(crate) async fn totp_start(
    State(state): State<AppState>,
    signed: Signed,
    SecretJson(body): SecretJson<CurrentPasswordBody>,
) -> RouteResult<Response> {
    let Some(key) = &state.settings().totp_keys.current else {
        return Err(ApiError::new(StatusCode::CONFLICT, "2FA is not available").into());
    };
    let Confirmed { user, .. } =
        match confirm_password(&state, &signed, body.current_password, "totp.enable").await? {
            Ok(confirmed) => confirmed,
            Err(response) => return Ok(response),
        };
    let secret = totp::new_secret();
    let (sealed, enrollment) = totp::seal(key, user.user_id, &secret)
        .zip(totp::enrollment(&secret, &user.username))
        .ok_or_else(|| internal(&"a TOTP secret could not be prepared"))?;
    if !totp_store::start(state.pool(), &sealed, state.clock().now()).await? {
        return Err(already_on());
    }
    Ok((
        [(CACHE_CONTROL, "no-store")],
        Json(TotpStartOut {
            secret: enrollment.secret,
            otpauth_uri: enrollment.uri,
            qr_svg: enrollment.qr_svg,
        }),
    )
        .into_response())
}

/// The body of `POST /api/account/totp/confirm`.
#[derive(Deserialize)]
pub struct CodeBody {
    code: String,
}

impl std::fmt::Debug for CodeBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeBody").finish_non_exhaustive()
    }
}

/// Turns 2FA on once the User's app shows a right code.
///
/// # Errors
///
/// Answers 409 with no enrollment under way, or a database failure.
#[utoipa::path(post, path = "/api/account/totp/confirm", tag = "account", responses((status = 200, body = RecoveryCodesOut), (status = 403, description = "Wrong code"), (status = 409, description = "No enrollment under way")),
    security(("session" = []))
)]
pub(crate) async fn totp_confirm(
    State(state): State<AppState>,
    signed: Signed,
    client: Client,
    SecretJson(body): SecretJson<CodeBody>,
) -> RouteResult<Response> {
    let ip = signed.client_ip.as_deref();
    let address = Key::Address(ip);
    let name = flakeradar_db::auth::username_key(&signed.caller.name);
    let username = Key::Username(&name);
    for limit in [Limit::Address(ip), Limit::Pair(&name, ip)] {
        if let Some(response) = throttle(
            &state,
            Route::Account,
            limit,
            &signed.caller,
            ip,
            "totp.enable",
        )
        .await?
        {
            return Ok(response);
        }
    }
    let sealed = totp_store::find(state.pool(), signed.user_id).await?;
    let Some(sealed) = sealed else {
        return Err(ApiError::new(StatusCode::CONFLICT, "Start 2FA setup first").into());
    };
    if sealed.confirmed {
        return Err(already_on());
    }
    let Some(secret) = totp::open(&state.settings().totp_keys, &sealed) else {
        return Err(ApiError::new(StatusCode::CONFLICT, "Start 2FA setup first").into());
    };
    let now = state.clock().now();
    let Some(step) = totp::matching_step(&secret, &body.code, now.timestamp()) else {
        state.signin().guard.fail(address, now);
        state.signin().guard.fail(username, now);
        let detail = json!({ "reason": "wrong_code" });
        record(
            &state,
            &signed.caller,
            ip,
            "totp.enable",
            AuditOutcome::Failed,
            detail,
        )
        .await?;
        return Err(ApiError::new(StatusCode::FORBIDDEN, "Invalid code").into());
    };
    let codes = totp::recovery_codes();
    let hashes: Vec<String> = codes.iter().map(|code| totp::recovery_hash(code)).collect();
    if !totp_store::confirm(
        state.pool(),
        &sealed,
        totp_store::Confirmation {
            step,
            code_hashes: &hashes,
            keep_secret: client.cookie.as_deref().unwrap_or_default(),
        },
        &signed.caller,
        ip,
        now,
    )
    .await?
    {
        return Err(ApiError::new(StatusCode::CONFLICT, "Start 2FA setup again").into());
    }
    Ok((
        [(CACHE_CONTROL, "no-store")],
        Json(RecoveryCodesOut {
            recovery_codes: codes,
        }),
    )
        .into_response())
}

/// Turns the User's own 2FA off.
///
/// # Errors
///
/// Answers a database failure.
#[utoipa::path(post, path = "/api/account/totp/disable", tag = "account", responses((status = 204, description = "2FA is off"), (status = 403, description = "The current password is wrong")),
    security(("session" = []))
)]
pub(crate) async fn totp_disable(
    State(state): State<AppState>,
    signed: Signed,
    SecretJson(body): SecretJson<CurrentPasswordBody>,
) -> RouteResult<Response> {
    let Confirmed { user, .. } =
        match confirm_password(&state, &signed, body.current_password, "totp.disable").await? {
            Ok(confirmed) => confirmed,
            Err(response) => return Ok(response),
        };
    totp_store::disable(
        state.pool(),
        user.user_id,
        &signed.caller,
        signed.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Lists the User's live sessions.
///
/// # Errors
///
/// Answers a database failure.
#[utoipa::path(get, path = "/api/account/sessions", tag = "account", responses((status = 200, body = SessionListOut)),
    security(("session" = []))
)]
pub(crate) async fn sessions(
    State(state): State<AppState>,
    signed: Signed,
    client: Client,
) -> RouteResult<Json<SessionListOut>> {
    let current = match &client.cookie {
        Some(secret) => login::session_id(state.pool(), secret).await?,
        None => None,
    };
    let items = login::list_sessions(state.pool(), signed.user_id, state.clock().now())
        .await?
        .into_iter()
        .map(|row| SessionOut {
            current: Some(row.id) == current,
            id: row.id,
            created_at: row.created_at,
            last_seen_at: row.last_seen_at,
            ip: row.ip,
            user_agent: row.user_agent,
        })
        .collect();
    Ok(Json(SessionListOut { items }))
}

/// The path of one session.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct SessionPath {
    id: i64,
}

/// Ends one of the User's sessions.
///
/// # Errors
///
/// Answers 404 for a session that is not the User's, or a database failure.
#[utoipa::path(delete, path = "/api/account/sessions/{id}", tag = "account", params(("id" = i64, Path, description = "The session's id")), responses((status = 204, description = "Ended"), (status = 404, description = "Session not found")),
    security(("session" = []))
)]
pub(crate) async fn end_session(
    State(state): State<AppState>,
    signed: Signed,
    ApiPath(path): ApiPath<SessionPath>,
) -> RouteResult<StatusCode> {
    let ended = login::end_session(
        state.pool(),
        signed.user_id,
        path.id,
        &signed.caller,
        signed.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    if ended {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(RouteError::NotFound("Session not found".to_owned()))
    }
}

/// The paging of the activity list.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct ActivityQuery {
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    limit: Option<i64>,
    #[serde(default, deserialize_with = "flakeradar_core::dto::lax_int::optional")]
    offset: Option<i64>,
}

impl Validate for ActivityQuery {
    fn validate(&self) -> ApiResult<()> {
        if self
            .limit
            .is_some_and(|limit| !(1..=LIMIT_MAX).contains(&limit))
            || self.offset.is_some_and(|offset| offset < 0)
        {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("limit must be between 1 and {LIMIT_MAX} and offset 0 or more"),
            ));
        }
        Ok(())
    }
}

/// Lists the User's own logins and MCP connections.
///
/// # Errors
///
/// Answers a bad page or a database failure.
#[utoipa::path(get, path = "/api/account/activity", tag = "account", responses((status = 200, body = AuditEventListOut)),
    security(("session" = []))
)]
pub(crate) async fn activity(
    State(state): State<AppState>,
    signed: Signed,
    ApiQuery(query): ApiQuery<ActivityQuery>,
) -> RouteResult<Json<AuditEventListOut>> {
    let (items, total) = login::activity(
        state.pool(),
        signed.user_id,
        query.limit.unwrap_or(LIMIT_DEFAULT),
        query.offset.unwrap_or(0),
    )
    .await?;
    Ok(Json(AuditEventListOut { items, total }))
}
