//! GitHub behind the shared Tracker interface.

// Rust guideline compliant 2026-07-21

pub(crate) mod client;

use crate::BoxFuture;
use crate::settings::Secret;
use crate::trackers::http::Http;
use crate::trackers::policy::Verdict;
use crate::trackers::{
    CloseReason, CreateIssue, CreatedIssue, FoundIssue, IssueOutcome, IssueRef, Tracker,
    TrackerError, TrackerLimits,
};
use flakeradar_core::helpers::job_url;
use flakeradar_core::text::strip_wire_whitespace;
use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::trackers::TrackerRow;
use reqwest::Method;

pub use client::{API_BASE, API_VERSION, Answer, Api, Success, TransportError};

/// The largest issue title GitHub accepts, in characters.
const TITLE_MAX_CHARS: usize = 256;

/// The largest issue body GitHub accepts, in code points.
const BODY_MAX_CHARS: usize = 65_536;

/// The local Tracker HTTP response adapter.
#[derive(Clone)]
pub struct GithubTracker {
    row: TrackerRow,
    api: Api,
    web_base: String,
}

impl std::fmt::Debug for GithubTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubTracker")
            .field("tracker", &self.row.id)
            .field("base", &self.api)
            .finish_non_exhaustive()
    }
}

/// The REST base for a stored GitHub address.
fn rest_base(address: &str) -> String {
    let trimmed = address.trim_end_matches('/');
    if trimmed.eq_ignore_ascii_case("https://github.com") {
        API_BASE.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// A Tracker's web base for issue URLs.
fn web_base(row: &TrackerRow) -> String {
    row.web_base()
}

impl GithubTracker {
    /// Builds a GitHub Tracker client from its row and opened credential.
    ///
    /// # Errors
    ///
    /// Returns the shared HTTP client build error.
    pub fn new(row: TrackerRow, token: Secret, http: Http) -> anyhow::Result<Self> {
        let api = Api::from_http(token, &rest_base(&row.address), http);
        Ok(Self {
            web_base: web_base(&row),
            row,
            api,
        })
    }

    /// The Tracker row this client serves.
    #[must_use]
    pub fn row(&self) -> &TrackerRow {
        &self.row
    }

    /// The GitHub REST client used by this Tracker.
    #[must_use]
    pub fn api(&self) -> &Api {
        &self.api
    }
}

/// Builds a Tracker error from one non-success answer.
fn failure(answer: &Answer, success: Success) -> TrackerError {
    let verdict = answer.classify(success);
    let status = answer.status();
    let message = match answer.json_object() {
        None => "non-JSON answer".to_owned(),
        Some(object) => object
            .get("message")
            .and_then(serde_json::Value::as_str)
            .map_or_else(|| "answer without a message".to_owned(), str::to_owned),
    };
    TrackerError {
        verdict,
        retry_after: None,
        detail: answer.scrubbed(&format!("GitHub answered {status}: {message}")),
        remaining: (verdict == Verdict::RateLimited).then(|| answer.remaining_text()),
        status: Some(status),
        unstamped: false,
    }
}

/// Builds a Tracker error from a transport failure.
fn unreachable(error: TransportError) -> TrackerError {
    TrackerError {
        verdict: Verdict::Unreachable,
        retry_after: None,
        detail: error.message,
        remaining: None,
        status: None,
        unstamped: false,
    }
}

/// A `FoundIssue` built from a stored row when the answer has no usable state.
fn unchanged(issue: &IssueRef) -> IssueOutcome {
    IssueOutcome::Unchanged(FoundIssue {
        issue_id: issue.issue_id.clone(),
        key: issue.key.clone(),
        url: issue.url.clone(),
        destination: issue.destination.clone(),
        state: IssueState::Open,
        close_reason: CloseReason::NoReason,
    })
}

/// The Repo a GitHub API URL names, when its path holds `/repos/<owner>/<name>`.
fn destination_from_url(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("/repos/")?;
    let path = rest.split(['?', '#']).next().unwrap_or_default();
    let mut parts = path.trim_end_matches('/').split('/');
    let owner = parts.next().filter(|part| !part.is_empty())?;
    let name = parts.next().filter(|part| !part.is_empty())?;
    Some(format!("{owner}/{name}"))
}

/// An absolute http(s) URL on the same origin as `web_base`.
fn same_origin_url(raw: &str, web_base: &str) -> Option<String> {
    let url = job_url(raw);
    if url.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(&url).ok()?;
    let base = url::Url::parse(web_base).ok()?;
    (parsed.origin() == base.origin()).then_some(url)
}

/// One issue answer mapped to the found issue, for `destination`.
fn found_issue(issue: &IssueRef, answer: &Answer, destination: &str, web_base: &str) -> FoundIssue {
    let number = answer.issue_number();
    let key = number.map_or_else(|| issue.key.clone(), |number| number.to_string());
    let issue_id = number.map_or_else(|| issue.issue_id.clone(), |number| number.to_string());
    let html_url = answer
        .json_object()
        .and_then(|object| object.get("html_url"))
        .and_then(serde_json::Value::as_str)
        .map(|raw| answer.scrubbed(raw))
        .and_then(|raw| same_origin_url(&raw, web_base));
    let url = html_url.unwrap_or_else(|| issue.url.clone());
    let (state, close_reason) = match answer.issue_state().as_deref() {
        Some("closed") => match answer.state_reason().as_deref() {
            Some("not_planned") => (IssueState::Declined, CloseReason::Declined),
            Some(_) | None => (IssueState::Open, CloseReason::Completed),
        },
        Some(_) | None => (IssueState::Open, CloseReason::NoReason),
    };
    FoundIssue {
        issue_id,
        key,
        url,
        destination: destination.to_owned(),
        state,
        close_reason,
    }
}

/// One issue answer mapped into the shared outcome vocabulary.
fn outcome_of(issue: &IssueRef, answer: &Answer, web_base: &str) -> IssueOutcome {
    let found = found_issue(issue, answer, &issue.destination, web_base);
    match answer.issue_state().as_deref() {
        Some("open") => IssueOutcome::Open(found),
        Some("closed") => {
            let reason = found.close_reason;
            IssueOutcome::Closed {
                issue: found,
                reason,
            }
        }
        Some(_) | None => IssueOutcome::Unchanged(found),
    }
}

/// The Destination a redirect points at, or the issue's own when the URL has none.
fn redirect_destination(answer: &Answer, issue: &IssueRef) -> String {
    answer
        .location()
        .and_then(destination_from_url)
        .or_else(|| answer.final_url().and_then(destination_from_url))
        .unwrap_or_else(|| issue.destination.clone())
}

/// Parses a GitHub issue key such as `12` or `#12`.
fn parse_key(key: &str) -> Result<i32, TrackerError> {
    let text = strip_wire_whitespace(key);
    let digits = text.strip_prefix('#').unwrap_or(text);
    let number = digits.parse::<i32>().ok().filter(|number| *number > 0);
    number.ok_or_else(|| TrackerError {
        verdict: Verdict::NotFound,
        retry_after: None,
        detail: "the issue key is not a GitHub issue number".to_owned(),
        remaining: None,
        status: None,
        unstamped: false,
    })
}

/// Parses a GitHub issue URL on `web_base` in `destination`.
fn parse_url(url: &str, destination: &str, web_base: &str) -> Result<i32, TrackerError> {
    let invalid = || TrackerError {
        verdict: Verdict::NotFound,
        retry_after: None,
        detail: format!(
            "url must be an issue in {destination}: the issue must be on the Repo's Tracker"
        ),
        remaining: None,
        status: None,
        unstamped: false,
    };
    let raw = job_url(url);
    if raw.is_empty() {
        return Err(invalid());
    }
    let parsed = url::Url::parse(&raw).map_err(|_error| invalid())?;
    let base = url::Url::parse(web_base).map_err(|_error| invalid())?;
    if parsed.origin() != base.origin() || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(invalid());
    }
    let parts: Vec<&str> = parsed
        .path()
        .trim_matches('/')
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let mut reversed = parts.iter().rev();
    let number = reversed
        .next()
        .and_then(|part| part.parse::<i32>().ok())
        .filter(|number| *number > 0)
        .ok_or_else(invalid)?;
    if reversed.next().copied() != Some("issues") {
        return Err(invalid());
    }
    let found_destination = reversed.rev().copied().collect::<Vec<_>>().join("/");
    if !found_destination.eq_ignore_ascii_case(destination) {
        return Err(invalid());
    }
    Ok(number)
}

/// The number a key and URL pair names, when they agree.
fn requested_number(
    destination: &str,
    key: Option<&str>,
    url: Option<&str>,
    web_base: &str,
) -> Result<i32, TrackerError> {
    let from_key = key.map(parse_key).transpose()?;
    let from_url = url
        .map(|raw| parse_url(raw, destination, web_base))
        .transpose()?;
    match (from_key, from_url) {
        (Some(key), Some(url)) if key != url => Err(TrackerError {
            verdict: Verdict::NotFound,
            retry_after: None,
            detail: "the key and url name different GitHub issues".to_owned(),
            remaining: None,
            status: None,
            unstamped: false,
        }),
        (Some(number), _) | (_, Some(number)) => Ok(number),
        (None, None) => Err(TrackerError {
            verdict: Verdict::NotFound,
            retry_after: None,
            detail: "a key or a url is required".to_owned(),
            remaining: None,
            status: None,
            unstamped: false,
        }),
    }
}

impl Tracker for GithubTracker {
    fn name(&self) -> &str {
        &self.row.name
    }

    fn kind(&self) -> TrackerKind {
        TrackerKind::GitHub
    }

    fn limits(&self) -> TrackerLimits {
        TrackerLimits {
            title_max_chars: TITLE_MAX_CHARS,
            body_max_chars: BODY_MAX_CHARS,
            state_batch: 1,
        }
    }

    fn check_connection(&self) -> BoxFuture<'_, Result<String, TrackerError>> {
        Box::pin(async move {
            let answer = self
                .api
                .send(Method::GET, "/user", None)
                .await
                .map_err(unreachable)?;
            if answer.cross_origin_redirect() {
                return Err(TrackerError {
                    verdict: Verdict::Other,
                    retry_after: None,
                    detail: "Redirected to another origin without the credential. Set the \
                             address to the final URL."
                        .to_owned(),
                    remaining: None,
                    status: Some(answer.status()),
                    unstamped: false,
                });
            }
            let verdict = answer.classify(Success::Fetched);
            if verdict != Verdict::Accepted {
                return Err(failure(&answer, Success::Fetched));
            }
            let login = answer
                .json_object()
                .and_then(|object| object.get("login"))
                .and_then(serde_json::Value::as_str)
                .filter(|login| {
                    !login.is_empty()
                        && login.chars().count() <= 100
                        && login.chars().all(|ch| !ch.is_control())
                })
                .map(|login| answer.scrubbed(login));
            Ok(match login {
                Some(login) => format!("Signed in as {login}"),
                None => "Connected".to_owned(),
            })
        })
    }

    fn create_issue<'a>(
        &'a self,
        req: CreateIssue<'a>,
    ) -> BoxFuture<'a, Result<CreatedIssue, TrackerError>> {
        Box::pin(async move {
            let answer = self
                .api
                .create_issue(req.destination, req.title, req.body, req.label)
                .await
                .map_err(unreachable)?;
            let verdict = answer.classify(Success::Created);
            if verdict != Verdict::Accepted {
                return Err(failure(&answer, Success::Created));
            }
            let Some(number) = answer.issue_number() else {
                return Err(TrackerError {
                    verdict: Verdict::Other,
                    retry_after: None,
                    detail: "GitHub issue creation returned 201 with no issue number".to_owned(),
                    remaining: None,
                    status: Some(answer.status()),
                    unstamped: false,
                });
            };
            let url = answer
                .json_object()
                .and_then(|object| object.get("html_url"))
                .and_then(serde_json::Value::as_str)
                .map(|raw| answer.scrubbed(raw))
                .and_then(|raw| same_origin_url(&raw, &self.web_base))
                .unwrap_or_else(|| {
                    format!(
                        "{}/{}/issues/{number}",
                        self.web_base.trim_end_matches('/'),
                        req.destination
                    )
                });
            Ok(CreatedIssue {
                issue_id: number.to_string(),
                key: number.to_string(),
                url,
            })
        })
    }

    fn comment<'a>(
        &'a self,
        issue: &'a IssueRef,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), TrackerError>> {
        Box::pin(async move {
            let Ok(number) = issue.issue_id.parse::<i32>() else {
                return Err(TrackerError {
                    verdict: Verdict::Other,
                    retry_after: None,
                    detail: "the stored issue id is not a GitHub issue number".to_owned(),
                    remaining: None,
                    status: None,
                    unstamped: false,
                });
            };
            let answer = self
                .api
                .comment(&issue.destination, number, body)
                .await
                .map_err(unreachable)?;
            let verdict = answer.classify(Success::Created);
            if verdict == Verdict::Accepted {
                Ok(())
            } else {
                Err(failure(&answer, Success::Created))
            }
        })
    }

    fn close<'a>(
        &'a self,
        issue: &'a IssueRef,
        reason: CloseReason,
    ) -> BoxFuture<'a, Result<(), TrackerError>> {
        Box::pin(async move {
            let Ok(number) = issue.issue_id.parse::<i32>() else {
                return Err(TrackerError {
                    verdict: Verdict::Other,
                    retry_after: None,
                    detail: "the stored issue id is not a GitHub issue number".to_owned(),
                    remaining: None,
                    status: None,
                    unstamped: false,
                });
            };
            let reason = match reason {
                CloseReason::Completed => Some("completed"),
                CloseReason::Declined => Some("not_planned"),
                CloseReason::NoReason => None,
            };
            let answer = self
                .api
                .close_issue(&issue.destination, number, reason)
                .await
                .map_err(unreachable)?;
            let verdict = answer.classify(Success::Fetched);
            if verdict == Verdict::Accepted {
                Ok(())
            } else {
                Err(failure(&answer, Success::Fetched))
            }
        })
    }

    fn reopen<'a>(&'a self, issue: &'a IssueRef) -> BoxFuture<'a, Result<(), TrackerError>> {
        Box::pin(async move {
            let Ok(number) = issue.issue_id.parse::<i32>() else {
                return Err(TrackerError {
                    verdict: Verdict::NotFound,
                    retry_after: None,
                    detail: "the stored issue id is not a GitHub issue number".to_owned(),
                    remaining: None,
                    status: None,
                    unstamped: false,
                });
            };
            let answer = self
                .api
                .reopen_issue(&issue.destination, number)
                .await
                .map_err(unreachable)?;
            let verdict = answer.classify(Success::Fetched);
            if verdict == Verdict::Accepted {
                Ok(())
            } else {
                Err(failure(&answer, Success::Fetched))
            }
        })
    }

    fn read_states<'a>(
        &'a self,
        issues: &'a [IssueRef],
    ) -> BoxFuture<'a, Result<Vec<IssueOutcome>, TrackerError>> {
        Box::pin(async move {
            let mut outcomes = Vec::with_capacity(issues.len());
            for issue in issues {
                let Ok(number) = issue.issue_id.parse::<i32>() else {
                    outcomes.push(unchanged(issue));
                    continue;
                };
                let answer = self
                    .api
                    .get_issue(&issue.destination, number)
                    .await
                    .map_err(unreachable)?;
                if answer.cross_origin_redirect() {
                    outcomes.push(IssueOutcome::Moved {
                        to: redirect_destination(&answer, issue),
                        readable: None,
                    });
                    continue;
                }
                let verdict = answer.classify(Success::Fetched);
                if answer.redirected()
                    && matches!(
                        verdict,
                        Verdict::Unauthorized | Verdict::RepoDenied | Verdict::NotFound
                    )
                {
                    outcomes.push(IssueOutcome::Moved {
                        to: redirect_destination(&answer, issue),
                        readable: None,
                    });
                    continue;
                }
                match verdict {
                    Verdict::Accepted => {
                        let moved = answer
                            .json_object()
                            .and_then(|object| object.get("repository_url"))
                            .and_then(serde_json::Value::as_str)
                            .and_then(destination_from_url);
                        match moved {
                            Some(destination)
                                if !destination.eq_ignore_ascii_case(&issue.destination) =>
                            {
                                let found =
                                    found_issue(issue, &answer, &destination, &self.web_base);
                                outcomes.push(IssueOutcome::Moved {
                                    to: destination,
                                    readable: Some(found),
                                });
                            }
                            _ => outcomes.push(outcome_of(issue, &answer, &self.web_base)),
                        }
                    }
                    Verdict::NotFound => {
                        let destination_readable =
                            self.destination_readable(&issue.destination).await?;
                        outcomes.push(IssueOutcome::NotFound {
                            destination_readable,
                        });
                    }
                    _ => return Err(failure(&answer, Success::Fetched)),
                }
            }
            Ok(outcomes)
        })
    }

    fn find_issue<'a>(
        &'a self,
        destination: &'a str,
        key: Option<&'a str>,
        url: Option<&'a str>,
    ) -> BoxFuture<'a, Result<FoundIssue, TrackerError>> {
        Box::pin(async move {
            let number = requested_number(destination, key, url, &self.web_base)?;
            let answer = self
                .api
                .get_issue(destination, number)
                .await
                .map_err(unreachable)?;
            if answer.cross_origin_redirect() {
                return Err(TrackerError {
                    verdict: Verdict::Other,
                    retry_after: None,
                    detail: "Redirected to another origin without the credential. Set the \
                             address to the final URL."
                        .to_owned(),
                    remaining: None,
                    status: Some(answer.status()),
                    unstamped: false,
                });
            }
            if answer.classify(Success::Fetched) != Verdict::Accepted {
                return Err(failure(&answer, Success::Fetched));
            }
            let issue_ref = IssueRef {
                tracker_id: self.row.id,
                destination: destination.to_owned(),
                issue_id: number.to_string(),
                key: number.to_string(),
                url: format!(
                    "{}/{destination}/issues/{number}",
                    self.web_base.trim_end_matches('/')
                ),
            };
            Ok(found_issue(
                &issue_ref,
                &answer,
                destination,
                &self.web_base,
            ))
        })
    }
}

impl GithubTracker {
    /// Whether the token can read issues in `destination`.
    ///
    /// A 2xx Repo answer says so only when it holds `has_issues: true`; 401, 403
    /// and 404 say it cannot. Every other status is a Tracker error so the row
    /// stays unstamped.
    async fn destination_readable(&self, destination: &str) -> Result<bool, TrackerError> {
        let answer = self.api.get_repo(destination).await.map_err(unreachable)?;
        match answer.classify(Success::Fetched) {
            Verdict::Accepted => Ok(answer
                .json_object()
                .and_then(|object| object.get("has_issues"))
                .and_then(serde_json::Value::as_bool)
                .is_some_and(|has_issues| has_issues)),
            Verdict::Unauthorized | Verdict::RepoDenied | Verdict::NotFound => Ok(false),
            _ => Err(TrackerError {
                unstamped: true,
                ..failure(&answer, Success::Fetched)
            }),
        }
    }
}
