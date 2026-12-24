//! Forgejo behind the shared Tracker interface.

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
use flakeradar_core::dto::MAX_ISSUE_NUMBER;
use flakeradar_core::helpers::{issue_display_key, job_url, tracker_issue_url};
use flakeradar_core::text::strip_wire_whitespace;
use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::trackers::TrackerRow;
use url::Url;

pub use client::{API_PATH, Answer, Api, Success, TransportError};

/// The largest issue body FlakeRadar sends to Forgejo, in code points.
///
/// Forgejo 17 accepted a five-megabyte body in testing, so the server itself
/// sets no usable ceiling. GitHub's 65,536-character limit keeps one filed
/// issue readable and bounds what an instance sends; FlakeRadar's bodies are
/// normally far shorter.
const BODY_MAX_CHARS: usize = 65_536;

/// The largest issue title Forgejo accepts, in characters.
///
/// Forgejo's `CreateIssueForm` binds the title with `MaxSize(255)`, so a longer
/// title is refused.
const TITLE_MAX_CHARS: usize = 255;

/// The Forgejo Tracker adapter over the REST API v1.
#[derive(Clone)]
pub struct ForgejoTracker {
    row: TrackerRow,
    api: Api,
    web_base: String,
}

impl std::fmt::Debug for ForgejoTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForgejoTracker")
            .field("tracker", &self.row.id)
            .field("base", &self.api)
            .finish_non_exhaustive()
    }
}

impl ForgejoTracker {
    /// Builds a Forgejo Tracker client from its row and opened credential.
    ///
    /// # Errors
    ///
    /// Returns the shared HTTP client build error.
    pub fn new(row: TrackerRow, token: Secret, http: Http) -> anyhow::Result<Self> {
        let api = Api::from_http(token, &row.address, http);
        let web_base = row.web_base();
        Ok(Self { row, api, web_base })
    }

    /// The Tracker row this client serves.
    #[must_use]
    pub fn row(&self) -> &TrackerRow {
        &self.row
    }

    /// The Forgejo REST client used by this Tracker.
    #[must_use]
    pub fn api(&self) -> &Api {
        &self.api
    }
}

/// Builds a Tracker error from one non-success answer.
fn failure(answer: &Answer, success: Success) -> TrackerError {
    let verdict = answer.classify(success);
    let status = answer.status();
    TrackerError {
        verdict,
        retry_after: answer.retry_after(),
        detail: answer.scrubbed(&format!(
            "Forgejo answered {status}: {}",
            answer.error_message()
        )),
        remaining: (verdict == Verdict::RateLimited).then(|| answer.remaining_text()),
        status: Some(status),
        unstamped: false,
    }
}

/// The error for a read that the server sent to another origin.
fn redirected_away(answer: &Answer) -> TrackerError {
    TrackerError {
        verdict: Verdict::Other,
        retry_after: None,
        detail: "Redirected to another origin without the credential. Set the \
                 address to the final URL."
            .to_owned(),
        remaining: None,
        status: Some(answer.status()),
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

/// Builds an error for an answer whose shape is not what the operation needs.
fn other(detail: String, status: Option<u16>) -> TrackerError {
    TrackerError {
        verdict: Verdict::Other,
        retry_after: None,
        detail,
        remaining: None,
        status,
        unstamped: false,
    }
}

/// The encoded Destination path, or the refusal for one that is not `owner/repo`.
fn destination_path(destination: &str) -> Result<String, TrackerError> {
    client::destination_path(destination).ok_or_else(|| {
        other(
            format!("Forgejo Destination must be owner/repo, got {destination}"),
            None,
        )
    })
}

/// One stored issue's positive repository index, or `None` when it is not one.
fn issue_index(issue: &IssueRef) -> Option<i32> {
    issue
        .issue_id
        .parse::<i32>()
        .ok()
        .filter(|number| *number > 0 && i64::from(*number) <= MAX_ISSUE_NUMBER)
}

/// The error an issue operation answers for an unusable stored issue id.
fn invalid_issue_id(verdict: Verdict) -> TrackerError {
    TrackerError {
        verdict,
        retry_after: None,
        detail: "the stored issue id is not a Forgejo issue number".to_owned(),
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

/// An absolute URL on `web_base`'s origin and under its path, naming `number` in `destination`.
fn web_url_under_base(raw: &str, destination: &str, number: i32, web_base: &str) -> Option<String> {
    let url = job_url(raw);
    if url.is_empty() {
        return None;
    }
    let parsed = Url::parse(&url).ok()?;
    let base = Url::parse(web_base).ok()?;
    if parsed.origin() != base.origin() {
        return None;
    }
    let base_path = base.path().trim_end_matches('/');
    if base_path.is_empty() {
        return (parse_url(&url, destination, web_base).ok() == Some(number)).then_some(url);
    }
    let path = parsed.path();
    if !(path == base_path || path.starts_with(&format!("{base_path}/"))) {
        return None;
    }
    (parse_url(&url, destination, web_base).ok() == Some(number)).then_some(url)
}

/// The `owner/repo` one Forgejo URL names, when its path has that shape.
fn destination_from_url(raw: &str, web_base: &str) -> Option<String> {
    let url = job_url(raw);
    if url.is_empty() {
        return None;
    }
    let parsed = Url::parse(&url).ok()?;
    let base = Url::parse(web_base).ok()?;
    let base_path = base.path().trim_end_matches('/');
    let path = parsed.path();
    let relative = match path.strip_prefix(base_path) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest,
        _ => path,
    };
    let segments: Vec<&str> = relative
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let (owner, repo) = match segments.as_slice() {
        ["api", "v1", "repos", owner, repo, ..]
        | ["repos", owner, repo, ..]
        | [owner, repo, "issues" | "pulls", ..] => (*owner, *repo),
        _ => return None,
    };
    Some(format!("{owner}/{repo}"))
}

/// The Destination a redirect points at, or the issue's own when the URL has none.
fn redirect_destination(answer: &Answer, issue: &IssueRef, web_base: &str) -> String {
    let direct = answer
        .location()
        .and_then(|location| destination_from_url(location, web_base));
    let resolved_location = answer.location().and_then(|location| {
        let base = answer.final_url().unwrap_or(web_base);
        Url::parse(base)
            .ok()?
            .join(location)
            .ok()
            .map(|url| url.to_string())
    });
    let resolved = resolved_location
        .as_deref()
        .and_then(|location| destination_from_url(location, web_base));
    let final_url = answer
        .final_url()
        .and_then(|url| destination_from_url(url, web_base));
    direct
        .or(resolved)
        .or(final_url)
        .unwrap_or_else(|| issue.destination.clone())
}

/// One issue answer mapped to the found issue, for `destination`.
fn found_issue(
    issue: &IssueRef,
    answer: &Answer,
    destination: &str,
    web_base: &str,
    declined_label: &str,
) -> FoundIssue {
    let number = answer.issue_number();
    let key = number.map_or_else(
        || issue.key.clone(),
        |number| issue_display_key(TrackerKind::Forgejo, &number.to_string()),
    );
    let issue_id = number.map_or_else(|| issue.issue_id.clone(), |number| number.to_string());
    let html_url = number
        .or_else(|| issue.issue_id.parse::<i32>().ok())
        .and_then(|number| {
            let raw = answer
                .json_object()
                .and_then(|object| object.get("html_url"))
                .and_then(serde_json::Value::as_str)
                .map(|raw| answer.scrubbed(raw))?;
            web_url_under_base(&raw, destination, number, web_base)
        });
    let url = html_url.unwrap_or_else(|| issue.url.clone());
    let closed = answer.issue_state().as_deref() == Some("closed");
    let declined = answer.has_label(None, declined_label);
    let (state, close_reason) = if closed {
        if declined {
            (IssueState::Declined, CloseReason::Declined)
        } else {
            (IssueState::Open, CloseReason::Completed)
        }
    } else {
        (IssueState::Open, CloseReason::NoReason)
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
fn outcome_of(
    issue: &IssueRef,
    answer: &Answer,
    web_base: &str,
    declined_label: &str,
) -> IssueOutcome {
    let found = found_issue(issue, answer, &issue.destination, web_base, declined_label);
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

impl ForgejoTracker {
    /// Finds or creates one label in `destination` and answers its numeric ID.
    async fn ensure_label(&self, destination: &str, name: &str) -> Result<i64, TrackerError> {
        for page in 1..=client::MAX_LABEL_PAGES {
            let answer = self
                .api
                .list_labels(destination, page)
                .await
                .map_err(unreachable)?;
            if answer.classify(Success::Ok) != Verdict::Accepted {
                return Err(failure(&answer, Success::Ok));
            }
            let Some(labels) = answer.json_array() else {
                return Err(other(
                    answer.scrubbed("Forgejo label list was not a JSON array"),
                    Some(answer.status()),
                ));
            };
            if let Some(id) = labels.iter().find_map(|label| {
                let object = label.as_object()?;
                if object.get("name")?.as_str()? != name {
                    return None;
                }
                let id = object.get("id")?.as_i64()?;
                (id > 0).then_some(id)
            }) {
                return Ok(id);
            }
            if labels.is_empty() {
                break;
            }
        }
        let answer = self
            .api
            .create_label(destination, name)
            .await
            .map_err(unreachable)?;
        if answer.classify(Success::Created) != Verdict::Accepted {
            return Err(failure(&answer, Success::Created));
        }
        let id = answer.label_id().ok_or_else(|| {
            other(
                answer.scrubbed("Forgejo label creation returned no label id"),
                Some(answer.status()),
            )
        })?;
        if answer.label_name() != Some(name) {
            return Err(other(
                answer.scrubbed("Forgejo label creation returned another label name"),
                Some(answer.status()),
            ));
        }
        Ok(id)
    }

    /// Adds `label_id` to one issue, checking that the server kept it.
    async fn add_label(
        &self,
        destination: &str,
        number: i32,
        label_id: i64,
        name: &str,
    ) -> Result<(), TrackerError> {
        let answer = self
            .api
            .add_label(destination, number, label_id)
            .await
            .map_err(unreachable)?;
        if answer.classify(Success::Ok) != Verdict::Accepted {
            return Err(failure(&answer, Success::Ok));
        }
        if !answer.has_label(Some(label_id), name) {
            return Err(other(
                answer.scrubbed(&format!(
                    "Forgejo did not apply label {name} to issue #{number}"
                )),
                Some(answer.status()),
            ));
        }
        Ok(())
    }

    /// Whether the token can read issues in `destination`.
    ///
    /// The issue-scoped token cannot read the repository itself, so the probe
    /// reads its pinned issues: that route requires a readable repository with
    /// the issues unit enabled and answers 404 otherwise.
    async fn destination_readable(&self, destination: &str) -> Result<bool, TrackerError> {
        let encoded = destination_path(destination)?;
        let answer = self
            .api
            .pinned_issues(&encoded)
            .await
            .map_err(unreachable)?;
        match answer.classify(Success::Ok) {
            Verdict::Accepted => Ok(answer.json_array().is_some()),
            Verdict::Unauthorized | Verdict::RepoDenied | Verdict::NotFound | Verdict::Gone => {
                Ok(false)
            }
            _ => Err(TrackerError {
                unstamped: true,
                ..failure(&answer, Success::Ok)
            }),
        }
    }
}

/// Parses a Forgejo issue key such as `12` or `#12`.
fn parse_key(key: &str) -> Result<i32, TrackerError> {
    let text = strip_wire_whitespace(key);
    let digits = text.strip_prefix('#').unwrap_or(text);
    let number = digits.parse::<i32>().ok().filter(|number| *number > 0);
    number.ok_or_else(|| TrackerError {
        verdict: Verdict::NotFound,
        retry_after: None,
        detail: "the issue key is not a Forgejo issue number".to_owned(),
        remaining: None,
        status: None,
        unstamped: false,
    })
}

/// Parses a Forgejo issue URL on `web_base` in `destination`.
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
    let parsed = Url::parse(&raw).map_err(|_error| invalid())?;
    let base = Url::parse(web_base).map_err(|_error| invalid())?;
    if parsed.origin() != base.origin() || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(invalid());
    }
    let base_path = base.path().trim_end_matches('/');
    let path = parsed.path();
    let relative = if base_path.is_empty() {
        path
    } else {
        let rest = path.strip_prefix(base_path).ok_or_else(invalid)?;
        if !rest.is_empty() && !rest.starts_with('/') {
            return Err(invalid());
        }
        rest
    };
    let parts: Vec<&str> = relative
        .trim_matches('/')
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let number = parts
        .last()
        .and_then(|part| part.parse::<i32>().ok())
        .filter(|number| *number > 0 && i64::from(*number) <= MAX_ISSUE_NUMBER)
        .ok_or_else(invalid)?;
    if parts.len() < 4 || parts.get(parts.len() - 2).copied() != Some("issues") {
        return Err(invalid());
    }
    let found_destination = parts
        .len()
        .checked_sub(2)
        .and_then(|len| parts.get(..len))
        .map(|parts| parts.join("/"))
        .ok_or_else(invalid)?;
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
            detail: "the key and url name different Forgejo issues".to_owned(),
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

impl Tracker for ForgejoTracker {
    fn name(&self) -> &str {
        &self.row.name
    }

    fn kind(&self) -> TrackerKind {
        TrackerKind::Forgejo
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
            let answer = self.api.search_issues().await.map_err(unreachable)?;
            if answer.cross_origin_redirect() {
                return Err(redirected_away(&answer));
            }
            if answer.classify(Success::Ok) != Verdict::Accepted {
                return Err(failure(&answer, Success::Ok));
            }
            if answer.json_array().is_none() {
                return Err(other(
                    answer.scrubbed("Forgejo issue search answered with no JSON list"),
                    Some(answer.status()),
                ));
            }
            Ok("Connected".to_owned())
        })
    }

    fn create_issue<'a>(
        &'a self,
        req: CreateIssue<'a>,
    ) -> BoxFuture<'a, Result<CreatedIssue, TrackerError>> {
        Box::pin(async move {
            let destination = destination_path(req.destination)?;
            let label_id = self.ensure_label(&destination, req.label).await?;
            let answer = self
                .api
                .create_issue(&destination, req.title, req.body, label_id)
                .await
                .map_err(unreachable)?;
            if answer.cross_origin_redirect() {
                return Err(redirected_away(&answer));
            }
            if answer.classify(Success::Created) != Verdict::Accepted {
                return Err(failure(&answer, Success::Created));
            }
            let Some(number) = answer.issue_number() else {
                return Err(other(
                    answer.scrubbed(&format!(
                        "Forgejo issue creation returned {} with no issue number",
                        answer.status()
                    )),
                    Some(answer.status()),
                ));
            };
            if !answer.has_label(Some(label_id), req.label)
                && let Err(error) = self
                    .add_label(&destination, number, label_id, req.label)
                    .await
            {
                tracing::warn!(
                    name: "tracker.forgejo.label_missing",
                    repo = %req.destination,
                    number,
                    label = %req.label,
                    body = %error.detail,
                    "Forgejo created the issue without its label"
                );
            }
            let url = answer
                .json_object()
                .and_then(|object| object.get("html_url"))
                .and_then(serde_json::Value::as_str)
                .map(|raw| answer.scrubbed(raw))
                .and_then(|raw| web_url_under_base(&raw, req.destination, number, &self.web_base))
                .unwrap_or_else(|| {
                    tracker_issue_url(
                        TrackerKind::Forgejo,
                        &self.web_base,
                        req.destination,
                        &number.to_string(),
                    )
                });
            Ok(CreatedIssue {
                issue_id: number.to_string(),
                key: issue_display_key(TrackerKind::Forgejo, &number.to_string()),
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
            let destination = destination_path(&issue.destination)?;
            let Some(number) = issue_index(issue) else {
                return Err(invalid_issue_id(Verdict::Other));
            };
            let answer = self
                .api
                .comment(&destination, number, body)
                .await
                .map_err(unreachable)?;
            if answer.classify(Success::Created) == Verdict::Accepted {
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
            let destination = destination_path(&issue.destination)?;
            let Some(number) = issue_index(issue) else {
                return Err(invalid_issue_id(Verdict::Other));
            };
            if reason == CloseReason::Declined {
                let label_id = self
                    .ensure_label(&destination, &self.row.declined_label)
                    .await?;
                self.add_label(&destination, number, label_id, &self.row.declined_label)
                    .await?;
            }
            let answer = self
                .api
                .set_issue_state(&destination, number, "closed")
                .await
                .map_err(unreachable)?;
            if answer.classify(Success::Created) != Verdict::Accepted {
                return Err(failure(&answer, Success::Created));
            }
            if reason != CloseReason::Declined && answer.has_label(None, &self.row.declined_label) {
                let labels: Vec<i64> = answer
                    .json_object()
                    .and_then(|object| object.get("labels"))
                    .and_then(serde_json::Value::as_array)
                    .map_or_else(Vec::new, |labels| {
                        labels
                            .iter()
                            .filter_map(|label| {
                                let object = label.as_object()?;
                                if object.get("name")?.as_str()? != self.row.declined_label {
                                    return None;
                                }
                                let id = object.get("id")?.as_i64()?;
                                (id > 0).then_some(id)
                            })
                            .collect()
                    });
                for label_id in labels {
                    let deleted = self
                        .api
                        .delete_label(&destination, number, label_id)
                        .await
                        .map_err(unreachable)?;
                    if deleted.classify(Success::NoContent) != Verdict::Accepted {
                        return Err(failure(&deleted, Success::NoContent));
                    }
                }
            }
            Ok(())
        })
    }

    fn reopen<'a>(&'a self, issue: &'a IssueRef) -> BoxFuture<'a, Result<(), TrackerError>> {
        Box::pin(async move {
            let destination = destination_path(&issue.destination)?;
            let Some(number) = issue_index(issue) else {
                return Err(invalid_issue_id(Verdict::NotFound));
            };
            let answer = self
                .api
                .set_issue_state(&destination, number, "open")
                .await
                .map_err(unreachable)?;
            if answer.classify(Success::Created) == Verdict::Accepted {
                Ok(())
            } else {
                Err(failure(&answer, Success::Created))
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
                let destination = destination_path(&issue.destination)?;
                let Some(number) = issue_index(issue) else {
                    outcomes.push(unchanged(issue));
                    continue;
                };
                let answer = self
                    .api
                    .get_issue(&destination, number)
                    .await
                    .map_err(unreachable)?;
                if answer.cross_origin_redirect() {
                    return Err(redirected_away(&answer));
                }
                let verdict = answer.classify(Success::Ok);
                if answer.redirected() && verdict == Verdict::NotFound {
                    outcomes.push(IssueOutcome::Moved {
                        to: redirect_destination(&answer, issue, &self.web_base),
                        readable: None,
                    });
                    continue;
                }
                match verdict {
                    Verdict::Accepted => {
                        if answer.is_pull_request() {
                            outcomes.push(IssueOutcome::NotFound {
                                destination_readable: true,
                            });
                            continue;
                        }
                        let moved = answer.repository_full_name();
                        match moved {
                            Some(new_destination)
                                if !new_destination.eq_ignore_ascii_case(&issue.destination) =>
                            {
                                let found = found_issue(
                                    issue,
                                    &answer,
                                    &new_destination,
                                    &self.web_base,
                                    &self.row.declined_label,
                                );
                                outcomes.push(IssueOutcome::Moved {
                                    to: new_destination,
                                    readable: Some(found),
                                });
                            }
                            _ => outcomes.push(outcome_of(
                                issue,
                                &answer,
                                &self.web_base,
                                &self.row.declined_label,
                            )),
                        }
                    }
                    Verdict::NotFound => {
                        let destination_readable =
                            self.destination_readable(&issue.destination).await?;
                        outcomes.push(IssueOutcome::NotFound {
                            destination_readable,
                        });
                    }
                    _ => return Err(failure(&answer, Success::Ok)),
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
            let encoded = destination_path(destination)?;
            let answer = self
                .api
                .get_issue(&encoded, number)
                .await
                .map_err(unreachable)?;
            if answer.cross_origin_redirect() {
                return Err(redirected_away(&answer));
            }
            if answer.classify(Success::Ok) != Verdict::Accepted {
                return Err(failure(&answer, Success::Ok));
            }
            if answer.is_pull_request() {
                return Err(TrackerError {
                    verdict: Verdict::NotFound,
                    retry_after: None,
                    detail: "the issue is a Forgejo pull request, not an issue".to_owned(),
                    remaining: None,
                    status: Some(answer.status()),
                    unstamped: false,
                });
            }
            let issue_id = number.to_string();
            let issue_ref = IssueRef {
                tracker_id: self.row.id,
                destination: destination.to_owned(),
                issue_id: issue_id.clone(),
                key: issue_display_key(TrackerKind::Forgejo, &issue_id),
                url: tracker_issue_url(
                    TrackerKind::Forgejo,
                    &self.web_base,
                    destination,
                    &issue_id,
                ),
            };
            Ok(found_issue(
                &issue_ref,
                &answer,
                destination,
                &self.web_base,
                &self.row.declined_label,
            ))
        })
    }
}
