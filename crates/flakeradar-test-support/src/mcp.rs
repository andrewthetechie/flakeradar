//! JSON-RPC requests to the MCP transport, as a client sends them.
//!
//! Every MCP test posts to `/mcp/` with the same headers and the same `_meta`,
//! so the request shape lives here once. [`mcp_post`] sends a body as it is,
//! and [`mcp_call`] wraps a method and its parameters as a client holding a
//! token does.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::missing_panics_doc,
    reason = "a test helper fails loudly, so its callers need no doc comment saying it can"
)]

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};

use crate::{Reply, send};

/// The MCP protocol version every test request declares.
///
/// It goes in the `mcp-protocol-version` header and in each request's `_meta`,
/// so it must be a version the server negotiates. The `initialize` snapshot
/// records the version the server answers with.
pub const MCP_PROTOCOL: &str = "2026-07-28";

/// The `_meta` a request that declares [`MCP_PROTOCOL`] must carry.
#[must_use]
pub fn mcp_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": MCP_PROTOCOL,
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

/// Sends `body` to the MCP transport with the protocol headers and `headers`.
pub async fn mcp_post(app: &Router, body: &Value, headers: &[(&str, &str)]) -> Reply {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/mcp/")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", MCP_PROTOCOL);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    send(
        app,
        builder
            .body(Body::from(body.to_string()))
            .expect("the request builds"),
    )
    .await
}

/// Sends `method` with `params` as a client holding `token`.
///
/// `params` gets the [`mcp_meta`] `_meta`. `name`, when given, is sent as the
/// `mcp-name` header a `tools/call` carries.
///
/// # Panics
///
/// Panics when `params` is not a JSON object.
pub async fn mcp_call(
    app: &Router,
    token: &str,
    method: &str,
    name: Option<&str>,
    mut params: Value,
) -> Reply {
    let _ = params
        .as_object_mut()
        .expect("MCP request parameters are a JSON object")
        .insert("_meta".to_owned(), mcp_meta());
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let authorization = format!("Bearer {token}");
    let mut headers = vec![
        ("authorization", authorization.as_str()),
        ("mcp-method", method),
    ];
    if let Some(name) = name {
        headers.push(("mcp-name", name));
    }
    mcp_post(app, &body, &headers).await
}
