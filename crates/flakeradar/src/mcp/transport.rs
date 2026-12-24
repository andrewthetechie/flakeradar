//! The MCP transport: the router, the access token check and the JSON-body guard.
//!
//! `POST /mcp/` is rmcp's Streamable HTTP transport with no sessions, so a
//! client may connect, call and disconnect without the server remembering it.
//! The transport service is built once and reads the resolved Caller from a
//! task-local scope set by each request. Only a POST has to be JSON: a body
//! that is not JSON answers JSON-RPC `-32700`, which rmcp answers differently,
//! so the body is read here first.

// Rust guideline compliant 2026-07-21

use std::sync::Arc;

use axum::Extension;
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_db::oauth as store;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::Value;
use tower::ServiceExt as _;

use crate::app::{AppState, JSON_BODY_LIMIT};
use crate::caller::{bearer_token, client_ip};
use crate::mcp::McpServer;
use crate::oauth::{self, SCOPE_READ, SCOPE_WRITE};
use crate::refusals;
use crate::routes::login::internal;
use crate::telemetry::spans::RequestTrace;

/// The path the Streamable HTTP transport is mounted at.
pub const MCP_PATH: &str = "/mcp/";

/// The path clients that drop the trailing slash ask for.
const MCP_BARE_PATH: &str = "/mcp";

/// The shared transport type the router builds once.
type Transport = Arc<StreamableHttpService<McpServer, NeverSessionManager>>;

/// Whether `path` is the MCP endpoint the transport authenticates itself.
#[must_use]
pub(crate) fn owns_path(path: &str) -> bool {
    path == MCP_BARE_PATH || path == MCP_PATH
}

tokio::task_local! {
    /// The resolved Caller and client IP for the request the transport serves.
    static CURRENT_CALLER: (Caller, Option<String>);
}

/// The MCP router: the transport at [`MCP_PATH`], and the 307 a client that
/// drops the trailing slash is sent.
///
/// # Panics
///
/// Panics only if the transport service is asked to build a server outside the
/// request scope the MCP handler sets, which the router never does.
#[expect(
    clippy::expect_used,
    reason = "the transport closure only runs inside the task-local Caller scope handle_mcp sets"
)]
pub fn router(state: AppState) -> Router<AppState> {
    let pool = state.pool().clone();
    let settings = Arc::new(state.settings().clone());
    let http = state.http().clone();
    let clock = Arc::clone(state.clock());
    let refusals = state.shared_refusals();
    let service: Transport = Arc::new(StreamableHttpService::new(
        move || {
            let (caller, client_ip) = CURRENT_CALLER
                .try_with(Clone::clone)
                .expect("the MCP transport runs inside the request's Caller scope");
            Ok(McpServer::new(
                pool.clone(),
                Arc::clone(&settings),
                http.clone(),
                caller,
                client_ip,
            )
            .with_clock(Arc::clone(&clock))
            .with_refusals(Arc::clone(&refusals)))
        },
        Arc::new(NeverSessionManager::default()),
        server_config(),
    ));
    Router::new()
        .route(MCP_BARE_PATH, any(redirect_to_mcp_path))
        .route(MCP_PATH, any(handle_mcp))
        .layer(Extension(service))
        .with_state(state)
}

/// The transport's configuration: stateless, JSON responses, no host check.
///
/// `json_response` answers a single request with `application/json` instead of
/// an event stream, which every MCP client accepts. The Host allow-list is
/// disabled because FlakeRadar is self-hosted under arbitrary names, so no fixed
/// host name would be right.
fn server_config() -> StreamableHttpServerConfig {
    StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .disable_allowed_hosts()
}

/// Sends an authenticated `POST /mcp` to `POST /mcp/` with a 307.
///
/// The redirect is not an anonymous path: a client that dropped the trailing
/// slash still needs a valid OAuth access token, and the refusal keeps the
/// protocol's challenge.
async fn redirect_to_mcp_path(State(state): State<AppState>, mut request: Request) -> Response {
    let trace = request.extensions_mut().remove::<RequestTrace>();
    let peer = request
        .extensions()
        .get::<ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0.ip());
    let headers = request.headers().clone();
    let client_ip = client_ip(peer, &headers, state.settings().trusted_proxy_nets());
    match authenticate(&state, &headers, client_ip.as_deref()).await {
        Ok(caller) => {
            let redirect = axum::response::Redirect::temporary(MCP_PATH).into_response();
            match trace {
                Some(trace) => trace.run(Some(&caller), std::future::ready(redirect)).await,
                None => redirect,
            }
        }
        Err(response) => *response,
    }
}

/// Resolves the Caller and runs one MCP request through the shared transport.
async fn handle_mcp(
    State(state): State<AppState>,
    Extension(service): Extension<Transport>,
    mut request: Request,
) -> Response {
    let trace = request.extensions_mut().remove::<RequestTrace>();
    let peer = request
        .extensions()
        .get::<ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0.ip());
    let client_ip = client_ip(
        peer,
        request.headers(),
        state.settings().trusted_proxy_nets(),
    );
    let caller = match authenticate(&state, request.headers(), client_ip.as_deref()).await {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    let request = match require_json_body(request).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let served = CURRENT_CALLER.scope(
        (caller.clone(), client_ip),
        (*service).clone().oneshot(request),
    );
    let answer = match trace {
        Some(trace) => trace.run(Some(&caller), served).await,
        None => served.await,
    };
    match answer {
        Ok(response) => response.map(Body::new),
        Err(never) => match never {},
    }
}

/// Reads a POST's body, and answers a body that is not JSON with HTTP 400 and
/// JSON-RPC `-32700`.
///
/// rmcp answers 415 with a plain-text body when it cannot deserialize one, which
/// is not the shape the protocol defines. A body that is not JSON answers 400 with
/// `{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error:
/// <message>"}}`, and the message after the prefix is `serde`'s own text.
/// The body is put back for the transport to read; a request that is not a POST
/// passes through untouched, and so does one whose body reads to a JSON value.
#[expect(
    clippy::result_large_err,
    reason = "the error is the HTTP response the body refusal answers with"
)]
async fn require_json_body(request: Request) -> Result<Request, Response> {
    if request.method() != Method::POST {
        return Ok(request);
    }
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, JSON_BODY_LIMIT)
        .await
        .map_err(|error| parse_error(&error.to_string()))?;
    if let Err(error) = serde_json::from_slice::<Value>(&bytes) {
        return Err(parse_error(&error.to_string()));
    }
    Ok(Request::from_parts(parts, Body::from(bytes)))
}

/// The protocol's parse-error answer, `-32700`.
fn parse_error(detail: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        axum::Json(serde_json::json!({
            "jsonrpc": "2.0",
            "id": null,
            "error": {"code": -32700, "message": format!("Parse error: {detail}")},
        })),
    )
        .into_response()
}

/// The Caller behind the request's OAuth access token.
///
/// Only such a token is accepted here: an API token and a session cookie are
/// not credentials of this endpoint (ADR 0016). The User's state, Access level
/// and Scope are read again on every request.
async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
    client_ip: Option<&str>,
) -> Result<Caller, Box<Response>> {
    let Some(issuer) = oauth::issuer(state.settings()) else {
        return Err(Box::new(unauthorized(None, false)));
    };
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(bearer_token)
        .filter(|token| !token.is_empty())
    else {
        return Err(Box::new(unauthorized(Some(&issuer), false)));
    };
    let now = state.clock().now();
    let found = store::authenticate(
        state.pool(),
        &token,
        &oauth::resource(&issuer),
        now,
        state.settings().provider_login_max_age(),
    )
    .await
    .map_err(|error| Box::new(internal(&error).into_response()))?;
    let Some(access) = found.filter(|access| !access.disabled) else {
        // An access token that ran out is how every client learns to renew.
        let expired = store::is_expired_access(state.pool(), &token, now)
            .await
            .map_err(|error| Box::new(internal(&error).into_response()))?;
        if !expired {
            refusals::record(state, "read.mcp", "invalid_token", None, client_ip).await;
        }
        return Err(Box::new(unauthorized(Some(&issuer), true)));
    };
    // A grant never lets a client administer, whatever its User may do.
    let level = if access.level.can_write() && !access.read_only {
        AccessLevel::Write
    } else {
        AccessLevel::Read
    };
    let mut caller = Caller::user(access.user_id, access.username, level, access.scope);
    caller.client_name = Some(access.client_name);
    if access.provider_login_stale {
        refusals::record(
            state,
            "read.mcp",
            "provider_login_required",
            Some(&caller),
            client_ip,
        )
        .await;
        return Err(Box::new(unauthorized(Some(&issuer), true)));
    }
    if access.must_change_password {
        refusals::record(
            state,
            "read.mcp",
            "password_change_required",
            Some(&caller),
            client_ip,
        )
        .await;
        let refusal = (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({
                "detail": "Change your password first.",
                "code": "password_change_required",
            })),
        )
            .into_response();
        return Err(Box::new(refusal));
    }
    Ok(caller)
}

/// The 401 a missing or unusable token is answered with, naming where to sign
/// in when this instance has an issuer.
#[expect(
    clippy::expect_used,
    reason = "the challenge is fixed ASCII plus a URL origin, which is a header value"
)]
fn unauthorized(issuer: Option<&str>, presented: bool) -> Response {
    let challenge = issuer.map_or_else(
        || "Bearer".to_owned(),
        |issuer| {
            let error = if presented {
                "error=\"invalid_token\", "
            } else {
                ""
            };
            format!(
                "Bearer {error}resource_metadata=\"{issuer}/.well-known/oauth-protected-resource/mcp\", \
                 scope=\"{SCOPE_READ} {SCOPE_WRITE}\""
            )
        },
    );
    let mut response = StatusCode::UNAUTHORIZED.into_response();
    // The issuer is a serialized URL origin, so it is always a header value.
    let value = HeaderValue::from_str(&challenge).expect("the challenge is a header value");
    let _ = response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, value);
    response
}
