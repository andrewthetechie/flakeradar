//! The one explicit table of routes that answer without a credential.
//!
//! Every path not named here, and not a static frontend file or UI page, is
//! closed by default: [`crate::middleware::require_authenticated`] resolves its
//! Caller before any handler or fallback runs. The table is data so a test can
//! walk every registered route and fail when a new open route is added without
//! being named here.

// Rust guideline compliant 2026-07-21

use axum::http::Method;

use crate::app::AppState;

/// Paths whose handlers answer without a Caller.
///
/// Each entry is a route the handlers themselves protect or that must be
/// reachable before sign-in: health, sign-in and logout, captcha, the API
/// description and OAuth discovery and protocol endpoints.
pub const OPEN_PATHS: &[&str] = &[
    "/api/health",
    "/api/health/ready",
    "/api/auth/state",
    "/api/auth/login",
    "/api/auth/login/totp",
    "/api/auth/captcha",
    "/api/auth/logout",
    "/openapi.json",
    "/docs",
    "/docs/redoc.standalone.js",
    "/.well-known/oauth-protected-resource",
    "/.well-known/oauth-protected-resource/mcp",
    "/.well-known/oauth-authorization-server",
    "/oauth/register",
    "/oauth/token",
    "/oauth/revoke",
];

/// Whether `path` is open to an anonymous request.
///
/// The open set is [`OPEN_PATHS`], the single-page UI paths and root page, the
/// `/assets/` static namespace, and any file the asset source actually serves.
/// A trailing slash on an [`OPEN_PATHS`] entry keeps its redirect open.
#[must_use]
pub fn is_open(state: &AppState, _method: &Method, path: &str) -> bool {
    if OPEN_PATHS.contains(&path) {
        return true;
    }
    if let Some(trimmed) = path.strip_suffix('/')
        && !trimmed.is_empty()
        && OPEN_PATHS.contains(&trimmed)
    {
        return true;
    }
    if crate::app::is_api_path(path) {
        return false;
    }
    if path == "/" || path == "/index.html" || path.starts_with("/assets/") || path == "/assets" {
        return true;
    }
    if let Some(relative) = path.strip_prefix('/')
        && (crate::app::is_ui_page(relative)
            || relative
                .strip_suffix('/')
                .is_some_and(crate::app::is_ui_page))
    {
        return true;
    }
    crate::app::serves_asset(state.assets(), path)
}

#[cfg(test)]
mod tests {
    use super::OPEN_PATHS;

    #[test]
    fn every_open_path_is_an_absolute_route() {
        for path in OPEN_PATHS {
            assert!(path.starts_with('/'), "{path}");
            assert!(!path.ends_with('/') || *path == "/", "{path}");
        }
    }
}
