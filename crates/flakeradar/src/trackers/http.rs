//! One HTTP policy for every Tracker call: address validation, scrubbing,
//! bounded responses and manual redirects that never leak a credential.

// Rust guideline compliant 2026-07-21

use std::time::Duration;

use flakeradar_core::tracker::TrackerKind;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method};
use serde_json::Value;
use tracing::Instrument as _;
use url::Url;

use crate::telemetry::spans::{self, Peer};

/// The total deadline for one Tracker call, including redirects.
///
/// One small REST call normally answers well under a second. Fifteen seconds
/// bounds a hung connection and is also the longest a shutdown waits for an
/// in-flight issue write.
pub const TIMEOUT_SECONDS: u64 = 15;

/// The largest response body read from a Tracker.
///
/// Issue and check answers are small JSON documents; two MiB leaves room for a
/// plugin state batch while keeping a hostile or broken server from exhausting
/// memory.
pub const RESPONSE_LIMIT_BYTES: usize = 2 * 1024 * 1024;

/// How many characters of scrubbed text an error or log line keeps.
pub const ERROR_TEXT_MAX: usize = 300;

/// The most redirects a read call follows.
pub const MAX_REDIRECTS: usize = 5;

/// The longest Tracker address an admin may store, in characters.
pub const ADDRESS_MAX_CHARS: usize = 2048;

/// Why an admin-typed Tracker address is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    /// The address is empty.
    #[error("address is required")]
    Empty,
    /// The address is longer than the limit.
    #[error("address must be at most {ADDRESS_MAX_CHARS} characters")]
    TooLong,
    /// The address holds whitespace or a control character.
    #[error("address must not contain whitespace or control characters")]
    Whitespace,
    /// The address is not an absolute URL.
    #[error("address must be an absolute http:// or https:// URL")]
    Invalid,
    /// The scheme is not http or https.
    #[error("address must start with http:// or https://")]
    Scheme,
    /// The URL has no host.
    #[error("address must name a host")]
    Host,
    /// The URL carries a username or password.
    #[error("address must not contain a username or password")]
    UserInfo,
    /// The URL carries a query or fragment.
    #[error("address must not contain a query or fragment")]
    QueryOrFragment,
}

/// Validates and normalizes an admin-typed Tracker address.
///
/// Private, loopback and IP-literal hosts are allowed because only admins set
/// the address. The path may name a subpath; a trailing slash is removed.
///
/// # Errors
///
/// Returns [`AddressError`] for a malformed, unsafe or unsupported address.
pub fn validate_address(raw: &str) -> Result<String, AddressError> {
    if raw.is_empty() {
        return Err(AddressError::Empty);
    }
    if raw.chars().count() > ADDRESS_MAX_CHARS {
        return Err(AddressError::TooLong);
    }
    if raw.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err(AddressError::Whitespace);
    }
    let parsed = Url::parse(raw).map_err(|_error| AddressError::Invalid)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AddressError::Scheme);
    }
    if parsed.host().is_none() {
        return Err(AddressError::Host);
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AddressError::UserInfo);
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(AddressError::QueryOrFragment);
    }
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
}

/// Replaces credentials in `text` with `***`, without cutting it.
///
/// The exact token is removed first, so a token that crosses a later cut cannot
/// survive in fragments; a `Bearer <value>` header is then masked whatever its
/// case. Response bodies keep their full length because callers parse them;
/// [`scrub`] cuts text that is only read as an excerpt.
#[must_use]
pub fn mask(text: &str, token: &str) -> String {
    let cleaned = if token.is_empty() {
        text.to_owned()
    } else {
        text.replace(token, "***")
    };
    scrub_bearer(&cleaned)
}

/// Replaces credentials in `text` with `***`, makes controls spaces and cuts to [`ERROR_TEXT_MAX`].
///
/// The exact token is removed first, so a token that crosses the cut cannot
/// survive in fragments; a `Bearer <value>` header is then masked whatever its
/// case. Control characters become spaces so a plugin answer cannot forge a
/// log line or send terminal escape sequences.
#[must_use]
pub fn scrub(text: &str, token: &str) -> String {
    mask(text, token)
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(ERROR_TEXT_MAX)
        .collect()
}

/// Replaces each case-insensitive `Bearer <value>` with `Bearer ***`.
fn scrub_bearer(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes
            .get(index..index + 6)
            .is_some_and(|word| word.eq_ignore_ascii_case(b"bearer"))
        {
            let after_word = index + 6;
            let mut value = after_word;
            while let Some(ch) = text.get(value..).and_then(|rest| rest.chars().next()) {
                if !ch.is_whitespace() {
                    break;
                }
                value += ch.len_utf8();
            }
            if value > after_word && value < bytes.len() {
                out.push_str("Bearer ***");
                while let Some(ch) = text.get(value..).and_then(|rest| rest.chars().next()) {
                    if ch.is_whitespace() {
                        break;
                    }
                    value += ch.len_utf8();
                }
                index = value;
                continue;
            }
        }
        let Some(ch) = text.get(index..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// One Tracker HTTP response after redirect handling.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    /// The final status, including a redirect response that was not followed.
    pub status: u16,
    /// The final response headers.
    pub headers: HeaderMap,
    /// The response body as text, with credentials masked but not cut.
    pub text: String,
    /// The URL that produced the final answer.
    pub final_url: String,
    /// The `Location` header, when the answer was a redirect.
    pub location: Option<String>,
    /// Whether a redirect to another origin was left unfollowed because a
    /// credential was present.
    pub cross_origin_redirect: bool,
    /// Whether at least one redirect was followed before the final answer.
    pub redirected: bool,
}

/// A call that never produced a usable Tracker answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HttpError {
    /// A URL in the redirect chain is not an acceptable http(s) URL.
    #[error("invalid Tracker URL: {0}")]
    Address(String),
    /// The call could not reach the server or timed out.
    #[error("Tracker request failed: {0}")]
    Transport(String),
    /// The response body exceeded the cap.
    #[error("Tracker response exceeded {RESPONSE_LIMIT_BYTES} bytes")]
    TooLarge,
    /// The redirect chain exceeded the hop limit.
    #[error("Tracker redirected more than {MAX_REDIRECTS} times")]
    TooManyRedirects,
}

/// The HTTP client every Tracker call uses.
#[derive(Debug, Clone)]
pub struct Http {
    client: Client,
    peer: Option<Peer>,
}

impl Http {
    /// Builds the one client with no automatic redirects and the shared deadline.
    ///
    /// # Errors
    ///
    /// Returns the client builder's error when the TLS backend cannot initialize.
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            client: build_client()?,
            peer: None,
        })
    }

    /// Tags this client with the Tracker kind its outbound spans name.
    #[must_use]
    pub(crate) fn for_peer(mut self, peer: Peer) -> Self {
        self.peer = Some(peer);
        self
    }

    /// Builds an HTTP wrapper over a caller-provided client builder.
    ///
    /// # Errors
    ///
    /// Returns the builder's error.
    pub fn with_client_build(
        build: impl FnOnce() -> anyhow::Result<Client>,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            client: build()?,
            peer: None,
        })
    }

    /// The underlying client, for a caller that needs only its configuration.
    #[must_use]
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Sends one request under the shared redirect, size and credential rules.
    ///
    /// Writes never follow a redirect. Reads follow a redirect with the
    /// credential only when its origin equals the origin of the initial request,
    /// and follow cross-origin redirects only when no credential is attached.
    ///
    /// # Errors
    ///
    /// Returns [`HttpError`] when the address is invalid, the response is too
    /// large, the redirect limit is exceeded or the call fails to answer.
    pub async fn send(
        &self,
        method: Method,
        url: &str,
        token: Option<&str>,
        extra_headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<HttpResponse, HttpError> {
        let deadline = tokio::time::timeout(
            Duration::from_secs(TIMEOUT_SECONDS),
            self.send_inner(method, url, token, extra_headers, body),
        );
        match deadline.await {
            Ok(result) => result,
            Err(_elapsed) => Err(HttpError::Transport("the request timed out".to_owned())),
        }
    }

    async fn send_inner(
        &self,
        method: Method,
        url: &str,
        token: Option<&str>,
        extra_headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<HttpResponse, HttpError> {
        let initial = request_url(url)?;
        let base_origin = initial.origin().ascii_serialization();
        let mut current = initial;
        let write = !matches!(method, Method::GET | Method::HEAD);
        for hop in 0..=MAX_REDIRECTS {
            match self
                .send_hop(
                    &method,
                    &current,
                    token,
                    extra_headers,
                    body,
                    &base_origin,
                    write,
                    hop,
                )
                .await?
            {
                Hop::Final(response) => return Ok(response),
                Hop::Follow(target) => current = target,
            }
        }
        Err(HttpError::TooManyRedirects)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one hop carries the request policy, the current address and the hop number"
    )]
    async fn send_hop(
        &self,
        method: &Method,
        current: &Url,
        token: Option<&str>,
        extra_headers: &[(&str, &str)],
        body: Option<&Value>,
        base_origin: &str,
        write: bool,
        hop: usize,
    ) -> Result<Hop, HttpError> {
        let span = self.peer.map_or_else(tracing::Span::none, |peer| {
            let template = template(peer, current.path());
            spans::outbound(method, peer, Some(current), template)
        });
        let guard = spans::OutboundGuard::new(&span);
        async {
            let operation = self.client.request(method.clone(), current.clone());
            let request = match build_request(operation, token, extra_headers, body) {
                Ok(request) => request,
                Err(error) => {
                    guard.finish(None);
                    return Err(error);
                }
            };
            let response = match request.send().await {
                Ok(response) => response,
                Err(error) => {
                    guard.finish(None);
                    return Err(HttpError::Transport(transport_text(
                        error,
                        token.unwrap_or(""),
                    )));
                }
            };
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let location = headers
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let bytes = match read_limited_body(response, token.unwrap_or("")).await {
                Ok(bytes) => bytes,
                Err(BodyFailure::TooLarge) => {
                    guard.fail(Some(status), "too_large");
                    return Err(HttpError::TooLarge);
                }
                Err(BodyFailure::Transport(message)) => {
                    guard.fail(Some(status), "transport");
                    return Err(HttpError::Transport(message));
                }
            };
            let text = mask(&String::from_utf8_lossy(&bytes), token.unwrap_or(""));
            after_response(
                &guard,
                status,
                headers,
                text,
                location,
                current,
                base_origin,
                write,
                token,
                hop,
            )
        }
        .instrument(span)
        .await
    }
}

/// Handles one answered hop: a final answer, a follow, or a redirect refusal.
#[expect(
    clippy::too_many_arguments,
    reason = "one hop carries the request policy, the guard and the current address"
)]
fn after_response(
    guard: &spans::OutboundGuard,
    status: u16,
    headers: HeaderMap,
    text: String,
    location: Option<String>,
    current: &Url,
    base_origin: &str,
    write: bool,
    token: Option<&str>,
    hop: usize,
) -> Result<Hop, HttpError> {
    let redirect = matches!(status, 301 | 302 | 303 | 307 | 308);
    if redirect && let Some(location_value) = location.as_deref() {
        let Some(target) = current.join(location_value).ok() else {
            guard.fail(Some(status), "transport");
            return Err(HttpError::Address(
                "redirect has an invalid Location".to_owned(),
            ));
        };
        if let Err(error) = validate_request_url(&target) {
            guard.fail(Some(status), "transport");
            return Err(error);
        }
        let target_origin = target.origin().ascii_serialization();
        let different_origin = target_origin != base_origin;
        let has_credential = token.is_some_and(|value| !value.is_empty());
        if write {
            guard.finish(Some(status));
            return Ok(final_hop(
                status,
                headers,
                text,
                location,
                current,
                different_origin && has_credential,
                hop > 0,
            ));
        }
        if different_origin && has_credential {
            guard.finish(Some(status));
            return Ok(final_hop(
                status,
                headers,
                text,
                location,
                current,
                true,
                hop > 0,
            ));
        }
        if hop == MAX_REDIRECTS {
            guard.fail(Some(status), "transport");
            return Err(HttpError::TooManyRedirects);
        }
        guard.finish(Some(status));
        return Ok(Hop::Follow(target));
    }
    guard.finish(Some(status));
    Ok(final_hop(
        status,
        headers,
        text,
        location,
        current,
        false,
        hop > 0,
    ))
}

/// One final outbound answer as a `Hop`.
fn final_hop(
    status: u16,
    headers: HeaderMap,
    text: String,
    location: Option<String>,
    current: &Url,
    cross_origin_redirect: bool,
    redirected: bool,
) -> Hop {
    Hop::Final(HttpResponse {
        status,
        headers,
        text,
        final_url: current.as_str().to_owned(),
        location,
        cross_origin_redirect,
        redirected,
    })
}
/// Adds the credential, the extra headers and the JSON body to one request.
fn build_request(
    mut request: reqwest::RequestBuilder,
    token: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: Option<&Value>,
) -> Result<reqwest::RequestBuilder, HttpError> {
    for (name, value) in extra_headers {
        let header = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_error| HttpError::Address("bad request header".to_owned()))?;
        let header_value = HeaderValue::from_str(value)
            .map_err(|_error| HttpError::Address("bad request header value".to_owned()))?;
        request = request.header(header, header_value);
    }
    if let Some(token) = token.filter(|value| !value.is_empty())
        && let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}"))
    {
        request = request.header(AUTHORIZATION, value);
    }
    if let Some(body) = body {
        request = request.header(CONTENT_TYPE, "application/json").json(body);
    }
    Ok(request)
}

/// Why a bounded body read stopped.
enum BodyFailure {
    /// The response body passed [`RESPONSE_LIMIT_BYTES`].
    TooLarge,
    /// The connection failed while reading the body.
    Transport(String),
}

/// Reads a response body up to [`RESPONSE_LIMIT_BYTES`].
async fn read_limited_body(
    mut response: reqwest::Response,
    token: &str,
) -> Result<Vec<u8>, BodyFailure> {
    if response
        .content_length()
        .is_some_and(|length| length > RESPONSE_LIMIT_BYTES as u64)
    {
        return Err(BodyFailure::TooLarge);
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if bytes.len().saturating_add(chunk.len()) > RESPONSE_LIMIT_BYTES {
                    return Err(BodyFailure::TooLarge);
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(bytes),
            Err(error) => return Err(BodyFailure::Transport(transport_text(error, token))),
        }
    }
}

/// What one hop of a request does next.
enum Hop {
    /// The final answer, or a redirect this policy does not follow.
    Final(HttpResponse),
    /// The same-origin address a read follows to.
    Follow(Url),
}

/// The fixed templates of GitHub's paths, none carrying a Repo name.
const GITHUB_TEMPLATES: &[&str] = &[
    "/user",
    "/repos/{owner}/{repo}",
    "/repos/{owner}/{repo}/issues",
    "/repos/{owner}/{repo}/issues/{number}",
    "/repos/{owner}/{repo}/issues/{number}/comments",
];

/// The fixed templates of GitLab's paths, none carrying a project name.
const GITLAB_TEMPLATES: &[&str] = &[
    "/api/v4/user",
    "/api/v4/projects/{project}",
    "/api/v4/projects/{project}/issues",
    "/api/v4/projects/{project}/issues/{iid}",
    "/api/v4/projects/{project}/issues/{iid}/notes",
];

/// The fixed templates of Forgejo's paths, none carrying a Repo name.
const FORGEJO_TEMPLATES: &[&str] = &[
    "/api/v1/repos/issues/search",
    "/api/v1/repos/{owner}/{repo}/issues/pinned",
    "/api/v1/repos/{owner}/{repo}/labels",
    "/api/v1/repos/{owner}/{repo}/issues",
    "/api/v1/repos/{owner}/{repo}/issues/{number}",
    "/api/v1/repos/{owner}/{repo}/issues/{number}/labels",
    "/api/v1/repos/{owner}/{repo}/issues/{number}/labels/{label}",
    "/api/v1/repos/{owner}/{repo}/issues/{number}/comments",
];

/// The fixed templates of the plugin contract's paths.
const PLUGIN_TEMPLATES: &[&str] = &[
    "/v1/describe",
    "/v1/issues",
    "/v1/issues/comment",
    "/v1/issues/close",
    "/v1/issues/reopen",
    "/v1/issues/find",
    "/v1/issues/states",
];

/// The fixed path template one Tracker call matches, or `None`.
///
/// The template matches a suffix of whole segments, so a Tracker address with
/// a path prefix still gets its template. The longest match wins, so a Repo
/// named like a path part cannot select a shorter template. A Repo or project
/// name is a wildcard segment, and no part of the real path is ever recorded.
fn template(peer: Peer, path: &str) -> Option<&'static str> {
    let templates: &[&str] = match peer {
        Peer::Tracker(TrackerKind::GitHub) => GITHUB_TEMPLATES,
        Peer::Tracker(TrackerKind::GitLab) => GITLAB_TEMPLATES,
        Peer::Tracker(TrackerKind::Forgejo) => FORGEJO_TEMPLATES,
        Peer::Tracker(TrackerKind::Plugin) => PLUGIN_TEMPLATES,
        _ => return None,
    };
    templates
        .iter()
        .copied()
        .filter(|pattern| matches_template(pattern, path))
        .max_by_key(|pattern| pattern.matches('/').count())
}

/// Whether whole segments at the end of `path` match `template`.
fn matches_template(template: &str, path: &str) -> bool {
    let expected: Vec<&str> = template.trim_start_matches('/').split('/').collect();
    let actual: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if actual.len() < expected.len() {
        return false;
    }
    let start = actual.len() - expected.len();
    actual.iter().skip(start).zip(expected).all(|(got, want)| {
        if want.starts_with('{') {
            !got.is_empty()
        } else {
            *got == want
        }
    })
}

/// The scrubbed text of a transport failure, naming a timeout plainly.
fn transport_text(error: reqwest::Error, token: &str) -> String {
    if error.is_timeout() {
        return "the request timed out".to_owned();
    }
    scrub(&error.without_url().to_string(), token)
}

/// Builds the one client with the shared timeout, user agent and manual redirects.
///
/// # Errors
///
/// Returns the client builder's error when the TLS backend cannot initialize.
pub fn build_client() -> anyhow::Result<Client> {
    Ok(Client::builder()
        .timeout(Duration::from_secs(TIMEOUT_SECONDS))
        .user_agent(format!("flakeradar/{}", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

/// Parses and checks one request URL, which may include a query but no userinfo.
fn request_url(raw: &str) -> Result<Url, HttpError> {
    let parsed = Url::parse(raw).map_err(|_error| HttpError::Address("not a URL".to_owned()))?;
    validate_request_url(&parsed)?;
    Ok(parsed)
}

fn validate_request_url(url: &Url) -> Result<(), HttpError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(HttpError::Address(
            "scheme must be http or https".to_owned(),
        ));
    }
    if url.host().is_none() {
        return Err(HttpError::Address("host is missing".to_owned()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(HttpError::Address("userinfo is not allowed".to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use reqwest::Method;
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{ERROR_TEXT_MAX, Http, RESPONSE_LIMIT_BYTES, validate_address};

    const TOKEN: &str = "ghs_super_secret_token_value_1234567890";

    #[test]
    fn a_template_matches_the_whole_path_of_each_tracker_kind() {
        use flakeradar_core::tracker::TrackerKind;

        use crate::telemetry::spans::{OidcCall, Peer};

        let cases = [
            (
                TrackerKind::GitHub,
                "/repos/acme/issues/issues",
                "/repos/{owner}/{repo}/issues",
            ),
            (
                TrackerKind::GitHub,
                "/repos/acme/projects/issues/12/comments",
                "/repos/{owner}/{repo}/issues/{number}/comments",
            ),
            (
                TrackerKind::GitLab,
                "/api/v4/projects/acme%2Fapp/issues/7/notes",
                "/api/v4/projects/{project}/issues/{iid}/notes",
            ),
            (
                TrackerKind::Forgejo,
                "/api/v1/repos/acme/issues/issues/3/labels/4",
                "/api/v1/repos/{owner}/{repo}/issues/{number}/labels/{label}",
            ),
            (
                TrackerKind::Plugin,
                "/v1/issues/comment",
                "/v1/issues/comment",
            ),
        ];
        for (kind, path, expected) in cases {
            assert_eq!(
                super::template(Peer::Tracker(kind), path),
                Some(expected),
                "{kind:?} {path}"
            );
            let template = super::template(Peer::Tracker(kind), path).expect("a template");
            assert!(!template.contains("acme"), "{template}");
            assert!(!template.starts_with("/repos/acme"), "{template}");
        }
        for path in [
            "/repos/acme/app/issues/12/comments/extra",
            "/repos/issues/app/issues/12/unknown",
        ] {
            assert_eq!(
                super::template(Peer::Tracker(TrackerKind::GitHub), path),
                None,
                "{path}"
            );
        }
        assert_eq!(
            super::template(Peer::Tracker(TrackerKind::GitHub), "/repos/acme/app"),
            Some("/repos/{owner}/{repo}")
        );
        assert_eq!(
            super::template(Peer::Oidc(OidcCall::Discovery), "/v1/describe"),
            None
        );
        assert_eq!(
            super::template(Peer::Tracker(TrackerKind::Plugin), "/v1/describe"),
            Some("/v1/describe")
        );
        assert!(!super::matches_template("/a/{}/{}", "/a//b"));
        assert!(!super::matches_template("/a/{}", "/a/b/c"));
    }

    #[test]
    fn a_prefixed_base_matches_a_template_and_a_repo_named_like_a_part_stays_out() {
        use flakeradar_core::tracker::TrackerKind;

        use crate::telemetry::spans::Peer;

        let cases = [
            (
                TrackerKind::GitHub,
                "/api/v3/repos/acme/app/issues",
                "/repos/{owner}/{repo}/issues",
            ),
            (
                TrackerKind::GitLab,
                "/gitlab/api/v4/projects/acme%2Fapp/issues/7",
                "/api/v4/projects/{project}/issues/{iid}",
            ),
            (
                TrackerKind::Forgejo,
                "/forgejo/api/v1/repos/issues/search",
                "/api/v1/repos/issues/search",
            ),
            (
                TrackerKind::Plugin,
                "/flakeradar/v1/describe",
                "/v1/describe",
            ),
        ];
        for (kind, path, expected) in cases {
            assert_eq!(
                super::template(Peer::Tracker(kind), path),
                Some(expected),
                "{kind:?} {path}"
            );
        }
        for path in [
            "/repos/repos/app/issues",
            "/api/v3/repos/repos/app/issues",
            "/repos/acme/issues/issues",
            "/repos/issues/app/issues/12/comments",
        ] {
            let template = super::template(Peer::Tracker(TrackerKind::GitHub), path)
                .expect("the path names a known endpoint");
            assert!(
                template.starts_with("/repos/{owner}/{repo}/"),
                "{path}: {template}"
            );
            assert!(!template.contains("acme"), "{template}");
        }
    }

    #[test]
    fn addresses_accept_private_and_subpaths_but_refuse_bad_urls() {
        assert_eq!(
            validate_address("http://127.0.0.1:8080/git/").expect("a private address"),
            "http://127.0.0.1:8080/git"
        );
        for bad in [
            "",
            "ftp://example.com",
            "https://user:pass@example.com",
            "https://example.com/?a=1",
            "https://example.com/#part",
            "https://example.com/with space",
            "not a url",
        ] {
            assert!(validate_address(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn mask_keeps_the_whole_body_while_hiding_credentials() {
        let body = format!(
            "{{\"number\": 7, \"note\": \"{TOKEN}\", \"pad\": \"{}\"}}",
            "x".repeat(400)
        );
        let masked = super::mask(&body, TOKEN);
        assert!(masked.len() > ERROR_TEXT_MAX, "mask does not cut");
        assert!(!masked.contains(TOKEN), "{masked}");
        assert!(masked.contains("\"number\": 7"), "{masked}");
    }

    #[test]
    fn scrub_hides_the_token_and_bearer_headers_before_the_cut() {
        let raw = format!(
            "Authorization: bearer {TOKEN}; echo {TOKEN}; {}",
            "x".repeat(400)
        );
        let text = super::scrub(&raw, TOKEN);
        assert!(!text.contains(TOKEN), "{text}");
        assert!(!text.to_ascii_lowercase().contains("bearer ghs_"), "{text}");
        assert!(text.chars().count() <= ERROR_TEXT_MAX);
        let bearer = super::scrub("Bearer a-token-here and bearer another", TOKEN);
        assert_eq!(bearer, "Bearer *** and Bearer ***");
    }

    #[test]
    fn scrub_bearer_handles_unicode_around_the_header() {
        assert_eq!(
            super::scrub("é bearer tok-é\n日本語", ""),
            "é Bearer *** 日本語"
        );
        assert_eq!(super::scrub("Bearer\tval", ""), "Bearer ***");
        assert_eq!(super::scrub("bearer", ""), "bearer");
    }

    #[test]
    fn scrub_turns_control_characters_into_spaces() {
        let scrubbed = super::scrub("forged\nlog\u{1b}[31mred\u{7}tail", "");
        assert_eq!(scrubbed, "forged log [31mred tail");
        assert!(!scrubbed.chars().any(char::is_control), "{scrubbed:?}");
    }

    #[tokio::test]
    async fn a_write_never_follows_a_redirect() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/next"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/next"))
            .respond_with(ResponseTemplate::new(201))
            .mount(&server)
            .await;
        let http = Http::new().expect("client");
        let answer = http
            .send(
                Method::POST,
                &format!("{}/start", server.uri()),
                Some(TOKEN),
                &[],
                Some(&json!({"x": 1})),
            )
            .await
            .expect("the 302 answers");
        assert_eq!(answer.status, 302);
        assert_eq!(server.received_requests().await.expect("record").len(), 1);
    }

    #[tokio::test]
    async fn a_same_origin_read_follows_with_the_credential() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/next"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/next"))
            .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;
        let http = Http::new().expect("client");
        let answer = http
            .send(
                Method::GET,
                &format!("{}/start", server.uri()),
                Some(TOKEN),
                &[],
                None,
            )
            .await
            .expect("the read follows");
        assert_eq!(answer.status, 200);
        assert_eq!(answer.text, "ok");
    }

    #[tokio::test]
    async fn a_cross_origin_read_without_a_credential_follows_and_with_one_stops() {
        let target = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/final"))
            .respond_with(ResponseTemplate::new(200).set_body_string("arrived"))
            .mount(&target)
            .await;
        let start = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/go"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/final", target.uri()).as_str()),
            )
            .mount(&start)
            .await;
        let http = Http::new().expect("client");
        let with_credential = http
            .send(
                Method::GET,
                &format!("{}/go", start.uri()),
                Some(TOKEN),
                &[],
                None,
            )
            .await
            .expect("the response answers");
        assert_eq!(with_credential.status, 302);
        assert!(with_credential.cross_origin_redirect);
        assert!(target.received_requests().await.expect("record").is_empty());

        let without = http
            .send(Method::GET, &format!("{}/go", start.uri()), None, &[], None)
            .await
            .expect("the read follows");
        assert_eq!(without.status, 200);
        assert_eq!(without.text, "arrived");
    }

    #[test]
    fn more_address_and_request_url_refusals() {
        let too_long = format!("https://example.com/{}", "a".repeat(2048));
        assert!(matches!(
            validate_address(&too_long),
            Err(super::AddressError::TooLong)
        ));
        for address in [
            "http://user@example.com",
            "http://:pass@example.com",
            "https://user:@example.com",
        ] {
            assert!(matches!(
                validate_address(address),
                Err(super::AddressError::UserInfo)
            ));
        }
        let ftp = url::Url::parse("ftp://example.com").expect("a URL");
        assert!(matches!(
            super::validate_request_url(&ftp),
            Err(super::HttpError::Address(_))
        ));
        for text in [
            "http://user:pass@example.com",
            "http://user@example.com",
            "http://:pass@example.com",
        ] {
            let userinfo = url::Url::parse(text).expect("a URL");
            assert!(matches!(
                super::validate_request_url(&userinfo),
                Err(super::HttpError::Address(_))
            ));
        }
    }

    #[test]
    fn scrub_bearer_leaves_an_empty_or_unfinished_header_alone() {
        assert_eq!(super::scrub("Bearer ", ""), "Bearer ");
        assert_eq!(super::scrub("bearer   ", ""), "bearer   ");
        assert_eq!(super::scrub("Bearer\tval", ""), "Bearer ***");
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one stub server covers the redirect and request-refusal cases"
    )]
    async fn redirect_edge_cases_and_bad_headers_are_reported() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/noloc"))
            .respond_with(ResponseTemplate::new(302))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/badloc"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "http://[::1"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/bad-target"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", "ftp://example.com/next"),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/loop"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/loop"))
            .mount(&server)
            .await;
        let http = Http::new().expect("client");
        let answer = http
            .send(
                Method::GET,
                &format!("{}/noloc", server.uri()),
                None,
                &[],
                None,
            )
            .await
            .expect("a redirect without Location is the answer");
        assert_eq!(answer.status, 302);
        let bad = http
            .send(
                Method::GET,
                &format!("{}/badloc", server.uri()),
                None,
                &[],
                None,
            )
            .await
            .expect_err("an invalid Location is refused");
        assert!(matches!(bad, super::HttpError::Address(_)), "{bad}");
        let refused_target = http
            .send(
                Method::GET,
                &format!("{}/bad-target", server.uri()),
                None,
                &[],
                None,
            )
            .await
            .expect_err("a redirect to a non-http target is refused");
        assert!(
            matches!(refused_target, super::HttpError::Address(_)),
            "{refused_target}"
        );
        let looped = http
            .send(
                Method::GET,
                &format!("{}/loop", server.uri()),
                None,
                &[],
                None,
            )
            .await
            .expect_err("too many redirects are refused");
        assert!(
            matches!(looped, super::HttpError::TooManyRedirects),
            "{looped}"
        );
        let bad_name = http
            .send(
                Method::GET,
                &format!("{}/noloc", server.uri()),
                None,
                &[("bad header", "x")],
                None,
            )
            .await
            .expect_err("an invalid header name is refused");
        assert!(
            matches!(bad_name, super::HttpError::Address(_)),
            "{bad_name}"
        );
        let bad_value = http
            .send(
                Method::GET,
                &format!("{}/noloc", server.uri()),
                None,
                &[("x-bad", "a\nb")],
                None,
            )
            .await
            .expect_err("an invalid header value is refused");
        assert!(
            matches!(bad_value, super::HttpError::Address(_)),
            "{bad_value}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_tracker_request_that_never_answers_times_out() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let address = listener.local_addr().expect("the address");
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.expect("a connection");
            std::future::pending::<()>().await;
        });
        let http = Http::with_client_build(|| Ok(reqwest::Client::builder().build()?))
            .expect("the client builds");
        let began = tokio::time::Instant::now();
        let error = http
            .send(
                Method::GET,
                &format!("http://{address}/slow"),
                None,
                &[],
                None,
            )
            .await
            .expect_err("the deadline is enforced");
        assert!(
            matches!(&error, super::HttpError::Transport(message) if message == "the request timed out"),
            "{error:?}"
        );
        assert_eq!(
            began.elapsed(),
            std::time::Duration::from_secs(super::TIMEOUT_SECONDS)
        );
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn a_response_over_the_cap_is_refused() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/big"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("x".repeat(RESPONSE_LIMIT_BYTES + 1)),
            )
            .mount(&server)
            .await;
        let http = Http::new().expect("client");
        let error = http
            .send(
                Method::GET,
                &format!("{}/big", server.uri()),
                Some(TOKEN),
                &[],
                None,
            )
            .await
            .expect_err("over the cap is refused");
        assert!(matches!(error, super::HttpError::TooLarge), "{error}");
    }
}
