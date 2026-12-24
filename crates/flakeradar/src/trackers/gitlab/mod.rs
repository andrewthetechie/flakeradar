//! GitLab behind the shared Tracker interface.

// Rust guideline compliant 2026-07-21

pub(crate) mod client;

use std::collections::{BTreeMap, BTreeSet};

use flakeradar_core::dto::MAX_ISSUE_NUMBER;
use flakeradar_core::helpers::job_url;
use flakeradar_core::text::strip_wire_whitespace;
use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::trackers::TrackerRow;
use serde_json::Value;

use crate::BoxFuture;
use crate::settings::Secret;
use crate::trackers::http::Http;
use crate::trackers::policy::Verdict;
use crate::trackers::{
    CloseReason, CreateIssue, CreatedIssue, FoundIssue, IssueOutcome, IssueRef, StateReadBudget,
    StateReadPlan, Tracker, TrackerError, TrackerLimits,
};

pub use client::{
    API_PATH, Answer, Api, BODY_MAX_CHARS, STATE_BATCH, Success, TransportError, rest_base,
};

/// The issue state GitLab reports for an open issue.
const STATE_OPENED: &str = "opened";

/// The issue state GitLab reports for a closed issue.
const STATE_CLOSED: &str = "closed";

/// The largest issue title GitLab accepts, in characters.
pub const TITLE_MAX_CHARS: usize = 255;

/// The GitLab Tracker HTTP response adapter.
#[derive(Clone)]
pub struct GitLabTracker {
    row: TrackerRow,
    api: Api,
    web_base: String,
}

impl std::fmt::Debug for GitLabTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitLabTracker")
            .field("tracker", &self.row.id)
            .field("base", &self.api)
            .finish_non_exhaustive()
    }
}

impl GitLabTracker {
    /// Builds a GitLab Tracker client from its row and opened credential.
    ///
    /// # Errors
    ///
    /// Returns the shared HTTP client build error.
    pub fn new(row: TrackerRow, token: Secret, http: Http) -> anyhow::Result<Self> {
        let api = Api::from_http(token, &row.address, http);
        Ok(Self {
            web_base: row.web_base(),
            row,
            api,
        })
    }

    /// The Tracker row this client serves.
    #[must_use]
    pub fn row(&self) -> &TrackerRow {
        &self.row
    }

    /// The GitLab REST client used by this Tracker.
    #[must_use]
    pub fn api(&self) -> &Api {
        &self.api
    }
}

/// The message one GitLab error object carries.
fn answer_message(object: &Value) -> String {
    if let Some(message) = object.get("message") {
        return message
            .as_str()
            .map_or_else(|| message.to_string(), str::to_owned);
    }
    if let Some(description) = object.get("error_description").and_then(Value::as_str) {
        return description.to_owned();
    }
    object
        .get("error")
        .and_then(Value::as_str)
        .map_or_else(|| "answer without a message".to_owned(), str::to_owned)
}

/// Builds a Tracker error from one non-success answer.
fn failure(answer: &Answer, success: Success) -> TrackerError {
    let verdict = answer.classify(success);
    let status = answer.status();
    let message = match answer.json_object() {
        None => "non-JSON answer".to_owned(),
        Some(object) => answer_message(object),
    };
    let retry_after = if verdict == Verdict::RateLimited {
        answer.retry_after()
    } else {
        None
    };
    TrackerError {
        verdict,
        retry_after,
        detail: answer.scrubbed(&format!("GitLab answered {status}: {message}")),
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

/// A redirect across origins, which the client leaves unfollowed with the credential attached.
fn cross_origin_redirect(answer: &Answer) -> TrackerError {
    TrackerError {
        verdict: Verdict::Other,
        retry_after: None,
        detail: "Redirected to another origin without the credential. Set the address to the \
                 final URL."
            .to_owned(),
        remaining: None,
        status: Some(answer.status()),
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

/// The web URL GitLab builds for an issue when no trusted `web_url` answered.
fn built_issue_url(web_base: &str, destination: &str, iid: i32) -> String {
    format!(
        "{}/{}/-/issues/{iid}",
        web_base.trim_end_matches('/'),
        destination.trim_matches('/')
    )
}

/// The issue iid an issue object carries, when it is in range.
fn issue_iid(object: &Value) -> Option<i32> {
    let iid = object.get("iid")?.as_i64()?;
    if !(1..=MAX_ISSUE_NUMBER).contains(&iid) {
        return None;
    }
    i32::try_from(iid).ok()
}

/// The display key of an issue object.
fn display_key(object: &Value, iid: i32) -> String {
    let short = object
        .get("references")
        .and_then(|references| references.get("short"))
        .and_then(Value::as_str);
    if let Some(text) = short
        && text.starts_with('#')
        && text.get(1..).and_then(|rest| rest.parse::<i32>().ok()) == Some(iid)
    {
        return text.to_owned();
    }
    format!("#{iid}")
}

/// Whether an issue object carries a non-zero `moved_to_id`.
fn moved_to_id(object: &Value) -> Option<i64> {
    object
        .get("moved_to_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
}

/// Whether an issue object carries `declined_label`.
fn has_declined_label(object: &Value, declined_label: &str) -> bool {
    object
        .get("labels")
        .and_then(Value::as_array)
        .is_some_and(|labels| {
            labels.iter().any(|label| {
                label
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(declined_label))
            })
        })
}

/// A `web_url` on `web_base` under `destination` that ends in an issue path.
fn trusted_web_url(raw: &str, web_base: &str, destination: &str, iid: i32) -> Option<String> {
    let url = job_url(raw);
    if url.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(&url).ok()?;
    let base = url::Url::parse(web_base).ok()?;
    if parsed.origin() != base.origin() || parsed.query().is_some() || parsed.fragment().is_some() {
        return None;
    }
    let path = parsed.path().to_lowercase();
    let base_path = base.path().trim_end_matches('/').to_lowercase();
    let destination = destination.trim_matches('/').to_lowercase();
    let prefix = if base_path.is_empty() {
        format!("/{destination}/")
    } else {
        format!("{base_path}/{destination}/")
    };
    if !path.starts_with(&prefix) {
        return None;
    }
    let suffix = format!("/{iid}");
    let rest = path.strip_suffix(&suffix)?;
    let tail = rest.strip_prefix(&prefix).unwrap_or_default();
    matches!(tail, "-/issues" | "-/work_items" | "issues").then_some(url)
}

/// The found-issue fields one issue object names, when it is usable.
fn issue_fields(
    object: &Value,
    destination: &str,
    fallback_url: String,
    web_base: &str,
    declined_label: &str,
) -> Option<FoundIssue> {
    let iid = issue_iid(object)?;
    let url = object
        .get("web_url")
        .and_then(Value::as_str)
        .and_then(|raw| trusted_web_url(raw, web_base, destination, iid))
        .unwrap_or(fallback_url);
    let state_text = object.get("state").and_then(Value::as_str);
    let (state, close_reason) = match state_text {
        Some(STATE_CLOSED) if has_declined_label(object, declined_label) => {
            (IssueState::Declined, CloseReason::Declined)
        }
        Some(STATE_CLOSED) => (IssueState::Open, CloseReason::Completed),
        _ => (IssueState::Open, CloseReason::NoReason),
    };
    Some(FoundIssue {
        issue_id: iid.to_string(),
        key: display_key(object, iid),
        url,
        destination: destination.to_owned(),
        state,
        close_reason,
    })
}

/// One issue object mapped into the shared outcome vocabulary.
fn outcome_of(
    issue: &IssueRef,
    object: &Value,
    web_base: &str,
    declined_label: &str,
) -> IssueOutcome {
    if moved_to_id(object).is_some() {
        return IssueOutcome::Moved {
            to: issue.destination.clone(),
            readable: None,
        };
    }
    let Some(found) = issue_fields(
        object,
        &issue.destination,
        issue.url.clone(),
        web_base,
        declined_label,
    ) else {
        return IssueOutcome::Unchanged(FoundIssue {
            issue_id: issue.issue_id.clone(),
            key: issue.key.clone(),
            url: issue.url.clone(),
            destination: issue.destination.clone(),
            state: IssueState::Open,
            close_reason: CloseReason::NoReason,
        });
    };
    match object.get("state").and_then(Value::as_str) {
        Some(STATE_OPENED) => IssueOutcome::Open(found),
        Some(STATE_CLOSED) => {
            let reason = found.close_reason;
            IssueOutcome::Closed {
                issue: found,
                reason,
            }
        }
        _ => IssueOutcome::Unchanged(found),
    }
}

/// Whether a project object says issues can be read there.
fn project_issues_readable(object: &Value) -> bool {
    if let Some(level) = object.get("issues_access_level").and_then(Value::as_str) {
        return !level.eq_ignore_ascii_case("disabled");
    }
    if let Some(enabled) = object.get("issues_enabled").and_then(Value::as_bool) {
        return enabled;
    }
    true
}

/// Whether a project object names the requested project by id or path.
fn project_identity_matches(object: &Value, destination: &str) -> bool {
    let destination = destination.trim_matches('/');
    if let Ok(id) = destination.parse::<i64>()
        && object.get("id").and_then(Value::as_i64) == Some(id)
    {
        return true;
    }
    object
        .get("path_with_namespace")
        .and_then(Value::as_str)
        .is_some_and(|path| path.trim_matches('/').eq_ignore_ascii_case(destination))
}

/// Whether a failed read belongs to the whole Tracker rather than one Destination.
fn token_wide(error: &TrackerError) -> bool {
    matches!(
        error.verdict,
        Verdict::Unauthorized | Verdict::RateLimited | Verdict::Unreachable
    ) || error
        .status
        .is_some_and(|status| (300..400).contains(&status))
}

/// Whether the slice budget is spent, when a budget was handed in.
fn budget_spent(budget: Option<&StateReadBudget<'_>>) -> bool {
    budget.is_some_and(StateReadBudget::spent)
}

/// Parses a GitLab issue key such as `12` or `#12`.
fn parse_key(key: &str) -> Result<i32, TrackerError> {
    let text = strip_wire_whitespace(key);
    let digits = text.strip_prefix('#').unwrap_or(text);
    digits
        .parse::<i32>()
        .ok()
        .filter(|iid| *iid > 0 && i64::from(*iid) <= MAX_ISSUE_NUMBER)
        .ok_or_else(|| TrackerError {
            verdict: Verdict::NotFound,
            retry_after: None,
            detail: "the issue key is not a GitLab issue iid".to_owned(),
            remaining: None,
            status: None,
            unstamped: false,
        })
}

/// Parses a GitLab issue URL on `web_base` under `destination`.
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
    let path = parsed.path().to_lowercase();
    let base_path = base.path().trim_end_matches('/').to_lowercase();
    let destination = destination.trim_matches('/').to_lowercase();
    let prefix = if base_path.is_empty() {
        format!("/{destination}/-/")
    } else {
        format!("{base_path}/{destination}/-/")
    };
    if !path.starts_with(&prefix) {
        return Err(invalid());
    }
    let rest = path.strip_prefix(&prefix).unwrap_or_default();
    let id_text = if let Some(id) = rest.strip_prefix("issues/") {
        id
    } else if let Some(id) = rest.strip_prefix("work_items/") {
        id
    } else {
        return Err(invalid());
    };
    if id_text.contains('/') {
        return Err(invalid());
    }
    id_text
        .parse::<i32>()
        .ok()
        .filter(|iid| *iid > 0 && i64::from(*iid) <= MAX_ISSUE_NUMBER)
        .ok_or_else(invalid)
}

/// The iid a key and URL pair names, when they agree.
fn requested_iid(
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
            detail: "the key and url name different GitLab issues".to_owned(),
            remaining: None,
            status: None,
            unstamped: false,
        }),
        (Some(iid), _) | (_, Some(iid)) => Ok(iid),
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

impl Tracker for GitLabTracker {
    fn name(&self) -> &str {
        &self.row.name
    }

    fn kind(&self) -> TrackerKind {
        TrackerKind::GitLab
    }

    fn limits(&self) -> TrackerLimits {
        TrackerLimits {
            title_max_chars: TITLE_MAX_CHARS,
            body_max_chars: BODY_MAX_CHARS,
            state_batch: STATE_BATCH,
        }
    }

    fn check_connection(&self) -> BoxFuture<'_, Result<String, TrackerError>> {
        Box::pin(async move {
            let answer = self.api.get_user().await.map_err(unreachable)?;
            if answer.cross_origin_redirect() {
                return Err(cross_origin_redirect(&answer));
            }
            if answer.classify(Success::Fetched) != Verdict::Accepted {
                return Err(failure(&answer, Success::Fetched));
            }
            let username = answer
                .json_object()
                .and_then(|object| object.get("username"))
                .and_then(Value::as_str)
                .filter(|username| {
                    !username.is_empty()
                        && username.chars().count() <= 100
                        && username.chars().all(|ch| !ch.is_control())
                })
                .map(|username| answer.scrubbed(username));
            Ok(match username {
                Some(username) => format!("Signed in as {username}"),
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
            if answer.cross_origin_redirect() {
                return Err(cross_origin_redirect(&answer));
            }
            if answer.classify(Success::Created) != Verdict::Accepted {
                return Err(failure(&answer, Success::Created));
            }
            let Some(object) = answer.json_object() else {
                return Err(TrackerError {
                    verdict: Verdict::Other,
                    retry_after: None,
                    detail: "GitLab issue creation returned 201 with no issue iid".to_owned(),
                    remaining: None,
                    status: Some(answer.status()),
                    unstamped: false,
                });
            };
            let Some(iid) = issue_iid(object) else {
                return Err(TrackerError {
                    verdict: Verdict::Other,
                    retry_after: None,
                    detail: "GitLab issue creation returned 201 with no issue iid".to_owned(),
                    remaining: None,
                    status: Some(answer.status()),
                    unstamped: false,
                });
            };
            let fallback = built_issue_url(&self.web_base, req.destination, iid);
            let url = object
                .get("web_url")
                .and_then(Value::as_str)
                .and_then(|raw| trusted_web_url(raw, &self.web_base, req.destination, iid))
                .unwrap_or(fallback);
            Ok(CreatedIssue {
                issue_id: iid.to_string(),
                key: display_key(object, iid),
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
            let Ok(iid) = issue.issue_id.parse::<i32>() else {
                return Err(TrackerError {
                    verdict: Verdict::Other,
                    retry_after: None,
                    detail: "the stored issue id is not a GitLab issue iid".to_owned(),
                    remaining: None,
                    status: None,
                    unstamped: false,
                });
            };
            let answer = self
                .api
                .comment(&issue.destination, iid, body)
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
            let Ok(iid) = issue.issue_id.parse::<i32>() else {
                return Err(TrackerError {
                    verdict: Verdict::Other,
                    retry_after: None,
                    detail: "the stored issue id is not a GitLab issue iid".to_owned(),
                    remaining: None,
                    status: None,
                    unstamped: false,
                });
            };
            let body = match reason {
                CloseReason::Declined => serde_json::json!({
                    "state_event": "close",
                    "add_labels": self.row.declined_label,
                }),
                CloseReason::Completed | CloseReason::NoReason => serde_json::json!({
                    "state_event": "close",
                    "remove_labels": self.row.declined_label,
                }),
            };
            let answer = self
                .api
                .update_issue(&issue.destination, iid, body)
                .await
                .map_err(unreachable)?;
            if answer.classify(Success::Fetched) == Verdict::Accepted {
                Ok(())
            } else {
                Err(failure(&answer, Success::Fetched))
            }
        })
    }

    fn reopen<'a>(&'a self, issue: &'a IssueRef) -> BoxFuture<'a, Result<(), TrackerError>> {
        Box::pin(async move {
            let Ok(iid) = issue.issue_id.parse::<i32>() else {
                return Err(TrackerError {
                    verdict: Verdict::NotFound,
                    retry_after: None,
                    detail: "the stored issue id is not a GitLab issue iid".to_owned(),
                    remaining: None,
                    status: None,
                    unstamped: false,
                });
            };
            let answer = self
                .api
                .update_issue(
                    &issue.destination,
                    iid,
                    serde_json::json!({"state_event": "reopen"}),
                )
                .await
                .map_err(unreachable)?;
            if answer.classify(Success::Fetched) == Verdict::Accepted {
                Ok(())
            } else {
                Err(failure(&answer, Success::Fetched))
            }
        })
    }

    fn state_read_plan(&self) -> BoxFuture<'_, Result<StateReadPlan, TrackerError>> {
        Box::pin(async {
            Ok(StateReadPlan {
                batch_limit: STATE_BATCH,
                one_destination: true,
            })
        })
    }

    fn read_states<'a>(
        &'a self,
        issues: &'a [IssueRef],
    ) -> BoxFuture<'a, Result<Vec<IssueOutcome>, TrackerError>> {
        self.read_states_within(issues, None)
    }

    fn read_states_within<'a>(
        &'a self,
        issues: &'a [IssueRef],
        budget: Option<&'a StateReadBudget<'a>>,
    ) -> BoxFuture<'a, Result<Vec<IssueOutcome>, TrackerError>> {
        Box::pin(async move {
            if let [issue] = issues {
                return self.read_one(issue).await.map(|outcome| vec![outcome]);
            }
            let mut outcomes: BTreeMap<usize, IssueOutcome> = BTreeMap::new();
            let mut base = 0_usize;
            for chunk in issues.chunks(STATE_BATCH) {
                let mut by_destination: BTreeMap<String, Vec<(usize, &IssueRef)>> = BTreeMap::new();
                for (offset, issue) in chunk.iter().enumerate() {
                    by_destination
                        .entry(issue.destination.clone())
                        .or_default()
                        .push((base + offset, issue));
                }
                for (destination, entries) in by_destination {
                    let mut valid: Vec<(usize, &IssueRef, i32)> = Vec::new();
                    for (index, issue) in entries {
                        match issue.issue_id.parse::<i32>() {
                            Ok(iid) => valid.push((index, issue, iid)),
                            Err(_) => {
                                outcomes.insert(index, unchanged(issue));
                            }
                        }
                    }
                    if valid.is_empty() {
                        continue;
                    }
                    if let [(index, issue, _iid)] = valid.as_slice() {
                        match self.read_one(issue).await {
                            Ok(outcome) => {
                                outcomes.insert(*index, outcome);
                            }
                            Err(error) if token_wide(&error) => return Err(error),
                            Err(error) => {
                                outcomes.insert(*index, IssueOutcome::Failed(error));
                            }
                        }
                        continue;
                    }
                    let refs: Vec<&IssueRef> = valid.iter().map(|(_, issue, _)| *issue).collect();
                    let iids: Vec<i32> = valid.iter().map(|(_, _, iid)| *iid).collect();
                    let batch = self.read_batch(&destination, &refs, &iids, budget).await?;
                    for ((index, _, _), outcome) in valid.into_iter().zip(batch) {
                        outcomes.insert(index, outcome);
                    }
                }
                base += chunk.len();
            }
            Ok(outcomes.into_values().collect())
        })
    }

    fn find_issue<'a>(
        &'a self,
        destination: &'a str,
        key: Option<&'a str>,
        url: Option<&'a str>,
    ) -> BoxFuture<'a, Result<FoundIssue, TrackerError>> {
        Box::pin(async move {
            let iid = requested_iid(destination, key, url, &self.web_base)?;
            let answer = self
                .api
                .get_issue(destination, iid)
                .await
                .map_err(unreachable)?;
            if answer.cross_origin_redirect() {
                return Err(cross_origin_redirect(&answer));
            }
            if answer.classify(Success::Fetched) != Verdict::Accepted {
                return Err(failure(&answer, Success::Fetched));
            }
            let Some(object) = answer.json_object() else {
                return Err(TrackerError {
                    verdict: Verdict::Other,
                    retry_after: None,
                    detail: "GitLab issue answer has no JSON object".to_owned(),
                    remaining: None,
                    status: Some(answer.status()),
                    unstamped: false,
                });
            };
            if moved_to_id(object).is_some() {
                return Err(TrackerError {
                    verdict: Verdict::Gone,
                    retry_after: None,
                    detail: "the issue moved to another GitLab project".to_owned(),
                    remaining: None,
                    status: Some(answer.status()),
                    unstamped: false,
                });
            }
            let fallback = built_issue_url(&self.web_base, destination, iid);
            issue_fields(
                object,
                destination,
                fallback,
                &self.web_base,
                &self.row.declined_label,
            )
            .ok_or_else(|| TrackerError {
                verdict: Verdict::Other,
                retry_after: None,
                detail: "GitLab issue answer carries no usable iid".to_owned(),
                remaining: None,
                status: Some(answer.status()),
                unstamped: false,
            })
        })
    }
}

impl GitLabTracker {
    /// Reads one issue through the single-issue endpoint, applying the 404 rule.
    async fn read_one(&self, issue: &IssueRef) -> Result<IssueOutcome, TrackerError> {
        let Ok(iid) = issue.issue_id.parse::<i32>() else {
            return Ok(unchanged(issue));
        };
        let answer = self
            .api
            .get_issue(&issue.destination, iid)
            .await
            .map_err(unreachable)?;
        if answer.cross_origin_redirect() {
            return Err(cross_origin_redirect(&answer));
        }
        let verdict = answer.classify(Success::Fetched);
        match verdict {
            Verdict::Accepted => {
                let Some(object) = answer.json_object() else {
                    return Ok(unchanged(issue));
                };
                Ok(outcome_of(
                    issue,
                    object,
                    &self.web_base,
                    &self.row.declined_label,
                ))
            }
            Verdict::NotFound => {
                let destination_readable =
                    self.destination_readable(&issue.destination, false).await?;
                Ok(IssueOutcome::NotFound {
                    destination_readable,
                })
            }
            _ => Err(failure(&answer, Success::Fetched)),
        }
    }

    /// Reads a batch of issues in one Destination with the list endpoint.
    async fn read_batch(
        &self,
        destination: &str,
        issues: &[&IssueRef],
        iids: &[i32],
        budget: Option<&StateReadBudget<'_>>,
    ) -> Result<Vec<IssueOutcome>, TrackerError> {
        let asked: BTreeSet<i32> = iids.iter().copied().collect();
        let query: Vec<i32> = asked.iter().copied().collect();
        let answer = self
            .api
            .list_issues(destination, &query)
            .await
            .map_err(unreachable)?;
        if answer.cross_origin_redirect() {
            return Err(cross_origin_redirect(&answer));
        }
        let verdict = answer.classify(Success::Fetched);
        match verdict {
            Verdict::Accepted => {
                let Some(items) = answer.json_array() else {
                    return Ok(issues.iter().map(|issue| unchanged(issue)).collect());
                };
                let mut trusted = items.len() <= asked.len();
                let mut found: BTreeMap<i32, &Value> = BTreeMap::new();
                for item in items {
                    match issue_iid(item) {
                        Some(iid) if asked.contains(&iid) => {
                            found.insert(iid, item);
                        }
                        _ => trusted = false,
                    }
                }
                let mut outcomes: BTreeMap<usize, IssueOutcome> = issues
                    .iter()
                    .enumerate()
                    .map(|(index, issue)| (index, unchanged(issue)))
                    .collect();
                let mut missing: Vec<(usize, &IssueRef, i32)> = Vec::new();
                for (index, (issue, iid)) in issues.iter().zip(iids).enumerate() {
                    if let Some(object) = found.get(iid) {
                        outcomes.insert(
                            index,
                            outcome_of(issue, object, &self.web_base, &self.row.declined_label),
                        );
                    } else if trusted {
                        missing.push((index, issue, *iid));
                    }
                }
                self.read_missing_issues(destination, missing, &mut outcomes, budget)
                    .await?;
                Ok(outcomes.into_values().collect())
            }
            Verdict::NotFound => {
                let mut outcomes: BTreeMap<usize, IssueOutcome> = BTreeMap::new();
                let missing: Vec<(usize, &IssueRef, i32)> = issues
                    .iter()
                    .zip(iids)
                    .enumerate()
                    .map(|(index, (issue, iid))| (index, *issue, *iid))
                    .collect();
                self.read_missing_issues(destination, missing, &mut outcomes, budget)
                    .await?;
                Ok(outcomes.into_values().collect())
            }
            _ => {
                let error = failure(&answer, Success::Fetched);
                if token_wide(&error) {
                    Err(error)
                } else {
                    Ok(issues
                        .iter()
                        .map(|_| IssueOutcome::Failed(error.clone()))
                        .collect())
                }
            }
        }
    }

    /// Proves each missing issue through the single-issue endpoint.
    async fn read_missing_issues(
        &self,
        destination: &str,
        missing: Vec<(usize, &IssueRef, i32)>,
        outcomes: &mut BTreeMap<usize, IssueOutcome>,
        budget: Option<&StateReadBudget<'_>>,
    ) -> Result<(), TrackerError> {
        let mut probe: Option<Result<bool, TrackerError>> = None;
        let mut missing = missing.into_iter();
        let mut worked = false;
        while let Some((index, issue, iid)) = missing.next() {
            if worked && budget_spent(budget) {
                outcomes.insert(index, IssueOutcome::Unavailable);
                continue;
            }
            worked = true;
            let answer = self
                .api
                .get_issue(destination, iid)
                .await
                .map_err(unreachable)?;
            if answer.cross_origin_redirect() {
                return Err(cross_origin_redirect(&answer));
            }
            match answer.classify(Success::Fetched) {
                Verdict::Accepted => {
                    let outcome = answer.json_object().map_or_else(
                        || unchanged(issue),
                        |object| {
                            outcome_of(issue, object, &self.web_base, &self.row.declined_label)
                        },
                    );
                    outcomes.insert(index, outcome);
                }
                Verdict::NotFound => {
                    let readable = if let Some(cached) = &probe {
                        cached.clone()
                    } else {
                        let attempt = match self.destination_readable(destination, true).await {
                            Ok(readable) => Ok(readable),
                            Err(error) if token_wide(&error) => return Err(error),
                            Err(error) => Err(error),
                        };
                        probe = Some(attempt.clone());
                        attempt
                    };
                    match readable {
                        Ok(true) => {
                            outcomes.insert(
                                index,
                                IssueOutcome::NotFound {
                                    destination_readable: true,
                                },
                            );
                        }
                        Ok(false) => {
                            outcomes.insert(
                                index,
                                IssueOutcome::NotFound {
                                    destination_readable: false,
                                },
                            );
                            for (rest_index, _, _) in missing.by_ref() {
                                outcomes.insert(
                                    rest_index,
                                    IssueOutcome::NotFound {
                                        destination_readable: false,
                                    },
                                );
                            }
                            break;
                        }
                        Err(error) => {
                            outcomes.insert(index, IssueOutcome::Failed(error));
                        }
                    }
                }
                _ => {
                    let error = failure(&answer, Success::Fetched);
                    if token_wide(&error) {
                        return Err(error);
                    }
                    outcomes.insert(index, IssueOutcome::Failed(error));
                }
            }
        }
        Ok(())
    }

    /// Whether the token can read issues in `destination`.
    async fn destination_readable(
        &self,
        destination: &str,
        require_identity: bool,
    ) -> Result<bool, TrackerError> {
        let answer = self
            .api
            .get_project(destination)
            .await
            .map_err(unreachable)?;
        match answer.classify(Success::Fetched) {
            Verdict::Accepted => match answer.json_object() {
                None => Ok(false),
                Some(object) => {
                    if require_identity
                        && !answer.redirected()
                        && !project_identity_matches(object, destination)
                    {
                        return Err(TrackerError {
                            verdict: Verdict::Other,
                            retry_after: None,
                            detail: format!(
                                "GitLab project answer does not identify {destination}"
                            ),
                            remaining: None,
                            status: Some(answer.status()),
                            unstamped: false,
                        });
                    }
                    Ok(project_issues_readable(object))
                }
            },
            Verdict::Unauthorized | Verdict::RepoDenied | Verdict::NotFound => Ok(false),
            _ => Err(TrackerError {
                unstamped: true,
                ..failure(&answer, Success::Fetched)
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{GitLabTracker, IssueOutcome};
    use crate::settings::Secret;
    use crate::trackers::http::Http;
    use crate::trackers::{CloseReason, FoundIssue, IssueRef};
    use flakeradar_core::tracker::{IssueState, TrackerKind};
    use flakeradar_db::trackers::TrackerRow;

    #[tokio::test]
    async fn read_one_keeps_a_stored_id_that_is_not_an_iid_without_a_request() {
        let row = TrackerRow {
            id: 7,
            name: "GitLab".to_owned(),
            kind: TrackerKind::GitLab,
            address: "not a URL".to_owned(),
            issue_label: "flakeradar".to_owned(),
            declined_label: "wontfix".to_owned(),
            default_destination: None,
            enabled: true,
            is_default: false,
            last_success_at: None,
            last_error_at: None,
            last_error: None,
        };
        let tracker = GitLabTracker::new(
            row,
            Secret::new("glpat_secret_token_value"),
            Http::new().expect("the HTTP client builds"),
        )
        .expect("the GitLab Tracker builds");
        let issue = IssueRef {
            tracker_id: 7,
            destination: "acme/app".to_owned(),
            issue_id: "not-a-number".to_owned(),
            key: "#12".to_owned(),
            url: "https://kept.example/issue/12".to_owned(),
        };
        let outcome = tracker.read_one(&issue).await.expect("reads");
        assert_eq!(
            outcome,
            IssueOutcome::Unchanged(FoundIssue {
                issue_id: "not-a-number".to_owned(),
                key: "#12".to_owned(),
                url: "https://kept.example/issue/12".to_owned(),
                destination: "acme/app".to_owned(),
                state: IssueState::Open,
                close_reason: CloseReason::NoReason,
            })
        );
    }
}
