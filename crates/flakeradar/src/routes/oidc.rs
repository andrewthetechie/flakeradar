//! Provider login over HTTP: link preview, login start and the callback.
//!
//! The link secret travels only in request bodies, never in a query string.
//! The binding cookie is `flakeradar_oidc` with `Path=/api/auth/oidc` on HTTP,
//! and `__Host-flakeradar_oidc` with `Path=/` on HTTPS. It is `HttpOnly` and
//! `SameSite=Lax`. Callback refusals redirect to `/login?provider_error=<code>`;
//! the frontend maps the code to a message.

// Rust guideline compliant 2026-07-21

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::header::{CACHE_CONTROL, COOKIE, LOCATION, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use flakeradar_core::account::{LinkPreviewBody, LinkPreviewOut, OidcStartBody, OidcStartOut};
use flakeradar_core::auth::AuditOutcome;
use flakeradar_db::auth::{SESSION_TOTAL_DAYS, hash_secret, random_secret};
use flakeradar_db::federated::{self, SignInFacts, SignInOutcome, SignInRefusal};
use flakeradar_db::oidc_login::NewLoginRequest;
use flakeradar_db::{link, oidc_login};
use serde::Deserialize;
use serde_json::json;
use url::Url;

use crate::app::AppState;
use crate::caller::is_https;
use crate::error::{ApiError, RouteError, RouteResult};
use crate::login_guard::{Limit, Route};
use crate::oidc::{CallbackInput, ExpectedLogin, ProviderError};
use crate::routes::login::{
    BODY_LIMIT, Client, SecretJson, anonymous, cookie, record, same_site, too_many,
};

/// The browser-binding cookie name on HTTP.
pub(crate) const BINDING_COOKIE: &str = "flakeradar_oidc";
/// The browser-binding cookie name on HTTPS.
pub(crate) const SECURE_BINDING_COOKIE: &str = "__Host-flakeradar_oidc";
/// How long the browser-binding cookie and login request live, in seconds.
const BINDING_MAX_AGE: i64 = 600;
/// The longest return page the provider login stores.
///
/// A stored return page is echoed in a `Location` header, and 2048 bytes covers
/// every UI route with its query. Longer values answer `/`.
const RETURN_TARGET_MAX_BYTES: usize = 2048;

/// The open provider-login routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/auth/link", post(link_preview))
        .route("/api/auth/oidc/start", post(start))
        .route("/api/auth/oidc/callback", get(callback))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

fn binding_cookie_name(state: &AppState) -> &'static str {
    if is_https(state.settings()) {
        SECURE_BINDING_COOKIE
    } else {
        BINDING_COOKIE
    }
}

fn binding_cookie(state: &AppState, secret: &str, max_age: i64) -> String {
    let name = binding_cookie_name(state);
    if is_https(state.settings()) {
        format!("{name}={secret}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}; Secure")
    } else {
        format!("{name}={secret}; HttpOnly; SameSite=Lax; Path=/api/auth/oidc; Max-Age={max_age}")
    }
}

fn binding_secret(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let expected = binding_cookie_name(state);
    for value in headers.get_all(COOKIE) {
        let Ok(text) = value.to_str() else {
            continue;
        };
        for pair in text.split(';') {
            let Some((name, value)) = pair.trim().split_once('=') else {
                continue;
            };
            if name == expected {
                return Some(value.trim().to_owned());
            }
        }
    }
    None
}

fn append_cookie(response: &mut Response, value: &str) {
    if let Ok(header) = HeaderValue::from_str(value) {
        response.headers_mut().append(SET_COOKIE, header);
    }
}

fn error_redirect(state: &AppState, code: &str, clear_binding: bool) -> Response {
    let mut response = (
        StatusCode::SEE_OTHER,
        [(LOCATION, format!("/login?provider_error={code}"))],
    )
        .into_response();
    if clear_binding {
        append_cookie(&mut response, &binding_cookie(state, "", 0));
    }
    response
}

fn login_error(state: &AppState, code: &str) -> Response {
    error_redirect(state, code, true)
}

fn refused_login(state: &AppState, return_to: &str, session_cookie: &str) -> Response {
    let origin = state.settings().public_url.origin().unwrap_or_default();
    let target = safe_return_target(return_to, &origin);
    let mut response = (StatusCode::SEE_OTHER, [(LOCATION, target)]).into_response();
    append_cookie(&mut response, session_cookie);
    append_cookie(&mut response, &binding_cookie(state, "", 0));
    let _ = response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn check_limit(state: &AppState, client: &Client, route: Route) -> Option<Response> {
    let now = state.clock().now();
    if let Err(throttled) =
        state
            .signin()
            .guard
            .check(route, Limit::Address(client.ip.as_deref()), now)
    {
        return Some(too_many(throttled));
    }
    None
}

/// Answers the username a live single-use link names without consuming it.
///
/// # Errors
///
/// Answers a foreign Origin, a database failure, or a uniform 404 for an
/// unknown, used or expired link.
#[utoipa::path(post, path = "/api/auth/link", tag = "auth", request_body = LinkPreviewBody, responses((status = 200, body = LinkPreviewOut), (status = 404, description = "The link is unknown, used or expired"), (status = 429, description = "Too many attempts")),
    security(())
)]
pub(crate) async fn link_preview(
    State(state): State<AppState>,
    client: Client,
    SecretJson(body): SecretJson<LinkPreviewBody>,
) -> RouteResult<Response> {
    same_site(&state, &client).await?;
    if let Some(response) = check_limit(&state, &client, Route::LinkPreview) {
        return Ok(response);
    }
    let now = state.clock().now();
    match link::preview(state.pool(), &body.token, now).await? {
        Some(preview) => Ok(Json(LinkPreviewOut {
            username: preview.username,
        })
        .into_response()),
        None => Err(RouteError::NotFound(
            "This link is not valid or has expired".to_owned(),
        )),
    }
}

fn provider_start_error(error: &ProviderError) -> ApiError {
    match error {
        ProviderError::Unreachable | ProviderError::Timeout => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "The identity provider could not be reached",
        ),
        _ => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "The identity provider answered unusably",
        ),
    }
}

/// Starts a provider login and returns the authorization URL.
///
/// The returned URL holds only state, nonce and the PKCE challenge; a link
/// secret stays in the request body and is stored only as a link id.
///
/// # Errors
///
/// Answers a foreign Origin, a bad link, a provider failure or a database
/// failure.
#[utoipa::path(post, path = "/api/auth/oidc/start", tag = "auth", request_body = OidcStartBody, responses((status = 200, body = OidcStartOut), (status = 404, description = "Provider login is off or the link is unusable"), (status = 429, description = "Too many attempts"), (status = 502, description = "The identity provider answered unusably"), (status = 503, description = "The identity provider could not be reached")),
    security(())
)]
pub(crate) async fn start(
    State(state): State<AppState>,
    client: Client,
    SecretJson(body): SecretJson<OidcStartBody>,
) -> RouteResult<Response> {
    same_site(&state, &client).await?;
    if let Some(response) = check_limit(&state, &client, Route::OidcStart) {
        return Ok(response);
    }
    let Some(provider) = state.oidc().cloned() else {
        return Err(
            ApiError::new(StatusCode::NOT_FOUND, "Provider login is not configured").into(),
        );
    };
    let now = state.clock().now();
    let origin = state.settings().public_url.origin().unwrap_or_default();
    let return_to = safe_return_target(body.next.as_deref().unwrap_or(""), &origin);
    let link_id = match body.link.as_deref() {
        None => None,
        Some(token) => match link::preview(state.pool(), token, now).await? {
            Some(preview) => Some(preview.link_id),
            None => {
                return Err(RouteError::NotFound(
                    "This link is not valid or has expired".to_owned(),
                ));
            }
        },
    };
    let started = provider
        .start()
        .await
        .map_err(|error| provider_start_error(&error))?;
    let browser_secret = random_secret();
    oidc_login::store(
        state.pool(),
        &NewLoginRequest {
            state_hash: &hash_secret(&started.state),
            browser_hash: &hash_secret(&browser_secret),
            nonce: &started.nonce,
            pkce_verifier: &started.pkce_verifier,
            return_to: &return_to,
            link_id,
        },
        now,
    )
    .await?;
    Ok((
        [
            (
                SET_COOKIE,
                binding_cookie(&state, &browser_secret, BINDING_MAX_AGE),
            ),
            (CACHE_CONTROL, "no-store".to_owned()),
        ],
        Json(OidcStartOut {
            authorize_url: started.authorize_url.to_string(),
        }),
    )
        .into_response())
}

/// The query of the provider callback.
#[derive(Debug, Deserialize)]
pub(crate) struct CallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    iss: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

fn provider_error_code(error: &ProviderError) -> &'static str {
    match error {
        ProviderError::Unreachable | ProviderError::Timeout => "provider_unavailable",
        _ => "provider_failed",
    }
}

fn refusal_code(refusal: SignInRefusal) -> &'static str {
    match refusal {
        SignInRefusal::Disabled => "disabled",
        SignInRefusal::LinkUnknown => "link_unknown",
        SignInRefusal::LinkExpired => "link_expired",
        SignInRefusal::LinkUsed => "link_used",
        SignInRefusal::IdentityInUse => "identity_in_use",
        SignInRefusal::UnknownIdentity => "unknown_identity",
        SignInRefusal::LastLocalAdmin => "last_local_admin",
        SignInRefusal::UnknownGroups => "unknown_groups",
        SignInRefusal::NoGroupMatch => "no_group_match",
        SignInRefusal::UsernameMissing => "username_missing",
    }
}

async fn audit_refusal(state: &AppState, client: &Client, reason: &str) {
    let actor = anonymous("");
    let _ = record(
        state,
        &actor,
        client.ip.as_deref(),
        "login",
        AuditOutcome::Failed,
        json!({ "method": "provider", "reason": reason }),
    )
    .await;
}

/// Completes a provider login and starts a FlakeRadar session on success.
///
/// # Errors
///
/// Answers a database failure; provider and account refusals redirect to the
/// login page with a `provider_error` code.
#[utoipa::path(get, path = "/api/auth/oidc/callback", tag = "auth", params(("code" = Option<String>, Query, description = "The authorization code"), ("state" = Option<String>, Query, description = "The one-time state"), ("iss" = Option<String>, Query, description = "The issuer parameter when the provider sends it"), ("error" = Option<String>, Query, description = "The provider's error code when it refuses the login")), responses((status = 303, description = "Redirects to the return page or /login?provider_error=<code>"), (status = 429, description = "Too many attempts")),
    security(())
)]
pub(crate) async fn callback(
    State(state): State<AppState>,
    client: Client,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> RouteResult<Response> {
    let now = state.clock().now();
    if let Err(throttled) = state.signin().guard.check(
        Route::OidcCallback,
        Limit::Address(client.ip.as_deref()),
        now,
    ) {
        let mut response = too_many(throttled);
        append_cookie(&mut response, &binding_cookie(&state, "", 0));
        return Ok(response);
    }
    let Some(provider) = state.oidc().cloned() else {
        return Ok(login_error(&state, "provider_disabled"));
    };
    if query.error.is_some() {
        audit_refusal(&state, &client, "provider_refused").await;
        let matching = match (query.state.as_deref(), binding_secret(&state, &headers)) {
            (Some(state_value), Some(browser_secret)) => oidc_login::claim(
                state.pool(),
                &hash_secret(state_value),
                &hash_secret(&browser_secret),
                now,
            )
            .await?
            .is_some(),
            _ => false,
        };
        return Ok(error_redirect(&state, "provider_refused", matching));
    }
    let (Some(code), Some(state_value)) = (query.code.as_deref(), query.state.as_deref()) else {
        audit_refusal(&state, &client, "invalid_request").await;
        return Ok(login_error(&state, "invalid_request"));
    };
    let Some(browser_secret) = binding_secret(&state, &headers) else {
        audit_refusal(&state, &client, "login_expired").await;
        return Ok(login_error(&state, "login_expired"));
    };
    let Some(claimed) = oidc_login::claim(
        state.pool(),
        &hash_secret(state_value),
        &hash_secret(&browser_secret),
        now,
    )
    .await?
    else {
        audit_refusal(&state, &client, "login_expired").await;
        return Ok(login_error(&state, "login_expired"));
    };
    let identity = match provider
        .finish(
            CallbackInput {
                code,
                issuer: query.iss.as_deref(),
            },
            ExpectedLogin {
                nonce: &claimed.nonce,
                pkce_verifier: &claimed.pkce_verifier,
            },
            now,
        )
        .await
    {
        Ok(identity) => identity,
        Err(error) => {
            let reason = provider_error_code(&error);
            audit_refusal(&state, &client, reason).await;
            return Ok(login_error(&state, reason));
        }
    };
    let facts = SignInFacts {
        ip: client.ip.as_deref(),
        user_agent: client.user_agent.as_deref(),
        previous_secret: client.cookie.as_deref(),
    };
    let outcome = federated::sign_in(state.pool(), &identity, claimed.link_id, facts, now).await?;
    match outcome {
        SignInOutcome::SignedIn { secret, .. } => {
            let max_age = SESSION_TOTAL_DAYS * 24 * 60 * 60;
            let session_cookie = cookie(&state, &secret, max_age);
            Ok(refused_login(&state, &claimed.return_to, &session_cookie))
        }
        other => Ok(login_error(&state, outcome_error_code(&other))),
    }
}

/// The `provider_error` code a non-successful provider login redirects with.
fn outcome_error_code(outcome: &SignInOutcome) -> &'static str {
    match outcome {
        SignInOutcome::SignedIn { .. } => "",
        SignInOutcome::Refused(refusal) => refusal_code(*refusal),
        SignInOutcome::Busy => "provider_busy",
    }
}

/// The same-install return page the login page's `safeReturnTarget` accepts.
///
/// # Panics
///
/// Never panics; an unparseable origin or target answers `"/"`.
#[must_use]
pub(crate) fn safe_return_target(raw: &str, origin: &str) -> String {
    if raw.is_empty()
        || raw.len() > RETURN_TARGET_MAX_BYTES
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
    {
        return "/".to_owned();
    }
    let Ok(base) = Url::parse(origin) else {
        return "/".to_owned();
    };
    let Ok(url) = base.join(raw) else {
        return "/".to_owned();
    };
    if url.origin() != base.origin() {
        return "/".to_owned();
    }
    let mut out = url.path().to_owned();
    if let Some(query) = url.query() {
        out.push('?');
        out.push_str(query);
    }
    if let Some(fragment) = url.fragment() {
        out.push('#');
        out.push_str(fragment);
    }
    if out.starts_with("//") {
        return "/".to_owned();
    }
    out
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::header::SET_COOKIE;
    use axum::response::Response;

    use super::{append_cookie, safe_return_target};

    const ORIGIN: &str = "http://localhost:8000";

    #[test]
    fn outcome_codes_name_every_refusal_and_the_busy_wait() {
        use super::outcome_error_code;
        use flakeradar_db::federated::{SignInOutcome, SignInRefusal};
        for (refusal, code) in [
            (SignInRefusal::Disabled, "disabled"),
            (SignInRefusal::LinkUnknown, "link_unknown"),
            (SignInRefusal::LinkExpired, "link_expired"),
            (SignInRefusal::LinkUsed, "link_used"),
            (SignInRefusal::IdentityInUse, "identity_in_use"),
            (SignInRefusal::UnknownIdentity, "unknown_identity"),
            (SignInRefusal::LastLocalAdmin, "last_local_admin"),
            (SignInRefusal::UnknownGroups, "unknown_groups"),
            (SignInRefusal::NoGroupMatch, "no_group_match"),
            (SignInRefusal::UsernameMissing, "username_missing"),
        ] {
            assert_eq!(outcome_error_code(&SignInOutcome::Refused(refusal)), code);
        }
        assert_eq!(outcome_error_code(&SignInOutcome::Busy), "provider_busy");
        assert_eq!(
            outcome_error_code(&SignInOutcome::SignedIn {
                user_id: 1,
                secret: String::new(),
            }),
            ""
        );
    }

    #[test]
    fn a_cookie_value_with_a_control_character_is_not_attached() {
        let mut response = Response::new(Body::empty());
        append_cookie(&mut response, "flakeradar_oidc=ok");
        append_cookie(&mut response, "flakeradar_oidc=bad\nvalue");
        let cookies: Vec<_> = response.headers().get_all(SET_COOKIE).iter().collect();
        assert_eq!(cookies.len(), 1);
        assert_eq!(
            cookies.first().and_then(|value| value.to_str().ok()),
            Some("flakeradar_oidc=ok")
        );
    }

    #[test]
    fn keeps_same_origin_paths_with_their_query() {
        assert_eq!(safe_return_target("/account", ORIGIN), "/account");
        assert_eq!(
            safe_return_target("/?repo=x&view=jobs", ORIGIN),
            "/?repo=x&view=jobs"
        );
        assert_eq!(safe_return_target("/admin/users", ORIGIN), "/admin/users");
    }

    #[test]
    fn refuses_paths_that_are_not_same_origin() {
        assert_eq!(safe_return_target("", ORIGIN), "/");
        assert_eq!(safe_return_target("https://evil.example/", ORIGIN), "/");
        assert_eq!(safe_return_target("//evil.example", ORIGIN), "/");
        assert_eq!(safe_return_target("/\\evil.example", ORIGIN), "/");
        assert_eq!(safe_return_target("/\t/evil.example", ORIGIN), "/");
        assert_eq!(safe_return_target("/\n/evil.example", ORIGIN), "/");
        assert_eq!(safe_return_target("/\r/evil.example", ORIGIN), "/");
        for dotted in [
            "/..//evil.example",
            "/.%2e//evil.example",
            "/%2e%2e//evil.example",
            "/a/..//evil.example/x",
        ] {
            assert_eq!(safe_return_target(dotted, ORIGIN), "/", "{dotted}");
        }
        let long = format!("/{}?q={}", "a".repeat(2000), "b".repeat(2000));
        assert_eq!(safe_return_target(&long, ORIGIN), "/");
        assert_eq!(safe_return_target("/account", "not a url"), "/");
        assert_eq!(safe_return_target("http://[", ORIGIN), "/");
    }

    #[test]
    fn keeps_a_same_origin_target_as_path_query_and_fragment() {
        assert_eq!(safe_return_target("account", ORIGIN), "/account");
        assert_eq!(safe_return_target("/account#keys", ORIGIN), "/account#keys");
    }
}
