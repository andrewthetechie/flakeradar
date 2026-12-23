//! Holds a User who must change their password to that one task.

// Rust guideline compliant 2026-07-21

use std::net::SocketAddr;

use axum::Json;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use flakeradar_core::auth::Caller;
use flakeradar_db::auth::resolve_session;
use serde_json::json;

use crate::app::AppState;
use crate::caller::{client_ip, has_bearer_authorization, session_cookie};
use crate::error::ApiError;
use crate::middleware::API_KEY_HEADER;
use crate::refusals::{self, AUTH_REFUSED};

/// Whether `path` answers a User who still has an admin-set password.
fn allowed(path: &str) -> bool {
    let api = ["/api", "/mcp", "/metrics"].iter().any(|prefix| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    });
    !api || path.starts_with("/api/auth/")
        || path == "/api/account/password"
        || path == "/api/health"
        || path == "/api/health/ready"
}

/// Answers 403 `password_change_required` to such a User's session.
///
/// A request that carries a token is that token's, not the cookie's.
pub async fn enforce(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let headers = request.headers().clone();
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    if !allowed(request.uri().path())
        && !has_bearer_authorization(&headers)
        && !headers.contains_key(API_KEY_HEADER)
        && let Some(secret) = session_cookie(&headers, state.settings())
    {
        match resolve_session(
            state.pool(),
            &secret,
            state.clock().now(),
            chrono::Duration::hours(flakeradar_db::oauth::DEFAULT_PROVIDER_LOGIN_MAX_AGE_HOURS),
        )
        .await
        {
            Ok(Some(session)) if session.user.must_change_password => {
                let ip = client_ip(peer, &headers, state.settings().trusted_proxy_nets());
                let user = Caller::user(
                    session.user.id,
                    session.user.username,
                    session.access,
                    session.scope,
                );
                refusals::record(
                    &state,
                    AUTH_REFUSED,
                    "password_change_required",
                    Some(&user),
                    ip.as_deref(),
                )
                .await;
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "detail": "Change your password first.",
                        "code": "password_change_required",
                    })),
                )
                    .into_response();
            }
            Ok(_) => {}
            Err(error) => {
                tracing::error!(
                    name: "auth.password_gate.failed",
                    error = %error,
                    "checking for a forced password change failed",
                );
                return ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
                    .into_response();
            }
        }
    }
    next.run(request).await
}
