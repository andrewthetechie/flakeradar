//! MCP sign-in: discovery, the OAuth endpoints, the approval page's two calls
//! and a User's connected clients.
//!
//! Every route here answers 404 while `FLAKERADAR_PUBLIC_URL` cannot be an
//! issuer. The `/oauth/` routes answer errors in the shape their RFCs give;
//! the `/api/` routes answer the usual `{"detail": …}`.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequestParts, RawQuery, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, RETRY_AFTER};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flakeradar_core::auth::{AccessLevel, CallerKind};
use flakeradar_core::oauth::{
    AuthorizeClientOut, AuthorizeOut, DecisionOut, McpAccess, McpClientListOut, McpClientOut,
};
use flakeradar_db::auth::random_secret;
use flakeradar_db::login;
use flakeradar_db::oauth::{self as store, Client as RegisteredClient, Refusal};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use url::Url;

use crate::app::AppState;
use crate::caller::{Auth, session_cookie};
use crate::error::{ApiError, ApiResult, RouteResult};
use crate::extract::{ApiPath, Validate};
use crate::login_guard::{Limit, Route};
use crate::oauth::{self, SCOPE_READ, SCOPE_WRITE, metadata, redirect};
use crate::refusals;
use crate::routes::login::{Client, SecretJson, internal};

/// The largest body an OAuth endpoint reads.
const BODY_LIMIT: usize = 16 * 1024;

/// The most redirect URIs one registration may name.
const REGISTERED_REDIRECTS_MAX: usize = 10;

/// The longest `state` carried through an authorization.
const STATE_MAX: usize = 2048;

/// What a `client_id` this server gave out starts with.
const CLIENT_ID_PREFIX: &str = "mcpc_";

/// Why MCP sign-in is off.
const NOT_CONFIGURED: &str = "MCP sign-in needs FLAKERADAR_PUBLIC_URL: an https URL, or http on \
                              localhost, with no path";

/// The routes of MCP sign-in.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(protected_resource),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(protected_resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(authorization_server),
        )
        .route("/oauth/register", post(register))
        .route("/oauth/token", post(token))
        .route("/oauth/revoke", post(revoke))
        .route("/api/oauth/authorize", get(authorize).post(decide))
        .route("/api/account/mcp-clients", get(mcp_clients))
        .route("/api/account/mcp-clients/{id}", delete(disconnect))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

/// The issuer, or the 404 of an instance that has none.
///
/// It is the first extractor of every handler, so the 404 comes before any
/// question about credentials.
#[derive(Debug, Clone)]
pub(crate) struct Issuer(String);

impl FromRequestParts<AppState> for Issuer {
    type Rejection = ApiError;

    fn from_request_parts(
        _parts: &mut Parts,
        state: &AppState,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        std::future::ready(
            oauth::issuer(state.settings())
                .map(Self)
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NOT_CONFIGURED)),
        )
    }
}

/// Protected Resource Metadata (RFC 9728) of the MCP endpoint.
#[utoipa::path(get, path = "/.well-known/oauth-protected-resource", tag = "oauth", responses((status = 200, body = Object), (status = 404, description = "MCP sign-in is off")),
    security(())
)]
pub(crate) async fn protected_resource(Issuer(issuer): Issuer) -> Json<Value> {
    Json(json!({
        "resource": oauth::resource(&issuer),
        "authorization_servers": [issuer],
        "scopes_supported": [SCOPE_READ, SCOPE_WRITE],
        "bearer_methods_supported": ["header"],
        "resource_name": "FlakeRadar",
    }))
}

/// Authorization Server Metadata (RFC 8414).
#[utoipa::path(get, path = "/.well-known/oauth-authorization-server", tag = "oauth", responses((status = 200, body = Object), (status = 404, description = "MCP sign-in is off")),
    security(())
)]
pub(crate) async fn authorization_server(
    Issuer(issuer): Issuer,
    State(state): State<AppState>,
) -> Json<Value> {
    Json(json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/oauth/authorize"),
        "token_endpoint": format!("{issuer}/oauth/token"),
        "registration_endpoint": format!("{issuer}/oauth/register"),
        "revocation_endpoint": format!("{issuer}/oauth/revoke"),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "revocation_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": [SCOPE_READ, SCOPE_WRITE],
        "authorization_response_iss_parameter_supported": true,
        "client_id_metadata_document_supported": state.settings().oauth_client_metadata,
    }))
}

/// An answer no cache may keep.
fn no_store(response: impl IntoResponse) -> Response {
    ([(CACHE_CONTROL, "no-store")], response).into_response()
}

/// A refusal that will pass, with how many seconds to wait.
fn try_later(status: StatusCode, wait: u64) -> Response {
    no_store((
        status,
        [(RETRY_AFTER, wait.to_string())],
        Json(json!({ "error": "temporarily_unavailable" })),
    ))
}

/// An error in the shape RFC 6749 section 5.2 gives.
fn oauth_error(error: &str, description: &str) -> Response {
    no_store((
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": error, "error_description": description })),
    ))
}

/// The parameters of a query or form; a repeated one is refused (RFC 6749 3.1).
///
/// `resource` may repeat (RFC 8707), as long as every value is the same.
fn parameters(encoded: &[u8]) -> Result<BTreeMap<String, String>, String> {
    let mut found = BTreeMap::new();
    for (name, value) in form_urlencoded::parse(encoded) {
        let name = name.into_owned();
        let value = value.into_owned();
        // No parameter has a use for one, and the database refuses a NUL.
        if name.contains(char::is_control) || value.contains(char::is_control) {
            return Err("A parameter holds a control character".to_owned());
        }
        if let Some(previous) = found.insert(name.clone(), value.clone())
            && (name != "resource" || previous != value)
        {
            return Err(format!("The parameter {name} is repeated"));
        }
    }
    Ok(found)
}

/// Whether the request declares the JSON media type.
fn json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
}

/// The parameters of a form-encoded request.
fn form(headers: &HeaderMap, body: &Bytes) -> Result<BTreeMap<String, String>, String> {
    let encoded = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| {
            value
                .trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        });
    if !encoded {
        return Err("Send application/x-www-form-urlencoded".to_owned());
    }
    parameters(body)
}

/// The body of `POST /oauth/register` (RFC 7591).
#[derive(Debug, Deserialize)]
struct Registration {
    redirect_uris: Vec<String>,
    client_name: Option<String>,
    client_uri: Option<String>,
    token_endpoint_auth_method: Option<String>,
    grant_types: Option<Vec<String>>,
    response_types: Option<Vec<String>>,
}

/// Registers a public client.
///
/// # Errors
///
/// Answers a database failure.
#[utoipa::path(post, path = "/oauth/register", tag = "oauth", request_body = Object, responses((status = 201, body = Object), (status = 400, description = "Unusable metadata"), (status = 404, description = "MCP sign-in is off"), (status = 429, description = "Too many registrations"), (status = 503, description = "No room for another registration yet")),
    security(())
)]
pub(crate) async fn register(
    _issuer: Issuer,
    State(state): State<AppState>,
    client: Client,
    headers: HeaderMap,
    body: Bytes,
) -> RouteResult<Response> {
    if !json_content_type(&headers) {
        return Ok(oauth_error("invalid_request", "Send application/json"));
    }
    let now = state.clock().now();
    let address = Limit::Address(client.ip.as_deref());
    // The address first, so one that is over its limit costs nobody else.
    let allowed = state
        .oauth()
        .registrations
        .check(Route::Register, address, now)
        .map_err(|throttled| throttled.retry_after)
        .and_then(|()| state.oauth().all_registrations.check(now));
    if let Err(wait) = allowed {
        return Ok(try_later(StatusCode::TOO_MANY_REQUESTS, wait));
    }
    let Ok(wanted) = serde_json::from_slice::<Registration>(&body) else {
        return Ok(oauth_error(
            "invalid_client_metadata",
            "Send a JSON object with redirect_uris",
        ));
    };
    let uris = wanted.redirect_uris;
    if uris.is_empty()
        || uris.len() > REGISTERED_REDIRECTS_MAX
        || !uris.iter().all(|uri| redirect::is_acceptable(uri))
    {
        return Ok(oauth_error(
            "invalid_redirect_uri",
            "Name 1 to 10 redirect URIs: https, http on loopback, or a private scheme",
        ));
    }
    let public = wanted
        .token_endpoint_auth_method
        .is_none_or(|method| method == "none")
        && wanted
            .grant_types
            .is_none_or(|grants| grants.iter().any(|grant| grant == "authorization_code"))
        && wanted
            .response_types
            .is_none_or(|types| types.iter().any(|kind| kind == "code"));
    if !public {
        return Ok(oauth_error(
            "invalid_client_metadata",
            "Only public clients using the authorization code flow can register",
        ));
    }
    let named = wanted.client_name.unwrap_or_default();
    if wanted
        .client_uri
        .as_deref()
        .is_some_and(|uri| uri.contains(char::is_control))
    {
        return Ok(oauth_error(
            "invalid_client_metadata",
            "client_uri holds a control character",
        ));
    }
    if named.chars().count() > metadata::NAME_MAX {
        return Ok(oauth_error(
            "invalid_client_metadata",
            "client_name holds at most 100 characters",
        ));
    }
    let name = match metadata::display_name(&named) {
        name if name.is_empty() => "Unnamed client".to_owned(),
        name => name,
    };
    let registered = RegisteredClient {
        client_id: format!("{CLIENT_ID_PREFIX}{}", random_secret()),
        name,
        uri: metadata::home_page(wanted.client_uri.as_deref()),
        redirect_uris: uris,
    };
    if let Err(wait) = store::register_client(state.pool(), &registered, now).await? {
        return Ok(try_later(StatusCode::SERVICE_UNAVAILABLE, wait));
    }
    Ok(no_store((
        StatusCode::CREATED,
        Json(json!({
            "client_id": registered.client_id,
            "client_id_issued_at": now.timestamp(),
            "client_name": registered.name,
            "redirect_uris": registered.redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        })),
    )))
}

/// Whether a PKCE verifier or challenge has the form RFC 7636 gives.
fn pkce_form(text: &str) -> bool {
    (43..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
}

/// Which of the two scopes a `scope` parameter asks to write with; `Err` when
/// it names neither.
fn wants_write(scope: &str) -> Result<bool, ()> {
    let mut read = false;
    for name in scope.split_ascii_whitespace() {
        match name {
            SCOPE_WRITE => return Ok(true),
            SCOPE_READ => read = true,
            // Such as `offline_access`, which changes nothing here.
            _ => {}
        }
    }
    if read { Ok(false) } else { Err(()) }
}

/// Why `/oauth/token` issued nothing.
enum TokenError {
    /// An RFC 6749 error code and its description.
    Refused(&'static str, String),
    /// The grant refreshed too often; the seconds to wait.
    Throttled(u64),
}

fn refused(code: &'static str, description: impl Into<String>) -> TokenError {
    TokenError::Refused(code, description.into())
}

/// Checks a token request and issues the tokens it earns.
async fn issue_tokens(
    state: &AppState,
    issuer: &str,
    ip: Option<&str>,
    headers: &HeaderMap,
    body: &Bytes,
) -> RouteResult<Result<store::Issued, TokenError>> {
    let sent = match form(headers, body) {
        Ok(sent) => sent,
        Err(description) => return Ok(Err(refused("invalid_request", description))),
    };
    let field = |name: &str| sent.get(name).map(String::as_str).filter(|v| !v.is_empty());
    if field("resource").is_some_and(|named| !oauth::is_resource(named, issuer)) {
        return Ok(Err(refused(
            "invalid_target",
            "resource is not this MCP server",
        )));
    }
    // Always passed on, so a grant made under another public URL is refused.
    let resource = oauth::resource(issuer);
    let now = state.clock().now();
    let missing = || refused("invalid_request", "A required parameter is missing");
    let outcome = match field("grant_type") {
        Some("authorization_code") => {
            let (Some(code), Some(client_id), Some(redirect_uri), Some(verifier)) = (
                field("code"),
                field("client_id"),
                field("redirect_uri"),
                field("code_verifier"),
            ) else {
                return Ok(Err(missing()));
            };
            if !pkce_form(verifier) {
                return Ok(Err(refused(
                    "invalid_request",
                    "code_verifier is malformed",
                )));
            }
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
            let exchange = store::CodeExchange {
                code,
                client_id,
                redirect_uri,
                challenge: &challenge,
                resource: &resource,
                ip,
            };
            store::exchange_code(state.pool(), exchange, now).await?
        }
        Some("refresh_token") => {
            let (Some(token), Some(client_id)) = (field("refresh_token"), field("client_id"))
            else {
                return Ok(Err(missing()));
            };
            let write = match field("scope").map(wants_write) {
                None => None,
                Some(Ok(write)) => Some(write),
                Some(Err(())) => {
                    return Ok(Err(refused("invalid_scope", "Name mcp:read or mcp:write")));
                }
            };
            let refresh = store::Refresh {
                token,
                client_id,
                write,
                resource: &resource,
                ip,
            };
            store::refresh(
                state.pool(),
                refresh,
                now,
                chrono::Duration::hours(store::DEFAULT_PROVIDER_LOGIN_MAX_AGE_HOURS),
            )
            .await?
        }
        _ => {
            return Ok(Err(refused(
                "unsupported_grant_type",
                "Use authorization_code or refresh_token",
            )));
        }
    };
    Ok(outcome.map_err(|refusal| match refusal {
        Refusal::Grant => refused("invalid_grant", "The code or token is not valid"),
        Refusal::Scope => refused("invalid_scope", "The grant does not allow that"),
        Refusal::Target => refused("invalid_target", "resource is not this MCP server"),
        Refusal::Throttled(wait) => TokenError::Throttled(wait),
        Refusal::ProviderLoginStale => refused(
            "invalid_grant",
            "Sign in through the identity provider again",
        ),
    }))
}

/// Exchanges a code or a refresh token.
///
/// # Errors
///
/// Answers a database failure.
#[utoipa::path(post, path = "/oauth/token", tag = "oauth", request_body(content = Object, content_type = "application/x-www-form-urlencoded"), responses((status = 200, body = Object), (status = 400, description = "An RFC 6749 error"), (status = 404, description = "MCP sign-in is off"), (status = 429, description = "The grant refreshed too often")),
    security(())
)]
pub(crate) async fn token(
    Issuer(issuer): Issuer,
    State(state): State<AppState>,
    client: Client,
    headers: HeaderMap,
    body: Bytes,
) -> RouteResult<Response> {
    let ip = client.ip.as_deref();
    let (reason, answer) = match issue_tokens(&state, &issuer, ip, &headers, &body).await? {
        Ok(tokens) => {
            let scope = if tokens.read_only {
                SCOPE_READ.to_owned()
            } else {
                format!("{SCOPE_READ} {SCOPE_WRITE}")
            };
            return Ok(no_store(Json(json!({
                "access_token": tokens.access_token,
                "token_type": "Bearer",
                "expires_in": store::ACCESS_SECONDS,
                "refresh_token": tokens.refresh_token,
                "scope": scope,
            }))));
        }
        Err(TokenError::Refused(code, description)) => (code, oauth_error(code, &description)),
        Err(TokenError::Throttled(wait)) => {
            ("throttled", try_later(StatusCode::TOO_MANY_REQUESTS, wait))
        }
    };
    let client_id = form(&headers, &body)
        .ok()
        .and_then(|mut sent| sent.remove("client_id"));
    if let Some(ticket) = refusals::admit(&state, "mcp.token", reason, None, ip) {
        let name = match client_id {
            Some(client_id) => oauth::known_client_name(&state, &client_id).await,
            None => None,
        };
        refusals::write(&state, ticket, None, name.as_deref(), None, None, ip).await;
    }
    Ok(answer)
}

/// Revokes a token (RFC 7009).
///
/// # Errors
///
/// Answers a database failure.
#[utoipa::path(post, path = "/oauth/revoke", tag = "oauth", request_body(content = Object, content_type = "application/x-www-form-urlencoded"), responses((status = 200, description = "Revoked, or nothing to revoke"), (status = 400, description = "An RFC 6749 error"), (status = 404, description = "MCP sign-in is off")),
    security(())
)]
pub(crate) async fn revoke(
    _issuer: Issuer,
    State(state): State<AppState>,
    client: Client,
    headers: HeaderMap,
    body: Bytes,
) -> RouteResult<Response> {
    let sent = match form(&headers, &body) {
        Ok(sent) => sent,
        Err(description) => return Ok(oauth_error("invalid_request", &description)),
    };
    let (Some(token), Some(client_id)) = (sent.get("token"), sent.get("client_id")) else {
        return Ok(oauth_error("invalid_request", "Send token and client_id"));
    };
    store::revoke(
        state.pool(),
        token,
        client_id,
        client.ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok(no_store(StatusCode::OK))
}

/// The User session a request carries, as the ids the approval is bound to.
#[derive(Debug, Clone)]
pub(crate) struct Session {
    auth: Auth,
    user_id: i64,
    id: i64,
}

impl FromRequestParts<AppState> for Session {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let refuse =
            |status, detail: &str| ApiError::new(status, detail.to_owned()).into_response();
        let auth = Auth::from_request_parts(parts, state)
            .await
            .map_err(IntoResponse::into_response)?;
        let signed_out = || refuse(StatusCode::UNAUTHORIZED, "Authentication required");
        let Some(user_id) = auth
            .caller
            .id
            .filter(|_| auth.via_cookie && auth.caller.kind == CallerKind::User)
        else {
            return Err(refuse(StatusCode::FORBIDDEN, "A User session is required"));
        };
        let secret = session_cookie(&parts.headers, state.settings()).ok_or_else(signed_out)?;
        let session_id = login::session_id(state.pool(), &secret)
            .await
            .map_err(|error| internal(&error).into_response())?
            .ok_or_else(signed_out)?;
        Ok(Self {
            auth,
            user_id,
            id: session_id,
        })
    }
}

/// A 400 the approval page shows; it never sends the browser anywhere.
fn refuse_request(detail: &str) -> Response {
    no_store(ApiError::new(StatusCode::BAD_REQUEST, detail.to_owned()))
}

/// Whether `client_id` is an `https` URL, whatever the case of its scheme.
fn is_https_url(client_id: &str) -> bool {
    Url::parse(client_id).is_ok_and(|url| url.scheme() == "https")
}

/// Finds the client a `client_id` names.
async fn find_client(
    state: &AppState,
    user_id: i64,
    client_id: &str,
) -> RouteResult<Result<RegisteredClient, &'static str>> {
    let now = state.clock().now();
    if !is_https_url(client_id) {
        let found = if client_id.starts_with(CLIENT_ID_PREFIX) {
            store::find_client(state.pool(), client_id, now).await?
        } else {
            None
        };
        return Ok(found.ok_or("Unknown client. Connect again from your MCP client."));
    }
    if !state.settings().oauth_client_metadata {
        return Ok(Err(
            "Client metadata documents are turned off on this server",
        ));
    }
    let services = state.oauth();
    if !services.metadata.is_remembered(client_id, now) {
        let user = user_id.to_string();
        let limit = Limit::Address(Some(&user));
        if services.fetches.check(Route::Metadata, limit, now).is_err() {
            return Ok(Err("Too many clients to look up. Try again shortly."));
        }
    }
    Ok(services
        .metadata
        .client(client_id, now)
        .await
        .map_err(|error| {
            tracing::info!(
                name: "oauth.metadata.refused",
                reason = %error,
                "a client metadata document was not accepted",
            );
            "The client's metadata document could not be used"
        }))
}

/// What the approval page shows for an authorization request.
///
/// # Errors
///
/// Answers a database failure.
#[utoipa::path(get, path = "/api/oauth/authorize", tag = "oauth", params(("client_id" = String, Query), ("redirect_uri" = String, Query), ("response_type" = String, Query), ("code_challenge" = String, Query), ("code_challenge_method" = String, Query), ("state" = Option<String>, Query), ("scope" = Option<String>, Query), ("resource" = Option<String>, Query)), responses((status = 200, body = AuthorizeOut), (status = 400, description = "The request is shown, never redirected"), (status = 401, description = "No User session"), (status = 404, description = "MCP sign-in is off")),
    security(("session" = []))
)]
pub(crate) async fn authorize(
    Issuer(issuer): Issuer,
    State(state): State<AppState>,
    session: Session,
    RawQuery(query): RawQuery,
) -> RouteResult<Response> {
    let sent = match parameters(query.unwrap_or_default().as_bytes()) {
        Ok(sent) => sent,
        Err(detail) => return Ok(refuse_request(&detail)),
    };
    let field = |name: &str| sent.get(name).map(String::as_str);
    let (Some(client_id), Some(redirect_uri)) = (field("client_id"), field("redirect_uri")) else {
        return Ok(refuse_request("client_id and redirect_uri are required"));
    };
    if client_id.len() > metadata::CLIENT_ID_MAX {
        return Ok(refuse_request("client_id is too long"));
    }
    if field("response_type") != Some("code") {
        return Ok(refuse_request("response_type must be code"));
    }
    let challenge = field("code_challenge").filter(|challenge| pkce_form(challenge));
    let (Some(challenge), Some("S256")) = (challenge, field("code_challenge_method")) else {
        return Ok(refuse_request("PKCE with S256 is required"));
    };
    let echoed = field("state");
    if echoed.is_some_and(|value| value.len() > STATE_MAX) {
        return Ok(refuse_request("state is too long"));
    }
    if field("resource").is_some_and(|named| !oauth::is_resource(named, &issuer)) {
        return Ok(refuse_request("resource is not this MCP server"));
    }
    // A client that names no scope asks for everything, which the User can cut.
    let Ok(writes) = field("scope")
        .filter(|scope| !scope.trim().is_empty())
        .map_or(Ok(true), wants_write)
    else {
        return Ok(refuse_request("scope must name mcp:read or mcp:write"));
    };
    let client = match find_client(&state, session.user_id, client_id).await? {
        Ok(client) => client,
        Err(detail) => return Ok(refuse_request(detail)),
    };
    if !client
        .redirect_uris
        .iter()
        .any(|registered| redirect::matches(registered, redirect_uri))
    {
        return Ok(refuse_request(
            "redirect_uri is not one the client registered",
        ));
    }
    let resource = oauth::resource(&issuer);
    let request_id = store::store_request(
        state.pool(),
        store::NewRequest {
            session_id: session.id,
            user_id: session.user_id,
            client_id,
            client_name: &client.name,
            redirect_uri,
            state: echoed,
            code_challenge: challenge,
            resource: &resource,
            write_requested: writes,
        },
        state.clock().now(),
    )
    .await?;
    Ok(no_store(Json(AuthorizeOut {
        request_id,
        client: AuthorizeClientOut {
            verified_by_metadata: is_https_url(client_id),
            redirect_host: redirect::display_host(redirect_uri),
            name: client.name,
            id: client.client_id,
            uri: client.uri,
        },
        requested: if writes {
            McpAccess::Write
        } else {
            McpAccess::Read
        },
        can_write: AccessLevel::can_write(session.auth.caller.access),
    })))
}

/// What the User decided.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Choice {
    Approve,
    Deny,
}

/// The body of `POST /api/oauth/authorize`.
#[derive(Deserialize)]
pub(crate) struct DecisionBody {
    request_id: String,
    decision: Choice,
    read_only: bool,
}

/// Approves or denies an authorization request, once.
///
/// # Errors
///
/// Answers a database failure.
#[utoipa::path(post, path = "/api/oauth/authorize", tag = "oauth", request_body = Object, responses((status = 200, body = DecisionOut), (status = 400, description = "The request is spent, expired or another session's"), (status = 401, description = "No User session"), (status = 404, description = "MCP sign-in is off")),
    security(("session" = []))
)]
pub(crate) async fn decide(
    Issuer(issuer): Issuer,
    State(state): State<AppState>,
    session: Session,
    SecretJson(body): SecretJson<DecisionBody>,
) -> RouteResult<Response> {
    let decision = store::Decision {
        request_id: &body.request_id,
        session_id: session.id,
        user_id: session.user_id,
        approve: matches!(body.decision, Choice::Approve),
        read_only: body.read_only,
        ip: session.auth.client_ip.as_deref(),
    };
    let Some(decided) = store::decide(state.pool(), decision, state.clock().now()).await? else {
        return Ok(refuse_request(
            "This request is no longer valid. Connect again from your MCP client.",
        ));
    };
    let mut answer = form_urlencoded::Serializer::new(String::new());
    let _ = match &decided.code {
        Some(code) => answer.append_pair("code", code),
        None => answer.append_pair("error", "access_denied"),
    };
    if let Some(value) = &decided.state {
        let _ = answer.append_pair("state", value);
    }
    let _ = answer.append_pair("iss", &issuer);
    let separator = if decided.redirect_uri.contains('?') {
        '&'
    } else {
        '?'
    };
    Ok(no_store(Json(DecisionOut {
        redirect_to: format!("{}{separator}{}", decided.redirect_uri, answer.finish()),
    })))
}

/// The User's connected MCP clients.
///
/// # Errors
///
/// Answers a database failure.
#[utoipa::path(get, path = "/api/account/mcp-clients", tag = "account", responses((status = 200, body = McpClientListOut), (status = 401, description = "No User session"), (status = 404, description = "MCP sign-in is off")),
    security(("session" = []))
)]
pub(crate) async fn mcp_clients(
    _issuer: Issuer,
    State(state): State<AppState>,
    session: Session,
) -> RouteResult<Response> {
    let items = store::list_grants(state.pool(), session.user_id, state.clock().now())
        .await?
        .into_iter()
        .map(|grant| McpClientOut {
            id: grant.id,
            client_name: grant.client_name,
            read_only: grant.read_only,
            created_at: grant.created_at,
            last_used_at: grant.last_used_at,
        })
        .collect();
    Ok(no_store(Json(McpClientListOut { items })))
}

/// The path of one connected client.
#[derive(Debug, Clone, Copy, Deserialize)]
pub(crate) struct GrantPath {
    id: i64,
}

impl Validate for GrantPath {
    fn validate(&self) -> ApiResult<()> {
        Ok(())
    }
}

/// Disconnects one of the User's MCP clients.
///
/// # Errors
///
/// Answers 404 for a client that is not the User's, or a database failure.
#[utoipa::path(delete, path = "/api/account/mcp-clients/{id}", tag = "account", params(("id" = i64, Path, description = "The client's id")), responses((status = 204, description = "Disconnected"), (status = 401, description = "No User session"), (status = 404, description = "No such client, or MCP sign-in is off")),
    security(("session" = []))
)]
pub(crate) async fn disconnect(
    _issuer: Issuer,
    State(state): State<AppState>,
    session: Session,
    ApiPath(path): ApiPath<GrantPath>,
) -> RouteResult<Response> {
    let ended = store::disconnect(
        state.pool(),
        session.user_id,
        path.id,
        &session.auth.caller,
        session.auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    if !ended {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "MCP client not found").into());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}
