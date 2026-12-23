//! Admin User routes.

// Rust guideline compliant 2026-07-21

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;

use flakeradar_core::account::UserLinkOut;
use flakeradar_core::auth::{UserListOut, UserOut, validate_password};
use flakeradar_core::federated::LoginMethod;
use flakeradar_db::auth::{
    self, AuthError, NewFederatedUser, NewUser, UserPatch, random_secret,
};
use flakeradar_db::{link, totp};

use super::{
    AdminIdPath, ApiError, ApiJson, ApiPath, ApiQuery, AppState, Auth, CreateUserBody, PageQuery,
    PatchUserBody, ResetPasswordBody, RouteError, RouteResult, admin,
};

/// Lists Users.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/users", tag = "admin", responses((status = 200, body = UserListOut)),
    security(("session" = []))
)]
pub async fn list_users(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(page): ApiQuery<PageQuery>,
) -> RouteResult<Json<UserListOut>> {
    admin(&state, &auth, "user.update", None).await?;
    let (limit, offset) = page.bounds();
    let now = state.clock().now();
    let (mut items, total) = auth::list_users(state.pool(), limit, offset, now).await?;
    for user in &mut items {
        mark_blocked(&state, user).await?;
    }
    Ok(Json(UserListOut { items, total }))
}

/// Says whether the User's authenticator codes are blocked for now.
async fn mark_blocked(state: &AppState, user: &mut UserOut) -> RouteResult<()> {
    let now = state.clock().now();
    user.second_factor_blocked = totp::codes_blocked(state.pool(), user.id, now).await?;
    Ok(())
}

/// The admin User item for `user`.
async fn marked(state: &AppState, mut user: UserOut) -> RouteResult<Json<UserOut>> {
    mark_blocked(state, &mut user).await?;
    Ok(Json(user))
}

/// Creates a User.
///
/// A missing or null `password` creates a federated User waiting for its first
/// link. A `repos` list without `all_repos` narrows the Scope. A non-empty
/// `repos` list with `all_repos` true, or for an admin User, answers 422.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/users", tag = "admin", responses((status = 201, body = UserOut), (status = 409, description = "Username exists"), (status = 422, description = "A field breaks its rule or all_repos and repos contradict")),
    security(("session" = []))
)]
pub async fn create_user(
    State(state): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<CreateUserBody>,
) -> RouteResult<(StatusCode, Json<UserOut>)> {
    admin(&state, &auth, "user.create", None).await?;
    let now = state.clock().now();
    let user = match body.password {
        Some(password) => {
            let new = NewUser {
                username: body.username,
                password,
                access_level: body.access_level,
                all_repos: body.all_repos,
                repos: body.repos,
                must_change_password: true,
                created_by: auth.caller.name.clone(),
            };
            // Checked first, so a refused password is never hashed.
            validate_password(&new.password).map_err(AuthError::from)?;
            let hash = state.signin().passwords.hash(new.password.clone()).await?;
            auth::create_user_hashed(
                state.pool(),
                &new,
                hash,
                &auth.caller,
                auth.client_ip.as_deref(),
                now,
            )
            .await?
        }
        None => {
            let new = NewFederatedUser {
                username: body.username,
                access_level: body.access_level,
                all_repos: body.all_repos,
                repos: body.repos,
                created_by: auth.caller.name.clone(),
            };
            auth::create_federated_user(
                state.pool(),
                &new,
                &auth.caller,
                auth.client_ip.as_deref(),
                now,
            )
            .await?
        }
    };
    Ok((StatusCode::CREATED, Json(user)))
}

/// Reads one User.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(get, path = "/api/admin/users/{id}", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 200, body = UserOut), (status = 404, description = "User not found")),
    security(("session" = []))
)]
pub async fn get_user(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
) -> RouteResult<Json<UserOut>> {
    admin(&state, &auth, "user.update", Some(&path.id.to_string())).await?;
    match auth::get_user(state.pool(), path.id, state.clock().now()).await? {
        Some(user) => marked(&state, user).await,
        None => Err(RouteError::NotFound("User not found".to_owned())),
    }
}

/// Updates a User.
///
/// A `repos` list without `all_repos` sets `all_repos` to false. A non-empty
/// `repos` list with `all_repos` true, or for an admin User, answers 422.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(patch, path = "/api/admin/users/{id}", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 200, body = UserOut), (status = 400, description = "Demoting an admin requires a Scope: all_repos or repos"), (status = 404, description = "User not found"), (status = 409, description = "Last active admin"), (status = 422, description = "A field breaks its rule or all_repos and repos contradict")),
    security(("session" = []))
)]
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
    marked(&state, user).await
}

/// Deletes a User.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(delete, path = "/api/admin/users/{id}", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 204, description = "Deleted"), (status = 409, description = "Last active admin")),
    security(("session" = []))
)]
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
#[utoipa::path(post, path = "/api/admin/users/{id}/disable", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 200, body = UserOut), (status = 409, description = "Last active admin")),
    security(("session" = []))
)]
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
    marked(&state, user).await
}

/// Enables a User.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/users/{id}/enable", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 200, body = UserOut)),
    security(("session" = []))
)]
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
    marked(&state, user).await
}

/// Resets a User's password.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/users/{id}/password", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 204, description = "Password reset")),
    security(("session" = []))
)]
pub async fn reset_password(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
    ApiJson(body): ApiJson<ResetPasswordBody>,
) -> RouteResult<StatusCode> {
    admin(&state, &auth, "password.reset", Some(&path.id.to_string())).await?;
    validate_password(&body.new_password).map_err(AuthError::from)?;
    let hash = state.signin().passwords.hash(body.new_password).await?;
    auth::set_password_hash(
        state.pool(),
        path.id,
        hash,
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
#[utoipa::path(post, path = "/api/admin/users/{id}/totp/reset", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 204, description = "Second factor cleared")),
    security(("session" = []))
)]
pub async fn reset_totp(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
) -> RouteResult<StatusCode> {
    admin(&state, &auth, "totp.disable", Some(&path.id.to_string())).await?;
    let Some(user) = auth::get_user(state.pool(), path.id, state.clock().now()).await? else {
        return Err(RouteError::NotFound("User not found".to_owned()));
    };
    if user.login_method == LoginMethod::Federated {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "This User signs in through the identity provider",
        )
        .into());
    }
    totp::reset(
        state.pool(),
        path.id,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Creates or replaces a User's single-use login link.
///
/// The answer carries the link URL once; the link secret is never logged.
///
/// # Errors
///
/// Answers 409 when provider login is not configured, or the admin session,
/// validation or database refusal.
#[utoipa::path(post, path = "/api/admin/users/{id}/link", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 200, body = UserLinkOut), (status = 404, description = "User not found"), (status = 409, description = "Provider login is not configured")),
    security(("session" = []))
)]
pub async fn create_user_link(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
) -> RouteResult<Json<UserLinkOut>> {
    admin(&state, &auth, "link.create", Some(&path.id.to_string())).await?;
    if !state.settings().provider_configured() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Provider login is not configured",
        )
        .into());
    }
    let secret = random_secret();
    let created = link::create(
        state.pool(),
        path.id,
        &secret,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    let base = state.settings().public_url.as_str().trim_end_matches('/');
    Ok(Json(UserLinkOut {
        url: format!("{base}/login?link={secret}"),
        expires_at: created.expires_at,
    }))
}

/// Cancels a User's unused single-use login link.
///
/// # Errors
///
/// Answers 404 when the User has no active link, or the admin session,
/// validation or database refusal.
#[utoipa::path(delete, path = "/api/admin/users/{id}/link", tag = "admin", params(("id" = i64, Path, description = "The User's id")), responses((status = 204, description = "Link cancelled"), (status = 404, description = "No active link")),
    security(("session" = []))
)]
pub async fn cancel_user_link(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<AdminIdPath>,
) -> RouteResult<StatusCode> {
    admin(&state, &auth, "link.cancel", Some(&path.id.to_string())).await?;
    let cancelled = link::cancel(
        state.pool(),
        path.id,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    if cancelled {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(RouteError::NotFound("This User has no active link".to_owned()))
    }
}
