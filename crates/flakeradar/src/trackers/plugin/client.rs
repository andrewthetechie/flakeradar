//! The HTTP client for the Tracker plugin contract (`/v1`).

// Rust guideline compliant 2026-07-21

use std::fmt;
use std::time::Duration;

use flakeradar_db::tracker_write_keys::IdempotencyKey;
use reqwest::Method;
use reqwest::header::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use crate::settings::Secret;
use crate::trackers::http::{Http, HttpError, scrub};
use crate::trackers::policy::Verdict;
use crate::trackers::{CloseReason, TrackerError};

/// The contract version the adapter implements.
pub const CONTRACT_VERSION: &str = "1.0";

/// The largest issue title a plugin accepts, in characters.
pub const CONTRACT_MAX_TITLE_CHARS: usize = 512;

/// The largest issue body a plugin may accept, in code points.
pub const CONTRACT_MAX_BODY_CHARS: usize = 65_536;

/// The largest state batch a plugin may accept in one call.
pub const CONTRACT_MAX_STATE_BATCH: usize = 1000;

const NAME_MAX: usize = 100;
const KEY_MAX: usize = 256;
const URL_MAX: usize = 2048;
const DESTINATION_MAX: usize = 255;
const KEY_HEADER: &str = "Idempotency-Key";
const INVALID_TOKEN: &str = "flakeradar-check-invalid-token";
const CROSS_ORIGIN_REDIRECT: &str =
    "Redirected to another origin without the credential. Set the address to the final URL.";

/// The description a plugin returns from `/v1/describe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginDescription {
    /// The plugin's display name.
    pub name: String,
    /// The contract version the plugin implements.
    pub contract_version: String,
    /// The largest state batch the plugin accepts.
    pub max_state_batch: usize,
    /// The largest Markdown body the plugin accepts, in code points.
    pub max_body_chars: usize,
}

/// The issue state a plugin reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginState {
    /// The issue is open.
    Open,
    /// The issue is closed.
    Closed,
}

/// The close reason a plugin reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginCloseReason {
    /// Closed as completed.
    Completed,
    /// Closed as declined.
    Declined,
    /// Closed without a reason.
    None,
}

/// One issue returned by a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PluginIssue {
    /// The stable issue id.
    pub id: String,
    /// The display key.
    pub key: String,
    /// The issue URL.
    pub url: String,
    /// Whether the issue is open or closed.
    pub state: PluginState,
    /// Why the issue closed.
    pub close_reason: PluginCloseReason,
    /// An optional status name for display.
    #[serde(default)]
    pub status_name: Option<String>,
}

/// One issue query for `/v1/issues/states`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct StateQuery {
    /// The Destination to read in.
    pub destination: String,
    /// The stable issue id.
    pub id: String,
}

/// One state answer from a plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginStateResult {
    /// The queried Destination.
    pub destination: String,
    /// The queried issue id.
    pub id: String,
    /// What the plugin reported.
    pub outcome: PluginStateOutcome,
}

/// The outcome of one plugin state query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginStateOutcome {
    /// The issue is in the queried Destination.
    Found(PluginIssue),
    /// The issue is gone.
    NotFound,
    /// The issue moved to `moved_to`; `issue` is present when readable.
    Moved {
        /// The new Destination.
        moved_to: String,
        /// The issue in its new place, when readable.
        issue: Option<PluginIssue>,
    },
}

/// The plugin HTTP client, with its base URL injectable for tests.
#[derive(Clone)]
pub struct PluginApi {
    base: String,
    token: Secret,
    http: Http,
}

impl fmt::Debug for PluginApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PluginApi")
            .field("base", &self.base)
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl PluginApi {
    /// Builds a client for `base` (trimmed of trailing slashes) and `token`.
    #[must_use]
    pub fn new(base: &str, token: Secret, http: Http) -> Self {
        Self {
            base: base.trim_end_matches('/').to_owned(),
            token,
            http,
        }
    }

    /// The plugin's description and limits; also tests the connection.
    ///
    /// # Errors
    ///
    /// Returns [`TrackerError`] when the request fails, the contract version is
    /// wrong, a limit is outside the contract or the answer is malformed.
    pub async fn describe(&self) -> Result<PluginDescription, TrackerError> {
        let response = self
            .send(Method::GET, "/v1/describe", None, &[], "describe")
            .await?;
        expect_status(&response, 200, "describe", self.token.expose())?;
        let raw: RawDescription = parse_json(&response, "describe", self.token.expose())?;
        if !valid_text(&raw.name, 1, NAME_MAX) {
            return Err(self.invalid("describe", "name breaks the contract"));
        }
        if !valid_contract_version(&raw.contract_version) {
            return Err(self.invalid("describe", "contract_version must be 1.x for the /v1 paths"));
        }
        if !(1..=CONTRACT_MAX_STATE_BATCH).contains(&raw.max_state_batch) {
            return Err(self.invalid(
                "describe",
                format!("max_state_batch must be 1..{CONTRACT_MAX_STATE_BATCH}"),
            ));
        }
        if !(1..=CONTRACT_MAX_BODY_CHARS).contains(&raw.max_body_chars) {
            return Err(self.invalid(
                "describe",
                format!("max_body_chars must be 1..{CONTRACT_MAX_BODY_CHARS}"),
            ));
        }
        Ok(PluginDescription {
            name: raw.name,
            contract_version: raw.contract_version,
            max_state_batch: raw.max_state_batch,
            max_body_chars: raw.max_body_chars,
        })
    }

    /// Requires `/v1/describe` to refuse a bad Bearer token with 401 Problem Details.
    ///
    /// # Errors
    ///
    /// Returns [`TrackerError`] when the answer is not a 401 problem details
    /// answer, including when the plugin accepts the invalid token.
    pub async fn check_unauthorized(&self) -> Result<(), TrackerError> {
        let url = format!("{}/v1/describe", self.base);
        let response = self
            .http
            .send(Method::GET, &url, Some(INVALID_TOKEN), &[], None)
            .await
            .map_err(|error| transport_error(&error, "describe auth", self.token.expose()))?;
        if response.cross_origin_redirect {
            return Err(redirect_error(
                response.status,
                CROSS_ORIGIN_REDIRECT,
                self.token.expose(),
            ));
        }
        if response.status != 401 {
            return Err(self.invalid(
                "describe auth",
                format!(
                    "expected 401 for a bad Bearer token, got {}",
                    response.status
                ),
            ));
        }
        validate_problem_shape(&response, 401, "describe auth", self.token.expose())
    }

    /// Creates one issue, sending `key` as `Idempotency-Key`.
    ///
    /// # Errors
    ///
    /// Returns [`TrackerError`] when the request fails or the answer breaks the contract.
    pub async fn create_issue(
        &self,
        destination: &str,
        title: &str,
        body: &str,
        label: &str,
        key: &IdempotencyKey,
    ) -> Result<PluginIssue, TrackerError> {
        let payload = json!({
            "destination": destination,
            "title": title,
            "body": body,
            "label": label,
        });
        let response = self
            .send_post("/v1/issues", &payload, key, "create issue")
            .await?;
        expect_status(&response, 201, "create issue", self.token.expose())?;
        let issue: PluginIssue = parse_json(&response, "create issue", self.token.expose())?;
        validate_issue(&issue, "create issue", self.token.expose())?;
        Ok(issue)
    }

    /// Adds a comment to one issue, sending `key` as `Idempotency-Key`.
    ///
    /// # Errors
    ///
    /// Returns [`TrackerError`] when the request fails or the plugin refuses it.
    pub async fn comment(
        &self,
        destination: &str,
        id: &str,
        body: &str,
        key: &IdempotencyKey,
    ) -> Result<(), TrackerError> {
        let payload = json!({
            "destination": destination,
            "id": id,
            "body": body,
        });
        let response = self
            .send_post("/v1/issues/comment", &payload, key, "comment")
            .await?;
        expect_status(&response, 204, "comment", self.token.expose())
    }

    /// Requires a comment over `max_body_chars` to answer 413 Problem Details.
    ///
    /// # Errors
    ///
    /// Returns [`TrackerError`] when the request fails or the answer is not a
    /// 413 problem details document.
    pub async fn check_comment_limit(
        &self,
        destination: &str,
        id: &str,
        max_body_chars: usize,
    ) -> Result<(), TrackerError> {
        let body = "x".repeat(max_body_chars.saturating_add(1));
        let key = IdempotencyKey::generate();
        let payload = json!({"destination": destination, "id": id, "body": body});
        let response = self
            .send_post("/v1/issues/comment", &payload, &key, "comment body limit")
            .await?;
        if response.status != 413 {
            return Err(self.invalid(
                "comment body limit",
                format!("expected 413, got {}", response.status),
            ));
        }
        validate_problem_shape(&response, 413, "comment body limit", self.token.expose())
    }

    /// Closes one issue with `reason`.
    ///
    /// # Errors
    ///
    /// Returns [`TrackerError`] when the request fails or the plugin refuses it.
    pub async fn close(
        &self,
        destination: &str,
        id: &str,
        reason: CloseReason,
    ) -> Result<(), TrackerError> {
        let reason = match reason {
            CloseReason::Completed => "completed",
            CloseReason::Declined => "declined",
            CloseReason::NoReason => "none",
        };
        let payload = json!({
            "destination": destination,
            "id": id,
            "reason": reason,
        });
        let response = self
            .send(
                Method::POST,
                "/v1/issues/close",
                Some(&payload),
                &[],
                "close",
            )
            .await?;
        expect_status(&response, 204, "close", self.token.expose())
    }

    /// Reopens one issue.
    ///
    /// # Errors
    ///
    /// Returns [`TrackerError`] when the request fails or the plugin refuses it.
    pub async fn reopen(&self, destination: &str, id: &str) -> Result<(), TrackerError> {
        let payload = json!({"destination": destination, "id": id});
        let response = self
            .send(
                Method::POST,
                "/v1/issues/reopen",
                Some(&payload),
                &[],
                "reopen",
            )
            .await?;
        expect_status(&response, 204, "reopen", self.token.expose())
    }

    /// Finds one issue by key or URL within `destination`.
    ///
    /// # Errors
    ///
    /// Returns [`TrackerError`] with `NotFound` for a missing issue, or another
    /// normalized failure when the request or answer fails.
    pub async fn find_issue(
        &self,
        destination: &str,
        key: Option<&str>,
        url: Option<&str>,
    ) -> Result<PluginIssue, TrackerError> {
        let payload = find_payload(destination, key, url)?;
        let response = self
            .send(
                Method::POST,
                "/v1/issues/find",
                Some(&payload),
                &[],
                "find issue",
            )
            .await?;
        expect_status(&response, 200, "find issue", self.token.expose())?;
        let issue: PluginIssue = parse_json(&response, "find issue", self.token.expose())?;
        validate_issue(&issue, "find issue", self.token.expose())?;
        Ok(issue)
    }

    /// Requires a missing-issue find to answer 404 RFC 9457 Problem Details.
    ///
    /// The check command uses this to tell a real problem answer from an HTML
    /// error page or a plain JSON body.
    ///
    /// # Errors
    ///
    /// Returns [`TrackerError`] when the answer is not a 404 problem details
    /// document with `type`, `title` and `status`.
    pub async fn find_missing_problem(
        &self,
        destination: &str,
        key: &str,
    ) -> Result<(), TrackerError> {
        let payload = find_payload(destination, Some(key), None)?;
        let response = self
            .send(
                Method::POST,
                "/v1/issues/find",
                Some(&payload),
                &[],
                "find missing issue",
            )
            .await?;
        if response.status != 404 {
            return Err(self.invalid(
                "find missing issue",
                format!("expected 404, got {}", response.status),
            ));
        }
        validate_problem_shape(&response, 404, "find missing issue", self.token.expose())
    }

    /// Reads the states of one batch of issues in one call.
    ///
    /// # Errors
    ///
    /// Returns [`TrackerError`] when the request fails or the answer does not
    /// carry exactly one matching result per query.
    pub async fn read_states(
        &self,
        queries: &[StateQuery],
    ) -> Result<Vec<PluginStateResult>, TrackerError> {
        let payload = json!({"issues": queries});
        let response = self
            .send(
                Method::POST,
                "/v1/issues/states",
                Some(&payload),
                &[],
                "read states",
            )
            .await?;
        expect_status(&response, 200, "read states", self.token.expose())?;
        let raw: RawStateResponse = parse_json(&response, "read states", self.token.expose())?;
        if raw.results.len() != queries.len() {
            return Err(self.invalid(
                "read states",
                format!(
                    "expected {} results, got {}",
                    queries.len(),
                    raw.results.len()
                ),
            ));
        }
        let mut results = Vec::with_capacity(raw.results.len());
        for (query, raw_result) in queries.iter().zip(raw.results) {
            if raw_result.destination != query.destination || raw_result.id != query.id {
                return Err(self.invalid(
                    "read states",
                    "results are not in request order or name another item",
                ));
            }
            let outcome = match raw_result.outcome.as_str() {
                "found" => {
                    let issue = raw_result.issue.ok_or_else(|| {
                        self.invalid("read states", "a found result has no issue")
                    })?;
                    validate_issue(&issue, "read states", self.token.expose())?;
                    if issue.id != query.id {
                        return Err(
                            self.invalid("read states", "the issue id differs from the queried id")
                        );
                    }
                    PluginStateOutcome::Found(issue)
                }
                "not_found" => {
                    if raw_result.issue.is_some() || raw_result.moved_to.is_some() {
                        return Err(self.invalid(
                            "read states",
                            "a not_found result carries an issue or moved_to",
                        ));
                    }
                    PluginStateOutcome::NotFound
                }
                "moved" => {
                    let moved_to = raw_result.moved_to.ok_or_else(|| {
                        self.invalid("read states", "a moved result has no moved_to")
                    })?;
                    if !valid_text(&moved_to, 1, DESTINATION_MAX) {
                        return Err(self.invalid("read states", "moved_to breaks the contract"));
                    }
                    if let Some(issue) = &raw_result.issue {
                        validate_issue(issue, "read states", self.token.expose())?;
                        if issue.id != query.id {
                            return Err(self.invalid(
                                "read states",
                                "the issue id differs from the queried id",
                            ));
                        }
                    }
                    PluginStateOutcome::Moved {
                        moved_to,
                        issue: raw_result.issue,
                    }
                }
                other => {
                    return Err(self.invalid("read states", format!("unknown outcome {other}")));
                }
            };
            results.push(PluginStateResult {
                destination: raw_result.destination,
                id: raw_result.id,
                outcome,
            });
        }
        Ok(results)
    }

    async fn send_post(
        &self,
        path: &str,
        payload: &Value,
        key: &IdempotencyKey,
        operation: &str,
    ) -> Result<crate::trackers::http::HttpResponse, TrackerError> {
        let headers = [(KEY_HEADER, key.expose())];
        self.send(Method::POST, path, Some(payload), &headers, operation)
            .await
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        payload: Option<&Value>,
        headers: &[(&str, &str)],
        operation: &str,
    ) -> Result<crate::trackers::http::HttpResponse, TrackerError> {
        let url = format!("{}{}", self.base, path);
        self.http
            .send(method, &url, Some(self.token.expose()), headers, payload)
            .await
            .map_err(|error| transport_error(&error, operation, self.token.expose()))
    }

    fn invalid(&self, operation: &str, message: impl fmt::Display) -> TrackerError {
        TrackerError {
            verdict: Verdict::Other,
            retry_after: None,
            detail: scrub(
                &format!("plugin answered an invalid {operation} answer: {message}"),
                self.token.expose(),
            ),
            remaining: None,
            status: None,
            unstamped: false,
        }
    }
}

/// Builds the error for a redirect that was not followed.
fn redirect_error(status: u16, detail: &str, token: &str) -> TrackerError {
    TrackerError {
        verdict: Verdict::Other,
        retry_after: None,
        detail: scrub(detail, token),
        remaining: None,
        status: Some(status),
        unstamped: false,
    }
}

/// The host a redirect `Location` points to, resolved against the answer URL.
fn redirect_host(response: &crate::trackers::http::HttpResponse) -> Option<String> {
    let location = response.location.as_deref()?;
    let target = Url::parse(&response.final_url).ok()?.join(location).ok()?;
    target.host_str().map(str::to_owned)
}

#[derive(Deserialize)]
struct RawDescription {
    name: String,
    contract_version: String,
    max_state_batch: usize,
    max_body_chars: usize,
}

#[derive(Deserialize)]
struct RawStateResponse {
    results: Vec<RawStateResult>,
}

#[derive(Deserialize)]
struct RawStateResult {
    destination: String,
    id: String,
    outcome: String,
    #[serde(default)]
    issue: Option<PluginIssue>,
    #[serde(default)]
    moved_to: Option<String>,
}

fn find_payload(
    destination: &str,
    key: Option<&str>,
    url: Option<&str>,
) -> Result<Value, TrackerError> {
    match (key, url) {
        (Some(key), None) => Ok(json!({"destination": destination, "key": key})),
        (None, Some(url)) => Ok(json!({"destination": destination, "url": url})),
        _ => Err(TrackerError {
            verdict: Verdict::Other,
            retry_after: None,
            detail: "find needs exactly one of key or url".to_owned(),
            remaining: None,
            status: None,
            unstamped: false,
        }),
    }
}

fn expect_status(
    response: &crate::trackers::http::HttpResponse,
    expected: u16,
    operation: &str,
    token: &str,
) -> Result<(), TrackerError> {
    if response.status == expected {
        return Ok(());
    }
    if response.cross_origin_redirect && operation == "describe" {
        return Err(redirect_error(
            response.status,
            CROSS_ORIGIN_REDIRECT,
            token,
        ));
    }
    if (300..400).contains(&response.status) {
        let detail = match redirect_host(response) {
            Some(host) => format!(
                "plugin answered {} on {operation}: the write redirected to {host}. Set the address to the final URL.",
                response.status
            ),
            None => format!(
                "plugin answered {} on {operation}: the write redirected. Set the address to the final URL.",
                response.status
            ),
        };
        return Err(redirect_error(response.status, &detail, token));
    }
    if response.cross_origin_redirect {
        return Err(redirect_error(
            response.status,
            CROSS_ORIGIN_REDIRECT,
            token,
        ));
    }
    Err(response_error(response, operation, token))
}

fn response_error(
    response: &crate::trackers::http::HttpResponse,
    operation: &str,
    token: &str,
) -> TrackerError {
    let status = response.status;
    let verdict = match status {
        401 => Verdict::Unauthorized,
        403 => Verdict::RepoDenied,
        404 => Verdict::NotFound,
        410 => Verdict::Gone,
        429 => Verdict::RateLimited,
        _ => Verdict::Other,
    };
    let problem = serde_json::from_str::<Value>(&response.text).ok();
    let title = problem
        .as_ref()
        .and_then(|value| value.get("title"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let detail = problem
        .as_ref()
        .and_then(|value| value.get("detail"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let message = match (title, detail) {
        (Some(title), Some(detail)) if !detail.is_empty() => format!("{title}: {detail}"),
        (Some(title), _) => title,
        _ => response.text.chars().take(160).collect(),
    };
    TrackerError {
        verdict,
        retry_after: retry_after(&response.headers),
        detail: scrub(
            &format!("plugin answered {status} on {operation}: {message}"),
            token,
        ),
        remaining: None,
        status: Some(status),
        unstamped: false,
    }
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
}

fn validate_problem_shape(
    response: &crate::trackers::http::HttpResponse,
    status: u16,
    operation: &str,
    token: &str,
) -> Result<(), TrackerError> {
    let invalid = |message: &str| TrackerError {
        verdict: Verdict::Other,
        retry_after: None,
        detail: scrub(
            &format!("plugin answered an invalid {operation} problem details: {message}"),
            token,
        ),
        remaining: None,
        status: Some(response.status),
        unstamped: false,
    };
    let content_type = response
        .headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !content_type.starts_with("application/problem+json") {
        return Err(invalid("content type is not application/problem+json"));
    }
    let parsed: Option<Value> = serde_json::from_str(&response.text).ok();
    let Some(Value::Object(object)) = parsed else {
        return Err(invalid("body is not a JSON object"));
    };
    let type_ok = object
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty());
    let title_ok = object
        .get("title")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty());
    let status_ok = object.get("status").and_then(Value::as_u64) == Some(u64::from(status));
    if !type_ok || !title_ok || !status_ok {
        return Err(invalid("it lacks type, title or the matching status"));
    }
    Ok(())
}

fn transport_error(error: &HttpError, operation: &str, token: &str) -> TrackerError {
    let message = match error {
        HttpError::Address(message) => format!("invalid plugin URL: {message}"),
        _ => format!("plugin request failed on {operation}: {error}"),
    };
    TrackerError {
        verdict: Verdict::Unreachable,
        retry_after: None,
        detail: scrub(&message, token),
        remaining: None,
        status: None,
        unstamped: false,
    }
}

fn parse_json<T: serde::de::DeserializeOwned>(
    response: &crate::trackers::http::HttpResponse,
    operation: &str,
    token: &str,
) -> Result<T, TrackerError> {
    serde_json::from_str(&response.text).map_err(|error| TrackerError {
        verdict: Verdict::Other,
        retry_after: None,
        detail: scrub(
            &format!("plugin answered an invalid {operation} body: {error}"),
            token,
        ),
        remaining: None,
        status: Some(response.status),
        unstamped: false,
    })
}

fn validate_issue(issue: &PluginIssue, operation: &str, token: &str) -> Result<(), TrackerError> {
    let invalid = |message: &str| TrackerError {
        verdict: Verdict::Other,
        retry_after: None,
        detail: scrub(
            &format!("plugin answered an invalid {operation} issue: {message}"),
            token,
        ),
        remaining: None,
        status: None,
        unstamped: false,
    };
    if !valid_text(&issue.id, 1, KEY_MAX) {
        return Err(invalid("id breaks the contract"));
    }
    if !valid_text(&issue.key, 1, KEY_MAX) {
        return Err(invalid("key breaks the contract"));
    }
    if issue.url.chars().count() > URL_MAX || issue.url.chars().any(char::is_control) {
        return Err(invalid("url breaks the contract"));
    }
    let parsed = Url::parse(&issue.url).map_err(|_error| invalid("url is not absolute"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(invalid("url must be http or https"));
    }
    if let Some(name) = &issue.status_name
        && !valid_text(name, 1, 100)
    {
        return Err(invalid("status_name breaks the contract"));
    }
    if issue.state == PluginState::Open && issue.close_reason != PluginCloseReason::None {
        return Err(invalid("an open issue has close_reason other than none"));
    }
    Ok(())
}

fn valid_text(value: &str, minimum: usize, maximum: usize) -> bool {
    let count = value.chars().count();
    count >= minimum && count <= maximum && !value.chars().any(char::is_control)
}

fn valid_contract_version(value: &str) -> bool {
    let mut parts = value.split('.');
    parts.next() == Some("1")
        && match parts.next() {
            None => true,
            Some(minor) => {
                !minor.is_empty()
                    && minor.chars().all(|ch| ch.is_ascii_digit())
                    && parts.next().is_none()
            }
        }
}

/// Validates a Destination as the CLI and admin accept it.
#[must_use]
pub fn valid_destination(value: &str) -> bool {
    valid_text(value, 1, DESTINATION_MAX)
}

/// Validates a plugin base URL and returns its normalized form.
///
/// # Errors
///
/// Returns the address message when the URL is not an acceptable http(s) base.
pub fn validate_plugin_url(raw: &str) -> Result<String, String> {
    crate::trackers::http::validate_address(raw).map_err(|error| error.to_string())
}

/// The contract check reports for one plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    /// The plugin's describe name, when describe passed.
    pub plugin_name: Option<String>,
    /// One line for each passed step.
    pub lines: Vec<String>,
    /// The first failed step, when one failed.
    pub failure: Option<String>,
}

impl CheckReport {
    /// Whether every required step passed.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.failure.is_none()
    }
}

/// Runs the contract check against `api` in `destination`.
///
/// The check creates one real issue and leaves it open. It prints no secrets;
/// the token is carried by [`PluginApi`] only.
pub async fn check_plugin(api: &PluginApi, destination: &str) -> CheckReport {
    let mut report = CheckReport {
        plugin_name: None,
        lines: Vec::new(),
        failure: None,
    };
    let Some(describe) = describe_step(api, &mut report).await else {
        return report;
    };
    if !auth_step(api, &mut report).await {
        return report;
    }
    let Some((issue, create_key)) = create_step(api, destination, &mut report).await else {
        return report;
    };
    if !create_idempotency_step(api, destination, &issue, &create_key, &mut report).await
        || !find_steps(api, destination, &issue, &mut report).await
        || !states_step(api, destination, &describe, &issue, &mut report).await
        || !comment_steps(api, destination, &issue, &mut report).await
        || !comment_limit_step(api, destination, &describe, &issue, &mut report).await
        || !close_completed_steps(api, destination, &issue, &mut report).await
        || !close_reason_steps(api, destination, &issue, &mut report).await
    {
        return report;
    }
    let missing_key = format!("missing-{}", IdempotencyKey::generate().expose());
    let result = match api.find_missing_problem(destination, &missing_key).await {
        Ok(()) => Ok("404 problem details".to_owned()),
        Err(error) => Err(error.detail),
    };
    let _ = finish_step(&mut report, "find missing issue", result);
    report
}

/// Records one passed or failed check step, answering whether it passed.
fn finish_step(report: &mut CheckReport, step: &str, result: Result<String, String>) -> bool {
    match result {
        Ok(summary) => {
            report.lines.push(format!("ok   {step}: {summary}"));
            true
        }
        Err(detail) => {
            report.failure = Some(format!("FAIL {step}: {detail}"));
            false
        }
    }
}

/// Checks `describe` and records its name and limits.
async fn describe_step(api: &PluginApi, report: &mut CheckReport) -> Option<PluginDescription> {
    let describe = match api.describe().await {
        Ok(description) => description,
        Err(error) => {
            report.failure = Some(format!("FAIL describe: {}", error.detail));
            return None;
        }
    };
    report.plugin_name = Some(describe.name.clone());
    report.lines.push(format!(
        "ok   describe: {} (contract {}, state batch {}, body limit {})",
        describe.name, describe.contract_version, describe.max_state_batch, describe.max_body_chars
    ));
    Some(describe)
}

/// Checks that a bad Bearer token is refused with a `401` problem.
async fn auth_step(api: &PluginApi, report: &mut CheckReport) -> bool {
    let result = match api.check_unauthorized().await {
        Ok(()) => Ok("401 problem details".to_owned()),
        Err(error) => Err(error.detail),
    };
    finish_step(report, "describe auth", result)
}

/// Creates the check issue and answers its key.
async fn create_step(
    api: &PluginApi,
    destination: &str,
    report: &mut CheckReport,
) -> Option<(PluginIssue, IdempotencyKey)> {
    let create_key = IdempotencyKey::generate();
    let title = "[FlakeRadar] Tracker check";
    let body = "This issue was created by `flakeradar tracker check`.\n\n\
                It checks the Tracker plugin contract.";
    let issue = match api
        .create_issue(destination, title, body, "flakeradar", &create_key)
        .await
    {
        Ok(issue) => issue,
        Err(error) => {
            report.failure = Some(format!("FAIL create issue: {}", error.detail));
            return None;
        }
    };
    if issue.state != PluginState::Open {
        report.failure =
            Some("FAIL create issue: the new issue is not open with close_reason none".to_owned());
        return None;
    }
    report
        .lines
        .push(format!("ok   create issue: {} ({})", issue.key, issue.url));
    Some((issue, create_key))
}

/// Checks that a repeated create key returns the first issue.
async fn create_idempotency_step(
    api: &PluginApi,
    destination: &str,
    issue: &PluginIssue,
    key: &IdempotencyKey,
    report: &mut CheckReport,
) -> bool {
    let repeated = api
        .create_issue(
            destination,
            "[FlakeRadar] Tracker check (different title)",
            "A different body for the same key.",
            "flakeradar",
            key,
        )
        .await;
    let result = match repeated {
        Ok(other) if other.id == issue.id && other.key == issue.key && other.url == issue.url => {
            Ok("the first issue came back".to_owned())
        }
        Ok(_) => Err("a repeated key created another issue".to_owned()),
        Err(error) => Err(error.detail),
    };
    finish_step(report, "create issue idempotency", result)
}

/// Checks `find` by key and by URL.
async fn find_steps(
    api: &PluginApi,
    destination: &str,
    issue: &PluginIssue,
    report: &mut CheckReport,
) -> bool {
    let by_key = api.find_issue(destination, Some(&issue.key), None).await;
    let key_result = match by_key {
        Ok(found) if found.id == issue.id => Ok(found.key),
        Ok(_) => Err("find by key returned another issue".to_owned()),
        Err(error) => Err(error.detail),
    };
    if !finish_step(report, "find by key", key_result) {
        return false;
    }
    let by_url = api.find_issue(destination, None, Some(&issue.url)).await;
    let url_result = match by_url {
        Ok(found) if found.id == issue.id => Ok(found.url),
        Ok(_) => Err("find by URL returned another issue".to_owned()),
        Err(error) => Err(error.detail),
    };
    finish_step(report, "find by URL", url_result)
}

/// Checks the create issue is found and an unknown ID is not.
async fn states_step(
    api: &PluginApi,
    destination: &str,
    describe: &PluginDescription,
    issue: &PluginIssue,
    report: &mut CheckReport,
) -> bool {
    let missing_id = IdempotencyKey::generate();
    let mut queries = vec![StateQuery {
        destination: destination.to_owned(),
        id: issue.id.clone(),
    }];
    if describe.max_state_batch >= 2 {
        queries.push(StateQuery {
            destination: destination.to_owned(),
            id: format!("missing-{}", missing_id.expose()),
        });
    }
    let states = api.read_states(&queries).await;
    let result = match states {
        Ok(results) => {
            let first = results.first().map(|result| &result.outcome);
            let second = results.get(1).map(|result| &result.outcome);
            let first_ok = matches!(first, Some(PluginStateOutcome::Found(_)));
            let second_ok =
                results.len() == 1 || matches!(second, Some(PluginStateOutcome::NotFound));
            if first_ok && second_ok {
                Ok(format!("{} results in request order", results.len()))
            } else {
                Err("the states do not match the queried issues".to_owned())
            }
        }
        Err(error) => Err(error.detail),
    };
    finish_step(report, "read states", result)
}

/// Checks that a comment and its repeated key both return `204`.
async fn comment_steps(
    api: &PluginApi,
    destination: &str,
    issue: &PluginIssue,
    report: &mut CheckReport,
) -> bool {
    let comment_key = IdempotencyKey::generate();
    let comment = api
        .comment(
            destination,
            &issue.id,
            "Contract check comment.",
            &comment_key,
        )
        .await;
    let result = match comment {
        Ok(()) => Ok("accepted".to_owned()),
        Err(error) => Err(error.detail),
    };
    if !finish_step(report, "comment", result) {
        return false;
    }
    let repeat_comment = api
        .comment(
            destination,
            &issue.id,
            "A different comment for the same key.",
            &comment_key,
        )
        .await;
    let result = match repeat_comment {
        Ok(()) => Ok("accepted".to_owned()),
        Err(error) => Err(error.detail),
    };
    finish_step(report, "comment idempotency", result)
}

/// Checks that a comment over `max_body_chars` answers `413` Problem Details.
async fn comment_limit_step(
    api: &PluginApi,
    destination: &str,
    describe: &PluginDescription,
    issue: &PluginIssue,
    report: &mut CheckReport,
) -> bool {
    let result = match api
        .check_comment_limit(destination, &issue.id, describe.max_body_chars)
        .await
    {
        Ok(()) => Ok("413 problem details".to_owned()),
        Err(error) => Err(error.detail),
    };
    finish_step(report, "comment body limit", result)
}

/// One state query for the created issue in `destination`.
fn one_state_query(destination: &str, issue: &PluginIssue) -> Vec<StateQuery> {
    vec![StateQuery {
        destination: destination.to_owned(),
        id: issue.id.clone(),
    }]
}

/// Checks completed close, its repeated call, reopen and its repeated call.
async fn close_completed_steps(
    api: &PluginApi,
    destination: &str,
    issue: &PluginIssue,
    report: &mut CheckReport,
) -> bool {
    let close_completed = api
        .close(destination, &issue.id, CloseReason::Completed)
        .await;
    let read_completed = match close_completed {
        Ok(()) => api.read_states(&one_state_query(destination, issue)).await,
        Err(error) => Err(error),
    };
    let result = match read_completed {
        Ok(results)
            if state_matches(&results, PluginState::Closed, PluginCloseReason::Completed) =>
        {
            Ok("closed as completed".to_owned())
        }
        Ok(_) => Err("the issue is not closed as completed".to_owned()),
        Err(error) => Err(error.detail),
    };
    if !finish_step(report, "close completed", result) {
        return false;
    }
    let result = match api
        .close(destination, &issue.id, CloseReason::Completed)
        .await
    {
        Ok(()) => Ok("accepted".to_owned()),
        Err(error) => Err(error.detail),
    };
    if !finish_step(report, "close completed idempotency", result) {
        return false;
    }
    let reopen_ok = api.reopen(destination, &issue.id).await;
    let reopen_state = match reopen_ok {
        Ok(()) => api.read_states(&one_state_query(destination, issue)).await,
        Err(error) => Err(error),
    };
    let result = match reopen_state {
        Ok(results) if state_matches(&results, PluginState::Open, PluginCloseReason::None) => {
            Ok("reopened".to_owned())
        }
        Ok(_) => Err("the issue is not open with close_reason none".to_owned()),
        Err(error) => Err(error.detail),
    };
    if !finish_step(report, "reopen", result) {
        return false;
    }
    let result = match api.reopen(destination, &issue.id).await {
        Ok(()) => Ok("accepted".to_owned()),
        Err(error) => Err(error.detail),
    };
    finish_step(report, "reopen idempotency", result)
}

/// Checks declined and no-reason closes and their reopens.
async fn close_reason_steps(
    api: &PluginApi,
    destination: &str,
    issue: &PluginIssue,
    report: &mut CheckReport,
) -> bool {
    for (step, reason, expected_state, expected_reason, reopen_step) in [
        (
            "close declined",
            CloseReason::Declined,
            PluginState::Closed,
            PluginCloseReason::Declined,
            "reopen after declined",
        ),
        (
            "close none",
            CloseReason::NoReason,
            PluginState::Closed,
            PluginCloseReason::None,
            "reopen after none",
        ),
    ] {
        let closed = api.close(destination, &issue.id, reason).await;
        let state = match closed {
            Ok(()) => api.read_states(&one_state_query(destination, issue)).await,
            Err(error) => Err(error),
        };
        let result = match state {
            Ok(results) if state_matches(&results, expected_state, expected_reason) => {
                Ok("state matches".to_owned())
            }
            Ok(_) => Err("the issue state does not match the close reason".to_owned()),
            Err(error) => Err(error.detail),
        };
        if !finish_step(report, step, result) {
            return false;
        }
        let reopened = api.reopen(destination, &issue.id).await;
        let state = match reopened {
            Ok(()) => api.read_states(&one_state_query(destination, issue)).await,
            Err(error) => Err(error),
        };
        let result = match state {
            Ok(results) if state_matches(&results, PluginState::Open, PluginCloseReason::None) => {
                Ok("reopened".to_owned())
            }
            Ok(_) => Err("the issue is not open after reopen".to_owned()),
            Err(error) => Err(error.detail),
        };
        if !finish_step(report, reopen_step, result) {
            return false;
        }
    }
    true
}

fn state_matches(
    results: &[PluginStateResult],
    expected_state: PluginState,
    expected_reason: PluginCloseReason,
) -> bool {
    results.first().is_some_and(|result| match &result.outcome {
        PluginStateOutcome::Found(issue) => {
            issue.state == expected_state && issue.close_reason == expected_reason
        }
        _ => false,
    })
}
