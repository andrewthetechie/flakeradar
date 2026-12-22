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
    clippy::panic,
    reason = "a test helper fails loudly, so its callers need no doc comment saying it can"
)]

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request};
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_db::auth::{NewUser, create_user};
use serde_json::{Value, json};

use crate::{Reply, TestDb, post, request_with_headers, send};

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

/// The `FLAKERADAR_PUBLIC_URL` an app needs for [`mcp_sign_in`].
pub const MCP_PUBLIC_URL: &str = "http://localhost:8000";

/// The password of every User [`mcp_sign_in`] creates.
pub const MCP_PASSWORD: &str = "correct-horse-1!";

/// The redirect URI [`mcp_sign_in`]'s client registers.
pub const MCP_REDIRECT_URI: &str = "http://127.0.0.1:33418/callback";

/// A PKCE verifier.
pub const MCP_VERIFIER: &str = "flakeradar-test-verifier-0123456789-0123456789";

/// The S256 challenge of [`MCP_VERIFIER`].
pub const MCP_CHALLENGE: &str = "6Gli1VkwjLiUaSDhicPVqSpqdTfIwMRVm7odKw-gsBc";

/// What a signed-in MCP client and its User hold.
#[derive(Debug, Clone)]
pub struct McpSignIn {
    /// The `client_id` registration answered.
    pub client_id: String,
    /// The Bearer token for `/mcp/`.
    pub access_token: String,
    /// The token that renews it.
    pub refresh_token: String,
    /// The User who approved.
    pub user_id: i64,
    /// That User's session, as a `Cookie` header.
    pub cookie: String,
}

/// Creates `username` and signs an MCP client in as that User, over HTTP.
///
/// The client registers, the User logs in and approves it, and it exchanges the
/// code. `repos` empty means all Repos. `app` must run with
/// `FLAKERADAR_PUBLIC_URL` set to [`MCP_PUBLIC_URL`].
///
/// # Panics
///
/// Panics when a step is refused.
pub async fn mcp_sign_in(
    app: &Router,
    db: &TestDb,
    username: &str,
    access: AccessLevel,
    repos: &[&str],
) -> McpSignIn {
    let new = NewUser {
        username: username.to_owned(),
        password: MCP_PASSWORD.to_owned(),
        access_level: access,
        all_repos: repos.is_empty(),
        repos: repos.iter().map(|repo| (*repo).to_owned()).collect(),
        must_change_password: false,
        created_by: "test".to_owned(),
    };
    let now = chrono::Utc::now().fixed_offset();
    let user = create_user(db.connection(), &new, &Caller::cli(), None, now)
        .await
        .expect("the User is created");

    let json_headers = [("content-type", "application/json")];
    let login = json!({"username": username, "password": MCP_PASSWORD}).to_string();
    let reply = post(app, "/api/auth/login", &json_headers, login).await;
    let cookie = reply
        .header("set-cookie")
        .and_then(|value| value.split(';').next().map(str::to_owned))
        .unwrap_or_else(|| panic!("the login sets no cookie: {}", reply.text()));

    let registration =
        json!({"client_name": "Test client", "redirect_uris": [MCP_REDIRECT_URI]}).to_string();
    let reply = post(app, "/oauth/register", &json_headers, registration).await;
    let client_id = text_of(&reply, "client_id");

    let query = format!(
        "/api/oauth/authorize?response_type=code&client_id={client_id}\
         &redirect_uri={MCP_REDIRECT_URI}&code_challenge={MCP_CHALLENGE}\
         &code_challenge_method=S256&state=s"
    );
    let reply = request_with_headers(app, Method::GET, &query, &[("cookie", &cookie)]).await;
    let decision = json!({
        "request_id": text_of(&reply, "request_id"),
        "decision": "approve",
        "read_only": false,
    })
    .to_string();
    let headers = [
        ("content-type", "application/json"),
        ("cookie", cookie.as_str()),
        ("origin", MCP_PUBLIC_URL),
    ];
    let reply = post(app, "/api/oauth/authorize", &headers, decision).await;
    let redirect = text_of(&reply, "redirect_to");
    let code = redirect
        .split_once("?code=")
        .and_then(|(_, rest)| rest.split('&').next())
        .unwrap_or_else(|| panic!("the redirect carries no code: {redirect}"));

    let exchange = format!(
        "grant_type=authorization_code&code={code}&client_id={client_id}\
         &redirect_uri={MCP_REDIRECT_URI}&code_verifier={MCP_VERIFIER}"
    );
    let headers = [("content-type", "application/x-www-form-urlencoded")];
    let reply = post(app, "/oauth/token", &headers, exchange).await;
    McpSignIn {
        access_token: text_of(&reply, "access_token"),
        refresh_token: text_of(&reply, "refresh_token"),
        client_id,
        user_id: user.id,
        cookie,
    }
}

/// The text field `name` of a JSON answer.
fn text_of(reply: &Reply, name: &str) -> String {
    reply
        .json()
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no {name} in {}: {}", reply.status, reply.text()))
        .to_owned()
}
