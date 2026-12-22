//! The MCP transport: the router, credential resolution and the JSON-body guard.
//!
//! `POST /mcp/` is rmcp's Streamable HTTP transport with no sessions, so a
//! client may connect, call and disconnect without the server remembering it.
//! Only a POST has to be JSON: a body that is not JSON answers JSON-RPC `-32700`,
//! which rmcp answers differently, so the body is read here first.

// Rust guideline compliant 2026-07-21

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::Value;
use tower::ServiceExt as _;

use crate::app::{AppState, JSON_BODY_LIMIT};
use crate::mcp::McpServer;

/// The path the Streamable HTTP transport is mounted at.
pub const MCP_PATH: &str = "/mcp/";

/// The path clients that drop the trailing slash ask for.
const MCP_BARE_PATH: &str = "/mcp";

/// The MCP router: the transport at [`MCP_PATH`], and the 307 a client that
/// drops the trailing slash is sent.
pub fn router(state: AppState) -> Router<AppState> {
    Router::new()
        .route(MCP_BARE_PATH, any(redirect_to_mcp_path))
        .route(MCP_PATH, any(handle_mcp))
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

/// Sends `POST /mcp` to `POST /mcp/` with a 307, so a client that drops the
/// trailing slash still reaches the transport.
async fn redirect_to_mcp_path() -> Response {
    axum::response::Redirect::temporary(MCP_PATH).into_response()
}

/// Resolves the Caller and runs one MCP request through the stateless transport.
async fn handle_mcp(State(state): State<AppState>, request: Request) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0.ip());
    let auth =
        match crate::caller::resolve_request(&state, request.headers(), request.method(), peer)
            .await
        {
            Ok(auth) if auth.presented => auth,
            Ok(_) => return unauthorized(),
            Err(error) if error.status() == StatusCode::UNAUTHORIZED => return unauthorized(),
            Err(error) => return error.into_response(),
        };
    let request = match require_json_body(request).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let pool = state.pool().clone();
    let settings = Arc::new(state.settings().clone());
    let clock = Arc::clone(state.clock());
    let caller = auth.caller;
    let client_ip = auth.client_ip;
    let service = StreamableHttpService::new(
        move || {
            Ok(McpServer::new(pool.clone(), Arc::clone(&settings))
                .with_clock(Arc::clone(&clock))
                .with_caller(caller.clone(), client_ip.clone()))
        },
        Arc::new(NeverSessionManager::default()),
        server_config(),
    );
    match service.oneshot(request).await {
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

/// The 401 a missing or wrong credential is answered with.
fn unauthorized() -> Response {
    let mut response = StatusCode::UNAUTHORIZED.into_response();
    let _ = response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}
