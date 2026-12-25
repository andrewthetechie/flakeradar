//! Caller resolution from the session cookie, X-API-Key or Bearer token.
//!
//! One resolver turns a request's credentials into a [`Caller`] with its Access
//! level and Scope, or answers 401. There is no anonymous or shared-token path:
//! a route that may answer without a Caller is named in [`crate::open`].

// Rust guideline compliant 2026-07-21

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::header::{AUTHORIZATION, COOKIE, HOST, ORIGIN};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode};
use flakeradar_core::auth::{AccessLevel, Caller, Scope};
use flakeradar_db::auth::{
    SECURE_SESSION_COOKIE, SESSION_COOKIE, resolve_session, resolve_token, token_of_secret,
};
use ipnet::IpNet;

use crate::app::AppState;
use crate::error::ApiError;
use crate::middleware::{API_KEY_HEADER, AUTHENTICATION_REQUIRED};
use crate::refusals::{self, AUTH_REFUSED};
use crate::settings::Settings;

/// A resolved Caller with the request facts its Audit entries carry.
#[derive(Debug, Clone)]
pub struct Auth {
    /// Who made the request.
    pub caller: Caller,
    /// The client's IP address, when the socket or a trusted proxy named it.
    pub client_ip: Option<String>,
    /// Whether the credential was the session cookie.
    pub via_cookie: bool,
}

impl Auth {
    /// Refuses a Caller that may not write `repo`, recording the denial.
    ///
    /// # Errors
    ///
    /// Returns the 403 [`ApiError`] when the Caller may not write there.
    pub async fn require_write_for(
        &self,
        state: &AppState,
        action: &'static str,
        target: Option<&str>,
        repo: &str,
    ) -> Result<(), ApiError> {
        if self.caller.can_write(repo) {
            return Ok(());
        }
        let error = if self.caller.scope.contains(repo) {
            ApiError::new(StatusCode::FORBIDDEN, "Forbidden")
        } else {
            ApiError::new(
                StatusCode::FORBIDDEN,
                "This credential does not cover that Repo.",
            )
        };
        self.record_denial(state, action, Some(repo), target).await;
        Err(error)
    }

    /// Refuses a Caller whose Access level is below write, recording the denial.
    ///
    /// # Errors
    ///
    /// Returns 403 when the Caller cannot write.
    pub async fn require_write_level_for(
        &self,
        state: &AppState,
        action: &'static str,
        repo: Option<&str>,
        target: Option<&str>,
    ) -> Result<(), ApiError> {
        if self.caller.access.can_write() {
            return Ok(());
        }
        self.record_denial(state, action, repo, target).await;
        Err(ApiError::new(StatusCode::FORBIDDEN, "Forbidden"))
    }

    /// Refuses a write only a User may make, recording the denial.
    ///
    /// # Errors
    ///
    /// Returns 403 when the Caller is a new API token.
    pub async fn require_human_write_for(
        &self,
        state: &AppState,
        action: &'static str,
        repo: Option<&str>,
        target: Option<&str>,
    ) -> Result<(), ApiError> {
        if self.caller.can_make_human_write() {
            return Ok(());
        }
        self.record_denial(state, action, repo, target).await;
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "This credential cannot make that decision",
        ))
    }

    /// Refuses a Caller whose Scope is not all Repos, recording the denial.
    ///
    /// # Errors
    ///
    /// Returns 403 when the Scope is limited.
    pub async fn require_all_repos_for(
        &self,
        state: &AppState,
        action: &'static str,
    ) -> Result<(), ApiError> {
        if self.caller.covers_all_repos() {
            return Ok(());
        }
        self.record_denial(state, action, None, None).await;
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "This endpoint requires a Scope of all Repos",
        ))
    }

    /// Refuses a request that is not an admin User session, recording the
    /// denial.
    ///
    /// # Errors
    ///
    /// Returns the 401 or 403 [`ApiError`].
    pub async fn require_admin_session_for(
        &self,
        state: &AppState,
        action: &'static str,
        target: Option<&str>,
    ) -> Result<(), ApiError> {
        if self.caller.is_admin_session() {
            return Ok(());
        }
        self.record_denial(state, action, None, target).await;
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "An admin User session is required",
        ))
    }

    /// Records one denied request in the Audit log through the refusal limit.
    pub async fn record_denial(
        &self,
        state: &AppState,
        action: &'static str,
        repo: Option<&str>,
        target: Option<&str>,
    ) {
        refusals::record_known(
            state,
            &self.caller,
            self.client_ip.as_deref(),
            action,
            repo,
            target,
        )
        .await;
    }
}

/// Resolves one request's Caller from its headers.
///
/// # Errors
///
/// Returns 401 for a missing or unusable credential and 403 for a
/// cookie-authenticated write without a matching Origin.
pub async fn resolve_request(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
    peer: Option<IpAddr>,
) -> Result<Auth, ApiError> {
    let now = state.clock().now();
    let proxies = state.settings().trusted_proxy_nets();
    let client_ip = client_ip(peer, headers, proxies);

    let api_key = headers
        .get(API_KEY_HEADER)
        .map(|value| value.to_str().map(str::to_owned));
    let authorization = headers
        .get(AUTHORIZATION)
        .map(|value| value.to_str().map(str::to_owned));
    let cookie = session_cookie(headers, state.settings());

    let bearer_presented = authorization.as_ref().is_some_and(|value| match value {
        Ok(text) => bearer_scheme(text),
        Err(_) => true,
    });
    let token_presented = api_key.is_some() || bearer_presented;
    if token_presented {
        let raw = match (&api_key, &authorization) {
            (Some(Ok(value)), _) => Some(value.clone()),
            (None, Some(Ok(value))) => bearer_token(value),
            _ => None,
        };
        let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
            return Err(refuse_credential(state, "invalid_token", client_ip.as_deref()).await);
        };
        match resolve_token(state.pool(), &raw, now).await {
            Ok(Some(found)) => {
                return Ok(Auth {
                    caller: Caller::api_token(
                        found.id,
                        found.name,
                        found.access,
                        found.scope,
                        found.secret_id,
                    ),
                    client_ip,
                    via_cookie: false,
                });
            }
            Ok(None) => {
                return Err(refuse_token(state, &raw, client_ip.as_deref()).await);
            }
            Err(error) => return Err(internal(&error)),
        }
    }

    if let Some(raw) = cookie {
        if raw.is_empty() {
            return Err(authentication_required());
        }
        let session = match resolve_session(
            state.pool(),
            &raw,
            now,
            state.settings().provider_login_max_age(),
        )
        .await
        {
            Ok(Some(session)) => session,
            Ok(None) => {
                return Err(
                    refuse_credential(state, "invalid_session", client_ip.as_deref()).await,
                );
            }
            Err(error) => return Err(internal(&error)),
        };
        if is_write(method) && !origin_matches(headers, state) {
            let user = Caller::user(
                session.user.id,
                session.user.username,
                session.access,
                session.scope,
            );
            refusals::record(
                state,
                AUTH_REFUSED,
                "foreign_origin",
                Some(&user),
                client_ip.as_deref(),
            )
            .await;
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "A cookie-authenticated write needs a matching Origin",
            ));
        }
        return Ok(Auth {
            caller: Caller::user(
                session.user.id,
                session.user.username,
                session.access,
                session.scope,
            ),
            client_ip,
            via_cookie: true,
        });
    }

    Err(authentication_required())
}

/// The 401 of a credential that was presented and refused, after auditing it.
async fn refuse_credential(state: &AppState, reason: &'static str, ip: Option<&str>) -> ApiError {
    refusals::record(state, AUTH_REFUSED, reason, None, ip).await;
    authentication_required()
}

/// [`refuse_credential`] for an API token, naming the token when the secret is
/// one of a token that is revoked, expired or rotated away.
async fn refuse_token(state: &AppState, secret: &str, ip: Option<&str>) -> ApiError {
    let known = match token_of_secret(state.pool(), secret).await {
        Ok(known) => known,
        Err(error) => return internal(&error),
    };
    let known = known.map(|(id, name, secret_id)| {
        Caller::api_token(
            id,
            name,
            AccessLevel::Read,
            Scope::Repos(BTreeSet::new()),
            secret_id,
        )
    });
    refusals::record(state, AUTH_REFUSED, "invalid_token", known.as_ref(), ip).await;
    authentication_required()
}

/// The one 401 a missing or invalid credential answers with.
#[must_use]
pub fn authentication_required() -> ApiError {
    ApiError::new(StatusCode::UNAUTHORIZED, AUTHENTICATION_REQUIRED)
}

/// The 500 a resolver lookup failure answers.
fn internal(error: &impl std::fmt::Display) -> ApiError {
    tracing::error!(
        name: "auth.resolve.failed",
        error = %error,
        "resolving the Caller failed",
    );
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
}

/// Whether an `Authorization` header names the Bearer scheme.
pub(crate) fn bearer_scheme(value: &str) -> bool {
    let scheme = value.split_once(' ').map_or(value, |(scheme, _)| scheme);
    scheme.eq_ignore_ascii_case("bearer")
}

/// Whether a request carries an `Authorization: Bearer …` header.
pub(crate) fn has_bearer_authorization(headers: &HeaderMap) -> bool {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(bearer_scheme)
}

/// The credentials of an `Authorization: Bearer …` header.
pub(crate) fn bearer_token(value: &str) -> Option<String> {
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim().to_owned())
}

/// Whether this instance is reached over HTTPS.
pub(crate) fn is_https(settings: &Settings) -> bool {
    settings.public_url.is_https()
}

/// The name of this instance's session cookie.
///
/// Only an HTTPS instance uses the `__Host-` name, which no other host or path
/// can set.
pub(crate) fn session_cookie_name(settings: &Settings) -> &'static str {
    if is_https(settings) {
        SECURE_SESSION_COOKIE
    } else {
        SESSION_COOKIE
    }
}

/// The session cookie's value from every `Cookie` header.
pub(crate) fn session_cookie(headers: &HeaderMap, settings: &Settings) -> Option<String> {
    let expected = session_cookie_name(settings);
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

/// Whether a request method can change state.
fn is_write(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// Whether the `Origin` header matches this instance or the configured origins.
pub(crate) fn origin_matches(headers: &HeaderMap, state: &AppState) -> bool {
    origin_matches_settings(headers, state.settings())
}

/// [`origin_matches`] over a [`Settings`] value, for the route and its tests.
fn origin_matches_settings(headers: &HeaderMap, settings: &Settings) -> bool {
    let Some(origin) = headers
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().trim_end_matches('/'))
    else {
        return false;
    };
    if origin.is_empty() || origin == "null" {
        return false;
    }
    if !settings.public_url.is_empty() {
        return settings
            .public_url
            .origin()
            .is_some_and(|expected| expected.eq_ignore_ascii_case(origin));
    }
    let Some(host) = headers.get(HOST).and_then(|value| value.to_str().ok()) else {
        return false;
    };
    origin.eq_ignore_ascii_case(&format!("http://{host}"))
        || origin.eq_ignore_ascii_case(&format!("https://{host}"))
}

/// The client IP from the socket peer, trusting `X-Forwarded-For` only when the
/// peer is one of the configured trusted proxies.
#[must_use]
pub fn client_ip(peer: Option<IpAddr>, headers: &HeaderMap, proxies: &[IpNet]) -> Option<String> {
    // A dual-stack socket names an IPv4 peer `::ffff:a.b.c.d`.
    let peer = peer?.to_canonical();
    if !proxies.iter().any(|net| net.contains(&peer)) {
        return Some(peer.to_string());
    }
    // Read the header lines and entries from right to left. What is left of an
    // unreadable line or entry came through it, so none of it is believed.
    for value in headers.get_all("x-forwarded-for").iter().rev() {
        let Some(text) = value.to_str().ok() else {
            return Some(peer.to_string());
        };
        for entry in text.split(',').rev() {
            let Some(address) = forwarded_address(entry) else {
                return Some(peer.to_string());
            };
            if !proxies.iter().any(|net| net.contains(&address)) {
                return Some(address.to_string());
            }
        }
    }
    Some(peer.to_string())
}

/// The address of one `X-Forwarded-For` entry, which may carry a port.
fn forwarded_address(entry: &str) -> Option<IpAddr> {
    let entry = entry.trim();
    entry
        .parse::<IpAddr>()
        .or_else(|_| entry.parse::<SocketAddr>().map(|socket| socket.ip()))
        .ok()
        .map(|address| address.to_canonical())
}

impl FromRequestParts<AppState> for Auth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(auth) = parts.extensions.get::<Self>() {
            return Ok(auth.clone());
        }
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip());
        resolve_request(state, &parts.headers, &parts.method, peer).await
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use axum::http::{HeaderMap, HeaderValue, StatusCode};
    use flakeradar_core::auth::{AccessLevel, Caller, Scope};
    use ipnet::IpNet;

    use super::{
        Auth, bearer_token, client_ip, origin_matches_settings, refuse_token, session_cookie,
    };
    use crate::settings::{PublicUrl, Settings};

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).expect("a header name"),
                HeaderValue::from_str(value).expect("a header value"),
            );
        }
        map
    }

    #[test]
    fn an_untrusted_peer_cannot_set_the_client_ip_header() {
        let forwarded = headers(&[("x-forwarded-for", "203.0.113.9")]);
        let peer: IpAddr = "198.51.100.2".parse().expect("an address");
        let proxies = vec!["10.0.0.0/8".parse::<IpNet>().expect("a CIDR")];
        assert_eq!(
            client_ip(Some(peer), &forwarded, &proxies),
            Some(peer.to_string())
        );
    }

    #[test]
    fn a_trusted_proxy_forwards_the_first_untrusted_address_from_the_right() {
        let forwarded = headers(&[("x-forwarded-for", "198.51.100.7, 10.1.2.3, 10.9.9.9")]);
        let peer: IpAddr = "10.0.0.5".parse().expect("an address");
        let proxies = vec!["10.0.0.0/8".parse::<IpNet>().expect("a CIDR")];
        assert_eq!(
            client_ip(Some(peer), &forwarded, &proxies),
            Some("198.51.100.7".to_owned())
        );
    }

    #[test]
    fn a_forwarded_chain_of_trusted_proxies_falls_back_to_the_peer() {
        let forwarded = headers(&[("x-forwarded-for", "10.1.2.3, 10.9.9.9")]);
        let peer: IpAddr = "10.0.0.5".parse().expect("an address");
        let proxies = vec!["10.0.0.0/8".parse::<IpNet>().expect("a CIDR")];
        assert_eq!(
            client_ip(Some(peer), &forwarded, &proxies),
            Some(peer.to_string())
        );
        assert_eq!(client_ip(None, &forwarded, &proxies), None);
        let bad = headers(&[("x-forwarded-for", "not-an-ip")]);
        assert_eq!(
            client_ip(Some(peer), &bad, &proxies),
            Some(peer.to_string())
        );
    }

    #[test]
    fn a_trusted_peer_without_a_forwarded_header_is_the_client() {
        let headers = HeaderMap::new();
        let peer: IpAddr = "10.0.0.5".parse().expect("an address");
        let proxies = vec!["10.0.0.0/8".parse::<IpNet>().expect("a CIDR")];
        assert_eq!(
            client_ip(Some(peer), &headers, &proxies),
            Some(peer.to_string())
        );
    }

    #[test]
    fn an_unreadable_forwarded_header_line_is_not_believed() {
        let mut forwarded = HeaderMap::new();
        forwarded.append(
            "x-forwarded-for",
            HeaderValue::from_bytes(b"198.51.100.7, \xff").expect("an opaque header value"),
        );
        let peer: IpAddr = "10.0.0.5".parse().expect("an address");
        let proxies = vec!["10.0.0.0/8".parse::<IpNet>().expect("a CIDR")];
        assert_eq!(
            client_ip(Some(peer), &forwarded, &proxies),
            Some(peer.to_string()),
            "nothing left of an unreadable header line is believed"
        );
    }

    #[test]
    fn ipv4_mapped_addresses_are_read_as_ipv4() {
        let proxies = vec!["10.0.0.0/8".parse::<IpNet>().expect("a CIDR")];
        let forwarded = headers(&[("x-forwarded-for", "::ffff:198.51.100.7, ::ffff:10.1.2.3")]);
        let peer: IpAddr = "::ffff:10.0.0.5".parse().expect("an address");
        assert_eq!(
            client_ip(Some(peer), &forwarded, &proxies),
            Some("198.51.100.7".to_owned())
        );
        let direct: IpAddr = "::ffff:203.0.113.9".parse().expect("an address");
        assert_eq!(
            client_ip(Some(direct), &forwarded, &proxies),
            Some("203.0.113.9".to_owned())
        );
    }

    #[test]
    fn a_public_url_origin_drops_its_path_and_normalizes_scheme_host_and_port() {
        for url in [
            "https://flake.example.com/app?x=1",
            "HTTPS://Flake.Example.com:443/app?x=1",
        ] {
            assert_eq!(
                PublicUrl::parse(url).origin().as_deref(),
                Some("https://flake.example.com"),
                "{url}"
            );
        }
        assert_eq!(PublicUrl::parse("not a url").origin(), None);
    }

    #[test]
    fn an_origin_must_match_the_host_public_url_or_configured_origins() {
        let settings = Settings {
            public_url: PublicUrl::parse("https://flake.example.com/app"),
            cors_origins: "http://localhost:5173".to_owned(),
            ..Settings::default()
        };
        assert!(!origin_matches_settings(&headers(&[]), &settings));
        assert!(!origin_matches_settings(
            &headers(&[("origin", "null")]),
            &settings
        ));
        assert!(!origin_matches_settings(
            &headers(&[("origin", "")]),
            &settings
        ));
        assert!(!origin_matches_settings(
            &headers(&[("origin", "https://other.example")]),
            &settings
        ));
        assert!(origin_matches_settings(
            &headers(&[
                ("host", "flake.example.com"),
                ("origin", "https://flake.example.com")
            ]),
            &settings
        ));
        assert!(
            !origin_matches_settings(
                &headers(&[
                    ("host", "flake.example.com"),
                    ("origin", "http://flake.example.com/")
                ]),
                &settings
            ),
            "a public URL pins the scheme; plain HTTP is not the configured origin"
        );
        assert!(origin_matches_settings(
            &headers(&[("origin", "https://flake.example.com")]),
            &settings
        ));
        assert!(!origin_matches_settings(
            &headers(&[("origin", "http://localhost:5173")]),
            &settings
        ));
        let no_public = Settings {
            public_url: PublicUrl::default(),
            ..Settings::default()
        };
        assert!(
            !origin_matches_settings(&headers(&[("origin", "http://localhost:5173")]), &no_public),
            "an Origin without a Host or public URL is not a same-origin write"
        );
    }

    #[test]
    fn the_cookie_header_parser_skips_other_cookies_and_broken_values() {
        let http = Settings::default();
        let https = Settings {
            public_url: PublicUrl::parse("https://flake.example.com"),
            ..Settings::default()
        };
        assert_eq!(
            session_cookie(
                &headers(&[("cookie", "a=1; flakeradar_session=secret; b=2")]),
                &http
            ),
            Some("secret".to_owned())
        );
        assert_eq!(
            session_cookie(
                &headers(&[("cookie", "__Host-flakeradar_session=secure")]),
                &https
            ),
            Some("secure".to_owned())
        );
        assert_eq!(
            session_cookie(&headers(&[("cookie", "broken; =; other=1")]), &http),
            None
        );
        let mut with_bad = HeaderMap::new();
        with_bad.append(
            "cookie",
            HeaderValue::from_bytes(b"\xFF").expect("a header"),
        );
        assert_eq!(session_cookie(&with_bad, &http), None);
    }

    #[test]
    fn bearer_tokens_need_the_scheme_and_a_value() {
        assert_eq!(bearer_token("Bearer abc"), Some("abc".to_owned()));
        assert_eq!(bearer_token("bearer  abc "), Some("abc".to_owned()));
        assert_eq!(bearer_token("Basic abc"), None);
        assert_eq!(bearer_token("abc"), None);
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one test covers every Auth policy helper and its refusal branches"
    )]
    async fn auth_helpers_enforce_read_write_human_all_and_admin_rules() {
        let db = flakeradar_test_support::TestDb::new()
            .await
            .expect("a test database");
        let state = crate::app::AppState::new(
            db.connection().clone(),
            std::sync::Arc::new(Settings::default()),
        )
        .expect("the app state builds");
        let read_limited = Auth {
            caller: Caller::user(
                1,
                "reader",
                AccessLevel::Read,
                Scope::from_repos(["acme/app".to_owned()]).expect("scope"),
            ),
            client_ip: None,
            via_cookie: true,
        };
        let write_on_read_scope = Auth {
            caller: Caller::api_token(
                2,
                "ci",
                AccessLevel::Write,
                Scope::from_repos(["acme/app".to_owned()]).expect("scope"),
                1,
            ),
            client_ip: None,
            via_cookie: false,
        };
        let read_only = Auth {
            caller: Caller::api_token(3, "ci", AccessLevel::Read, Scope::all(), 1),
            client_ip: None,
            via_cookie: false,
        };
        write_on_read_scope
            .require_write_for(&state, "report.upload", None, "acme/app")
            .await
            .expect("write in scope");
        assert_eq!(
            write_on_read_scope
                .require_write_for(&state, "report.upload", None, "acme/other")
                .await
                .expect_err("outside scope")
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            read_only
                .require_write_for(&state, "report.upload", None, "acme/app")
                .await
                .expect_err("read only")
                .status(),
            StatusCode::FORBIDDEN
        );
        write_on_read_scope
            .require_write_level_for(&state, "report.retry", None, None)
            .await
            .expect("write level");
        assert_eq!(
            read_only
                .require_write_level_for(&state, "report.retry", None, None)
                .await
                .expect_err("read only")
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            read_limited
                .require_human_write_for(&state, "test.quarantine", None, Some("1"))
                .await
                .expect_err("a read-only User cannot make a human write")
                .status(),
            StatusCode::FORBIDDEN
        );
        let token_human_refusal = Auth {
            caller: Caller::api_token(5, "ci", AccessLevel::Write, Scope::all(), 2),
            client_ip: None,
            via_cookie: false,
        };
        assert_eq!(
            token_human_refusal
                .require_human_write_for(&state, "test.quarantine", None, Some("1"))
                .await
                .expect_err("token")
                .status(),
            StatusCode::FORBIDDEN
        );
        Auth {
            caller: Caller::user(6, "root", AccessLevel::Admin, Scope::all()),
            client_ip: None,
            via_cookie: true,
        }
        .require_human_write_for(&state, "test.quarantine", None, None)
        .await
        .expect("an admin User may make a human write");
        read_only
            .require_all_repos_for(&state, "read.metrics")
            .await
            .expect("all repos");
        assert_eq!(
            write_on_read_scope
                .require_all_repos_for(&state, "read.metrics")
                .await
                .expect_err("limited")
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            read_only
                .require_admin_session_for(&state, "user.create", None)
                .await
                .expect_err("not admin")
                .status(),
            StatusCode::FORBIDDEN
        );
        let admin = Auth {
            caller: Caller::user(4, "root", AccessLevel::Admin, Scope::all()),
            client_ip: None,
            via_cookie: true,
        };
        admin
            .require_admin_session_for(&state, "user.create", None)
            .await
            .expect("admin");
    }

    #[tokio::test]
    async fn a_failed_token_lookup_while_refusing_a_token_answers_500_and_logs() {
        use flakeradar_test_support::{CapturedLog, TestDb};
        use sea_orm::ConnectionTrait as _;

        let db = TestDb::new().await.expect("a test database");
        db.connection()
            .execute_unprepared("ALTER TABLE api_token_secrets RENAME TO api_token_secrets_hidden")
            .await
            .expect("the secret table is hidden");
        let state = crate::app::AppState::new(
            db.connection().clone(),
            std::sync::Arc::new(Settings::default()),
        )
        .expect("the app state builds");
        let (error, logged) =
            CapturedLog::during_call(refuse_token(&state, "flkr_unknown", None)).await;
        assert_eq!(
            error.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "a lookup failure while refusing a token is a server error, not a 401: {logged}"
        );
        assert!(
            logged.contains("resolving the Caller failed"),
            "the resolver failure is logged: {logged}"
        );
    }
}
