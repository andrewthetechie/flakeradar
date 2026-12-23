//! Admin User routes.

// Rust guideline compliant 2026-07-21

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;

use flakeradar_core::auth::{UserListOut, UserOut, validate_password};
use flakeradar_db::auth::{self, AuthError, NewUser, UserPatch};
use flakeradar_db::totp;

use super::{
    AdminIdPath, ApiJson, ApiPath, ApiQuery, AppState, Auth, CreateUserBody, PageQuery,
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
/// A `repos` list without `all_repos` narrows the Scope. A non-empty `repos`
/// list with `all_repos` true, or for an admin User, answers 422.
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
    let new = NewUser {
        username: body.username,
        password: body.password,
        access_level: body.access_level,
        all_repos: body.all_repos,
        repos: body.repos,
        must_change_password: true,
        created_by: auth.caller.name.clone(),
    };
    // Checked first, so a refused password is never hashed.
    validate_password(&new.password).map_err(AuthError::from)?;
    let hash = state.signin().passwords.hash(new.password.clone()).await?;
    let user = auth::create_user_hashed(
        state.pool(),
        &new,
        hash,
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
    if auth::get_user(state.pool(), path.id, state.clock().now())
        .await?
        .is_none()
    {
        return Err(RouteError::NotFound("User not found".to_owned()));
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
