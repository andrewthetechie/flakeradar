//! Admin API token routes.

// Rust guideline compliant 2026-07-21

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;

use flakeradar_core::auth::{ApiTokenCreatedOut, ApiTokenListOut, ApiTokenOut};
use flakeradar_db::auth::{self, NewToken, TokenPatch, default_token_expiry};

use super::{
    AdminIdPath, ApiError, ApiJson, ApiPath, ApiQuery, AppState, Auth, CreateTokenBody,
    ExpiryInput, PageQuery, PatchTokenBody, RotateTokenBody, RouteError, RouteResult, admin,
};

/// Lists API tokens.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/tokens", tag = "admin", responses((status = 200, body = ApiTokenListOut)),
    security(("session" = []))
)]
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
/// A `repos` list without `all_repos` narrows the Scope. A non-empty `repos`
/// list with `all_repos` true answers 422.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/tokens", tag = "admin", responses((status = 201, body = ApiTokenCreatedOut), (status = 422, description = "A field breaks its rule or all_repos and repos contradict")),
    security(("session" = []))
)]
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
#[utoipa::path(get, path = "/api/admin/tokens/{id}", tag = "admin", params(("id" = i64, Path, description = "The token's id")), responses((status = 200, body = ApiTokenOut), (status = 404, description = "Token not found")),
    security(("session" = []))
)]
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
/// A `repos` list without `all_repos` sets `all_repos` to false. A non-empty
/// `repos` list with `all_repos` true answers 422.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(patch, path = "/api/admin/tokens/{id}", tag = "admin", params(("id" = i64, Path, description = "The token's id")), responses((status = 200, body = ApiTokenOut), (status = 404, description = "Token not found"), (status = 422, description = "A field breaks its rule or all_repos and repos contradict")),
    security(("session" = []))
)]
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
#[utoipa::path(post, path = "/api/admin/tokens/{id}/rotate", tag = "admin", params(("id" = i64, Path, description = "The token's id")), responses((status = 200, body = ApiTokenCreatedOut), (status = 404, description = "Token not found")),
    security(("session" = []))
)]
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
#[utoipa::path(post, path = "/api/admin/tokens/{id}/revoke", tag = "admin", params(("id" = i64, Path, description = "The token's id")), responses((status = 204, description = "Revoked")),
    security(("session" = []))
)]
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
