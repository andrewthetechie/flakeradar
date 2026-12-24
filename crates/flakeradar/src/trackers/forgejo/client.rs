//! The Forgejo REST client and the one classifier of what it answered.
//!
//! Every call is one request against the REST API v1, read as an [`Answer`]
//! whatever the status; a request that nothing answers is the only error.
//! [`Answer::classify`] turns that answer into the one [`Verdict`] every
//! operation reads, so a status is judged in exactly one place.
//!
//! Nothing here logs the token: the credential lives in [`Secret`] and reaches a
//! request header only. `reqwest` errors have their URL removed before they reach
//! a log line, for the reason the Webhook sender does.

// Rust guideline compliant 2026-07-21

use std::fmt;
use std::time::Duration;

use anyhow::Context as _;
use flakeradar_core::dto::MAX_ISSUE_NUMBER;
use flakeradar_core::tracker::TrackerKind;
use reqwest::header::HeaderMap;
use reqwest::{Client, Method};
use serde_json::{Value, json};

use crate::settings::Secret;
use crate::telemetry::spans::Peer;
use crate::trackers::http::{Http, HttpError};
use crate::trackers::policy::Verdict;

/// The path every Forgejo REST v1 call hangs under.
pub const API_PATH: &str = "/api/v1";

/// The number of labels one page asks for.
///
/// Forgejo pages every list endpoint. Fifty is the largest page the API
/// documents for most lists, so a destination with more labels is found on a
/// later page instead of being missed and created a second time.
pub(super) const PAGE_LIMIT: usize = 50;

/// The largest number of label pages one lookup reads.
///
/// Fifty pages of fifty labels is 2,500 labels, far above any real project.
/// The bound keeps a broken server that repeats a full page from looping
/// forever; a longer list fails loudly instead.
pub(super) const MAX_LABEL_PAGES: usize = 50;

/// The color given to a label FlakeRadar creates on a destination.
///
/// Forgejo requires a color when it creates a label, and the value is the
/// documented example from its create-label endpoint.
pub(super) const LABEL_COLOR: &str = "#00aabb";

/// One HTTP answer, whatever its status.
///
/// The body is kept as the JSON value it held, when it parsed, and the token
/// stays here so text decoded from JSON can be scrubbed after decoding.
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

/// A request that never reached Forgejo.
#[derive(Debug, thiserror::Error)]
#[error("Forgejo request failed: {message}")]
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
    ///
    /// `success` is the status this call's success carries: `201` for a create,
    /// a comment or an edit, `200` for a read, and `204` for a delete. Any other
    /// 2xx is [`Verdict::Other`], which each operation treats as a failure of its
    /// own.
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

    /// The body as a JSON object, or `None` when it is not one.
    #[must_use]
    pub fn json_object(&self) -> Option<&serde_json::Map<String, Value>> {
        self.body.as_ref()?.as_object()
    }

    /// The body as a JSON array, or `None` when it is not one.
    #[must_use]
    pub fn json_array(&self) -> Option<&[Value]> {
        self.body.as_ref()?.as_array().map(Vec::as_slice)
    }

    /// The number of a created or fetched issue, or `None` when the body does not hold one.
    #[must_use]
    pub fn issue_number(&self) -> Option<i32> {
        let number = self.json_object()?.get("number")?.as_i64()?;
        (1..=MAX_ISSUE_NUMBER)
            .contains(&number)
            .then(|| i32::try_from(number).ok())
            .flatten()
    }

    /// The state a fetched issue reports.
    #[must_use]
    pub fn issue_state(&self) -> Option<String> {
        let state = self.json_object()?.get("state")?.as_str()?.to_owned();
        Some(state)
    }

    /// Whether the fetched issue is really a pull request.
    ///
    /// Forgejo numbers pull requests beside issues, and an issue read of a pull
    /// request answers its issue shape with `pull_request` set.
    #[must_use]
    pub fn is_pull_request(&self) -> bool {
        self.json_object()
            .and_then(|object| object.get("pull_request"))
            .is_some_and(|value| !value.is_null())
    }

    /// The full repository name an issue belongs to, from its `repository` field.
    #[must_use]
    pub fn repository_full_name(&self) -> Option<String> {
        let name = self
            .json_object()?
            .get("repository")?
            .get("full_name")?
            .as_str()?
            .trim();
        (!name.is_empty()).then(|| name.to_owned())
    }

    /// Whether one issue answer carries a label by numeric ID or exact name.
    #[must_use]
    pub fn has_label(&self, id: Option<i64>, name: &str) -> bool {
        let labels = match self.json_array() {
            Some(labels) => labels,
            None => self
                .json_object()
                .and_then(|object| object.get("labels"))
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice),
        };
        labels.iter().any(|label| {
            let object = label.as_object();
            let id_match = id.is_some_and(|wanted| {
                object
                    .and_then(|object| object.get("id"))
                    .and_then(Value::as_i64)
                    == Some(wanted)
            });
            let name_match = object
                .and_then(|object| object.get("name"))
                .and_then(Value::as_str)
                .is_some_and(|got| got == name);
            id_match || name_match
        })
    }

    /// The numeric ID of one label answer, when it carries a positive ID.
    #[must_use]
    pub fn label_id(&self) -> Option<i64> {
        let id = self.json_object()?.get("id")?.as_i64()?;
        (id > 0).then_some(id)
    }

    /// The name of one label answer.
    #[must_use]
    pub fn label_name(&self) -> Option<&str> {
        self.json_object()?.get("name")?.as_str()
    }

    /// The message a Forgejo error body carries, or why it had none.
    #[must_use]
    pub fn error_message(&self) -> String {
        let Some(object) = self.json_object() else {
            return "non-JSON answer".to_owned();
        };
        if let Some(message) = object
            .get("message")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
        {
            return message.to_owned();
        }
        if let Some(error) = object
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|errors| errors.first())
            .and_then(Value::as_str)
            .filter(|error| !error.is_empty())
        {
            return error.to_owned();
        }
        "answer without a message".to_owned()
    }

    /// The remaining rate limit header, as a log line prints it.
    #[must_use]
    pub fn remaining_text(&self) -> String {
        let value = self
            .headers
            .get("x-ratelimit-remaining")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("unknown");
        self.scrubbed(value)
    }

    /// How long a `Retry-After` response asked the caller to wait.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        let value = self
            .headers
            .get("retry-after")?
            .to_str()
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()?;
        Some(Duration::from_secs(value))
    }
}

/// The status one Forgejo call's success carries, and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Success {
    /// A create, a comment or an issue edit: `201`.
    Created,
    /// A read or a label add: `200`.
    Ok,
    /// A label delete: `204`.
    NoContent,
}

impl Success {
    /// The status code this success carries.
    #[must_use]
    fn status(self) -> u16 {
        match self {
            Self::Created => 201,
            Self::Ok => 200,
            Self::NoContent => 204,
        }
    }
}

/// The Forgejo REST client, with its base URL injectable for a test.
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
        HttpError::Address(message) => format!("invalid Forgejo URL: {message}"),
        HttpError::TooLarge | HttpError::TooManyRedirects | HttpError::Transport(_) => {
            crate::trackers::http::scrub(&error.to_string(), token)
        }
    }
}

/// Renders one Destination as two percent-encoded path segments.
///
/// Forgejo addresses a repository by `owner/repo`; a Destination with another
/// shape cannot name one. Percent-encoding keeps a name from adding a path
/// segment or a query to the request. A `.` or `..` segment is refused because
/// the URL parser would normalize it to another path.
#[must_use]
pub(super) fn destination_path(destination: &str) -> Option<String> {
    let (owner, repo) = destination.split_once('/')?;
    if owner.is_empty()
        || repo.is_empty()
        || repo.contains('/')
        || matches!(owner, "." | "..")
        || matches!(repo, "." | "..")
    {
        return None;
    }
    Some(format!(
        "{}/{}",
        encode_segment(owner),
        encode_segment(repo)
    ))
}

/// Percent-encodes one URL path segment.
fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

impl Api {
    /// A client over `address` presenting `token`.
    ///
    /// # Errors
    ///
    /// Returns an error when the client cannot be built, which is the TLS backend
    /// failing to initialize.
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
        let http = Http::with_client_build(build).context("building the Forgejo HTTP client")?;
        Ok(Self::from_http(token, address, http))
    }

    /// A client over an existing shared HTTP builder.
    #[must_use]
    pub(crate) fn from_http(token: Secret, address: &str, http: Http) -> Self {
        let trimmed = address.trim_end_matches('/');
        let root = trimmed.strip_suffix(API_PATH).unwrap_or(trimmed);
        Self {
            http: http.for_peer(Peer::Tracker(TrackerKind::Forgejo)),
            base: format!("{root}{API_PATH}"),
            token,
        }
    }

    /// The REST base this client talks to.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base
    }

    /// Whether a token is configured at all.
    #[must_use]
    pub fn configured(&self) -> bool {
        !self.token.expose().is_empty()
    }

    /// Sends one request and reads its answer.
    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Answer, TransportError> {
        let answer = self
            .http
            .send(
                method,
                &format!("{}{path}", self.base),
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

    /// Checks the token and scope with the cross-repository issue search.
    pub(super) async fn search_issues(&self) -> Result<Answer, TransportError> {
        self.send(Method::GET, "/repos/issues/search?limit=1", None)
            .await
    }

    /// Lists one Destination's pinned issues, which answers only when issues are enabled.
    pub(super) async fn pinned_issues(&self, destination: &str) -> Result<Answer, TransportError> {
        self.send(
            Method::GET,
            &format!("/repos/{destination}/issues/pinned"),
            None,
        )
        .await
    }

    /// Reads one page of one Destination's labels.
    pub(super) async fn list_labels(
        &self,
        destination: &str,
        page: usize,
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::GET,
            &format!("/repos/{destination}/labels?page={page}&limit={PAGE_LIMIT}"),
            None,
        )
        .await
    }

    /// Creates one label in one Destination.
    pub(super) async fn create_label(
        &self,
        destination: &str,
        name: &str,
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::POST,
            &format!("/repos/{destination}/labels"),
            Some(json!({"name": name, "color": LABEL_COLOR})),
        )
        .await
    }

    /// Creates one issue in one Destination with `label_id`.
    pub(super) async fn create_issue(
        &self,
        destination: &str,
        title: &str,
        body: &str,
        label_id: i64,
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::POST,
            &format!("/repos/{destination}/issues"),
            Some(json!({"title": title, "body": body, "labels": [label_id]})),
        )
        .await
    }

    /// Adds one label to one issue by numeric ID.
    pub(super) async fn add_label(
        &self,
        destination: &str,
        number: i32,
        label_id: i64,
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::POST,
            &format!("/repos/{destination}/issues/{number}/labels"),
            Some(json!({"labels": [label_id]})),
        )
        .await
    }

    /// Removes one label from one issue by numeric ID.
    pub(super) async fn delete_label(
        &self,
        destination: &str,
        number: i32,
        label_id: i64,
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::DELETE,
            &format!("/repos/{destination}/issues/{number}/labels/{label_id}"),
            None,
        )
        .await
    }

    /// Fetches one issue.
    pub(super) async fn get_issue(
        &self,
        destination: &str,
        number: i32,
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::GET,
            &format!("/repos/{destination}/issues/{number}"),
            None,
        )
        .await
    }

    /// Posts one comment on an issue.
    pub(super) async fn comment(
        &self,
        destination: &str,
        number: i32,
        body: &str,
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::POST,
            &format!("/repos/{destination}/issues/{number}/comments"),
            Some(json!({"body": body})),
        )
        .await
    }

    /// Edits one issue's state.
    pub(super) async fn set_issue_state(
        &self,
        destination: &str,
        number: i32,
        state: &str,
    ) -> Result<Answer, TransportError> {
        self.send(
            Method::PATCH,
            &format!("/repos/{destination}/issues/{number}"),
            Some(json!({"state": state})),
        )
        .await
    }
}
