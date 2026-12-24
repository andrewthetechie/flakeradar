//! The GitLab REST v4 client, and the one classifier of what it answered.
//!
//! Every call is one request against the REST API with a Bearer token, read as
//! an [`Answer`] whatever the status. [`Answer::classify`] turns that answer
//! into the one [`Verdict`] every operation reads, so a status is judged in one
//! place. Nothing here logs the token; the credential lives in [`Secret`] and
//! reaches a request header only.

// Rust guideline compliant 2026-07-21

use std::fmt;
use std::time::{Duration, SystemTime};

use anyhow::Context as _;
use flakeradar_core::tracker::TrackerKind;
use reqwest::header::HeaderMap;
use reqwest::{Client, Method};
use serde_json::{Value, json};

use crate::settings::Secret;
use crate::telemetry::spans::Peer;
use crate::trackers::http::{Http, HttpError};
use crate::trackers::policy::Verdict;

/// The GitLab REST API path below a server's web address.
pub const API_PATH: &str = "/api/v4";

/// The largest issue description GitLab accepts, in characters.
pub const BODY_MAX_CHARS: usize = 1_048_576;

/// How many issue ids one list call asks about.
pub const STATE_BATCH: usize = 100;

/// One HTTP answer, whatever its status.
#[derive(Clone)]
pub struct Answer {
    status: u16,
    headers: HeaderMap,
    body: Option<Value>,
    token: Secret,
    location: Option<String>,
    final_url: Option<String>,
    cross_origin_redirect: bool,
    redirected: bool,
}

impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Answer")
            .field("status", &self.status)
            .field("cross_origin_redirect", &self.cross_origin_redirect)
            .field("redirected", &self.redirected)
            .finish_non_exhaustive()
    }
}

/// A request that never reached GitLab.
#[derive(Debug, thiserror::Error)]
#[error("GitLab request failed: {message}")]
pub struct TransportError {
    /// The failure text, with the URL removed so a token-bearing base URL cannot leak.
    pub message: String,
}

impl Answer {
    /// One answer, with its body parsed the single time every accessor reads it.
    #[must_use]
    pub fn new(status: u16, headers: HeaderMap, text: &str) -> Self {
        let body = serde_json::from_str::<Value>(text).ok();
        Self {
            status,
            headers,
            body,
            token: Secret::new(String::new()),
            location: None,
            final_url: None,
            cross_origin_redirect: false,
            redirected: false,
        }
    }

    /// `text` with credentials masked and capped for a log line or detail.
    #[must_use]
    pub(crate) fn scrubbed(&self, text: &str) -> String {
        crate::trackers::http::scrub(text, self.token.expose())
    }

    /// The redirect target, when the answer was a redirect.
    #[must_use]
    pub fn location(&self) -> Option<&str> {
        self.location.as_deref()
    }

    /// The URL that produced the final answer, when a request read one.
    #[must_use]
    pub fn final_url(&self) -> Option<&str> {
        self.final_url.as_deref()
    }

    /// Whether a cross-origin redirect was left unfollowed because a credential
    /// was attached.
    #[must_use]
    pub fn cross_origin_redirect(&self) -> bool {
        self.cross_origin_redirect
    }

    /// Whether the answer arrived after following a redirect.
    #[must_use]
    pub fn redirected(&self) -> bool {
        self.redirected
    }

    /// The status code the answer carried.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.status
    }

    /// Classifies this answer into the one verdict every operation reads.
    #[must_use]
    pub fn classify(&self, success: Success) -> Verdict {
        if self.status == 429 {
            return Verdict::RateLimited;
        }
        match self.status {
            401 => Verdict::Unauthorized,
            403 => Verdict::RepoDenied,
            404 => Verdict::NotFound,
            410 => Verdict::Gone,
            status if (200..300).contains(&status) => {
                if status == success.status() {
                    Verdict::Accepted
                } else {
                    Verdict::Other
                }
            }
            _ => Verdict::Other,
        }
    }

    /// The body as the JSON object it holds, or `None` when it is not one.
    #[must_use]
    pub fn json_object(&self) -> Option<&Value> {
        self.body.as_ref().filter(|value| value.is_object())
    }

    /// The body as the JSON array it holds, or `None` when it is not one.
    #[must_use]
    pub fn json_array(&self) -> Option<&[Value]> {
        self.body
            .as_ref()
            .and_then(Value::as_array)
            .map(Vec::as_slice)
    }

    /// The `Retry-After` wait a 429 asked for, from seconds or an HTTP-date.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        self.retry_after_at(SystemTime::now())
    }

    /// The `Retry-After` wait measured against `now`.
    #[must_use]
    pub(crate) fn retry_after_at(&self, now: SystemTime) -> Option<Duration> {
        let raw = self.headers.get("retry-after")?.to_str().ok()?.trim();
        if let Ok(seconds) = raw.parse::<u64>() {
            return Some(Duration::from_secs(seconds));
        }
        let at = httpdate::parse_http_date(raw).ok()?;
        Some(at.duration_since(now).unwrap_or(Duration::ZERO))
    }

    /// The remaining rate limit, as a log line prints it.
    #[must_use]
    pub fn remaining_text(&self) -> String {
        let value = self
            .headers
            .get("ratelimit-remaining")
            .or_else(|| self.headers.get("x-ratelimit-remaining"))
            .and_then(|value| value.to_str().ok())
            .unwrap_or("unknown");
        self.scrubbed(value)
    }
}

/// The status one call's success carries, and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Success {
    /// A create or a note: `201`.
    Created,
    /// A read or an update: `200`.
    Fetched,
}

impl Success {
    /// The status code this success carries.
    #[must_use]
    fn status(self) -> u16 {
        match self {
            Self::Created => 201,
            Self::Fetched => 200,
        }
    }
}

/// The GitLab REST client, with its base URL injectable for a test.
#[derive(Clone)]
pub struct Api {
    http: Http,
    base: String,
    token: Secret,
}

impl fmt::Debug for Api {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Api")
            .field("base", &self.base)
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

/// Formats a transport failure without a credential or URL.
fn scrubbed_transport(error: &HttpError, token: &str) -> String {
    match error {
        HttpError::Address(message) => format!("invalid GitLab URL: {message}"),
        HttpError::TooLarge | HttpError::TooManyRedirects | HttpError::Transport(_) => {
            crate::trackers::http::scrub(&error.to_string(), token)
        }
    }
}

/// URL-encodes a project or group path for one path segment.
fn encoded_project(destination: &str) -> String {
    form_urlencoded::byte_serialize(destination.as_bytes()).collect()
}

fn project_path(destination: &str) -> String {
    format!("/projects/{}", encoded_project(destination))
}

/// The REST base for a stored GitLab web address.
#[must_use]
pub fn rest_base(address: &str) -> String {
    let trimmed = address.trim_end_matches('/');
    if trimmed.ends_with(API_PATH) {
        trimmed.to_owned()
    } else {
        format!("{trimmed}{API_PATH}")
    }
}

/// The query string for one list-issues call.
fn list_issues_query(iids: &[i32]) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair("per_page", &STATE_BATCH.to_string());
    query.append_pair("state", "all");
    for iid in iids {
        query.append_pair("iids[]", &iid.to_string());
    }
    query.finish()
}

impl Api {
    /// A client over a stored GitLab address, presenting `token`.
    ///
    /// # Errors
    ///
    /// Returns an error when the client cannot be built.
    pub fn new(token: Secret, address: &str) -> anyhow::Result<Self> {
        Self::with_client_build(token, address, crate::trackers::http::build_client)
    }

    /// The same client, with `build` making the HTTP client instead.
    ///
    /// # Errors
    ///
    /// Returns `build`'s error, contexted with what could not be built.
    pub fn with_client_build(
        token: Secret,
        address: &str,
        build: impl FnOnce() -> anyhow::Result<Client>,
    ) -> anyhow::Result<Self> {
        let http = Http::with_client_build(build).context("building the GitLab HTTP client")?;
        Ok(Self::from_http(token, address, http))
    }

    /// A client over an existing shared HTTP builder.
    #[must_use]
    pub(crate) fn from_http(token: Secret, address: &str, http: Http) -> Self {
        Self {
            http: http.for_peer(Peer::Tracker(TrackerKind::GitLab)),
            base: rest_base(address),
            token,
        }
    }

    /// A client against the public GitLab service.
    ///
    /// # Errors
    ///
    /// Returns an error when the client cannot be built; see [`Api::new`].
    pub fn production(token: Secret) -> anyhow::Result<Self> {
        Self::new(token, "https://gitlab.com")
    }

    /// The REST base this client talks to.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Answer, TransportError> {
        let url = format!("{}{path}", self.base);
        let answer = self
            .http
            .send(
                method,
                &url,
                Some(self.token.expose()),
                &[("Accept", "application/json")],
                body.as_ref(),
            )
            .await
            .map_err(|error| TransportError {
                message: scrubbed_transport(&error, self.token.expose()),
            })?;
        let mut parsed = Answer::new(answer.status, answer.headers, &answer.text);
        parsed.token = self.token.clone();
        parsed.location = answer.location;
        parsed.final_url = Some(answer.final_url);
        parsed.cross_origin_redirect = answer.cross_origin_redirect;
        parsed.redirected = answer.redirected;
        Ok(parsed)
    }

    pub(super) async fn get_user(&self) -> Result<Answer, TransportError> {
        self.send(Method::GET, "/user", None).await
    }

    pub(super) async fn create_issue(
        &self,
        destination: &str,
        title: &str,
        description: &str,
        label: &str,
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::POST,
            &format!("{}/issues", project_path(destination)),
            Some(json!({
                "title": title,
                "description": description,
                "labels": label,
            })),
        )
        .await
    }

    pub(super) async fn get_issue(
        &self,
        destination: &str,
        iid: i32,
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::GET,
            &format!("{}/issues/{iid}", project_path(destination)),
            None,
        )
        .await
    }

    pub(super) async fn list_issues(
        &self,
        destination: &str,
        iids: &[i32],
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::GET,
            &format!(
                "{}/issues?{}",
                project_path(destination),
                list_issues_query(iids)
            ),
            None,
        )
        .await
    }

    pub(super) async fn comment(
        &self,
        destination: &str,
        iid: i32,
        body: &str,
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::POST,
            &format!("{}/issues/{iid}/notes", project_path(destination)),
            Some(json!({"body": body})),
        )
        .await
    }

    pub(super) async fn update_issue(
        &self,
        destination: &str,
        iid: i32,
        body: Value,
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::PUT,
            &format!("{}/issues/{iid}", project_path(destination)),
            Some(body),
        )
        .await
    }

    pub(super) async fn get_project(&self, destination: &str) -> Result<Answer, TransportError> {
        self.send(Method::GET, &project_path(destination), None)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::{Answer, Success};
    use crate::settings::Secret;
    use crate::trackers::policy::Verdict;
    use reqwest::header::{HeaderMap, HeaderValue};
    use std::time::Duration;

    fn answer_with_retry_after(value: &str) -> Answer {
        let mut headers = HeaderMap::new();
        headers.insert(
            "retry-after",
            HeaderValue::from_str(value).expect("a header value"),
        );
        Answer::new(429, headers, "")
    }

    #[test]
    fn retry_after_reads_seconds_an_http_date_a_past_date_and_garbage() {
        let now =
            httpdate::parse_http_date("Wed, 23 Dec 2026 12:00:00 GMT").expect("a fixed instant");
        assert_eq!(
            answer_with_retry_after("60").retry_after_at(now),
            Some(Duration::from_secs(60)),
            "an integer is seconds from now"
        );
        assert_eq!(
            answer_with_retry_after("Wed, 23 Dec 2026 12:02:00 GMT").retry_after_at(now),
            Some(Duration::from_secs(120)),
            "an HTTP-date is the wait until that instant"
        );
        assert_eq!(
            answer_with_retry_after("Wed, 23 Dec 2026 11:59:00 GMT").retry_after_at(now),
            Some(Duration::ZERO),
            "a date already past asks for no wait"
        );
        assert_eq!(
            answer_with_retry_after("soon").retry_after_at(now),
            None,
            "a value that is neither is unusable"
        );
        assert_eq!(
            Answer::new(429, HeaderMap::new(), "").retry_after_at(now),
            None
        );
    }

    #[test]
    fn classify_maps_every_status_and_success_pair() {
        for (status, success, expected) in [
            (200, Success::Fetched, Verdict::Accepted),
            (201, Success::Created, Verdict::Accepted),
            (200, Success::Created, Verdict::Other),
            (201, Success::Fetched, Verdict::Other),
            (204, Success::Fetched, Verdict::Other),
            (429, Success::Fetched, Verdict::RateLimited),
            (429, Success::Created, Verdict::RateLimited),
            (401, Success::Fetched, Verdict::Unauthorized),
            (403, Success::Fetched, Verdict::RepoDenied),
            (404, Success::Fetched, Verdict::NotFound),
            (410, Success::Fetched, Verdict::Gone),
            (500, Success::Fetched, Verdict::Other),
            (301, Success::Fetched, Verdict::Other),
        ] {
            let answer = Answer::new(status, HeaderMap::new(), "");
            assert_eq!(answer.classify(success), expected, "{status} {success:?}");
        }
    }

    #[test]
    fn answer_accessors_and_debug_report_redirect_state_without_the_token() {
        let mut answer = Answer::new(302, HeaderMap::new(), "");
        answer.token = Secret::new("secret-token");
        answer.location = Some("https://elsewhere.example/final".to_owned());
        answer.final_url = Some("https://gitlab.example/final".to_owned());
        answer.cross_origin_redirect = true;
        answer.redirected = true;
        assert_eq!(answer.status(), 302);
        assert_eq!(answer.location(), Some("https://elsewhere.example/final"));
        assert_eq!(answer.final_url(), Some("https://gitlab.example/final"));
        assert!(answer.cross_origin_redirect());
        assert!(answer.redirected());
        let debug = format!("{answer:?}");
        assert!(debug.contains("302"), "{debug}");
        assert!(debug.contains("cross_origin_redirect: true"), "{debug}");
        assert!(debug.contains("redirected: true"), "{debug}");
        assert!(!debug.contains("secret-token"), "{debug}");

        let plain = Answer::new(200, HeaderMap::new(), "not json");
        assert_eq!(plain.location(), None);
        assert_eq!(plain.final_url(), None);
        assert!(!plain.cross_origin_redirect());
        assert!(!plain.redirected());
        assert!(plain.json_object().is_none());
        assert!(plain.json_array().is_none());

        let array = Answer::new(200, HeaderMap::new(), "[1,2]");
        assert!(array.json_object().is_none());
        assert_eq!(array.json_array().map(<[serde_json::Value]>::len), Some(2));

        let object = Answer::new(200, HeaderMap::new(), "{\"a\":1}");
        assert!(object.json_object().is_some());
        assert!(object.json_array().is_none());
    }
}
