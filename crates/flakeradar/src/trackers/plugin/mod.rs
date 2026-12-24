//! The HTTP plugin Tracker kind and its versioned contract.
//!
//! The contract is `/v1` JSON over HTTP with RFC 9457 errors. [`PluginApi`]
//! carries the requests, [`check_plugin`] runs the contract check, and
//! [`PluginTracker`] maps the results to the shared interface.

// Rust guideline compliant 2026-07-21

mod client;

use std::fmt;
use std::sync::Arc;

use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::tracker_write_keys::IdempotencyKey;
use flakeradar_db::trackers::TrackerRow;
use tokio::sync::OnceCell;

use crate::BoxFuture;
use crate::settings::Secret;
use crate::trackers::http::Http;
use crate::trackers::text::fit_body;
use crate::trackers::{
    CloseReason, CreateIssue, CreatedIssue, FoundIssue, IssueOutcome, IssueRef, StateReadPlan,
    Tracker, TrackerError, TrackerLimits, Verdict,
};

pub use client::{
    CONTRACT_MAX_BODY_CHARS, CONTRACT_MAX_STATE_BATCH, CONTRACT_MAX_TITLE_CHARS, CONTRACT_VERSION,
    CheckReport, PluginApi, PluginCloseReason, PluginDescription, PluginIssue, PluginState,
    PluginStateOutcome, PluginStateResult, StateQuery, check_plugin, valid_destination,
    validate_plugin_url,
};

/// The Tracker adapter over one HTTP plugin.
#[derive(Clone)]
pub struct PluginTracker {
    row: TrackerRow,
    api: PluginApi,
    description: Arc<OnceCell<PluginDescription>>,
}

impl fmt::Debug for PluginTracker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PluginTracker")
            .field("tracker", &self.row.id)
            .field("api", &self.api)
            .finish_non_exhaustive()
    }
}

impl PluginTracker {
    /// Builds a plugin Tracker from its row, shared Bearer token and HTTP client.
    #[must_use]
    pub fn new(row: TrackerRow, token: Secret, http: Http) -> Self {
        let api = PluginApi::new(&row.address, token, http);
        Self {
            row,
            api,
            description: Arc::new(OnceCell::new()),
        }
    }

    /// Reads the plugin's description once and caches it.
    async fn describe(&self) -> Result<&PluginDescription, TrackerError> {
        self.description
            .get_or_try_init(|| async { self.api.describe().await.map_err(whole_request) })
            .await
    }

    /// Reads the description for one keyed write; a failure never looks like
    /// a refusal of the keyed request, so the key stays.
    async fn describe_for_write(&self) -> Result<&PluginDescription, TrackerError> {
        self.describe().await.map_err(|error| TrackerError {
            status: None,
            ..error
        })
    }

    /// Creates one issue with the plugin's title and body limits and `key`.
    async fn send_create(
        &self,
        req: CreateIssue<'_>,
        key: &IdempotencyKey,
    ) -> Result<CreatedIssue, TrackerError> {
        let description = self.describe_for_write().await?;
        let title: String = req.title.chars().take(CONTRACT_MAX_TITLE_CHARS).collect();
        let body = fit_body(req.body, description.max_body_chars);
        let issue = self
            .api
            .create_issue(req.destination, &title, &body, req.label, key)
            .await?;
        Ok(CreatedIssue {
            issue_id: issue.id,
            key: issue.key,
            url: issue.url,
        })
    }

    /// Comments on one issue with the plugin's body limit and `key`.
    async fn send_comment(
        &self,
        issue: &IssueRef,
        body: &str,
        key: &IdempotencyKey,
    ) -> Result<(), TrackerError> {
        let description = self.describe_for_write().await?;
        let body = fit_body(body, description.max_body_chars);
        self.api
            .comment(&issue.destination, &issue.issue_id, &body, key)
            .await
    }
}

/// Takes "the issue is gone" out of the error of a request that names no issue.
///
/// A 404 or 410 for Describe or for a whole state read says that the endpoint
/// is missing or misrouted. Read as `NotFound`, it would make the sync drop
/// every link it asked about, and the next failure would file a second issue.
/// Only a `not_found` result for an item says that an issue is gone.
fn whole_request(error: TrackerError) -> TrackerError {
    match error.verdict {
        Verdict::NotFound | Verdict::Gone => TrackerError {
            verdict: Verdict::Other,
            ..error
        },
        _ => error,
    }
}

/// Maps one plugin issue to the shared found issue for `destination`.
fn found_issue(issue: PluginIssue, destination: &str) -> FoundIssue {
    let PluginIssue {
        id,
        key,
        url,
        close_reason,
        ..
    } = issue;
    let (state, close_reason) = match close_reason {
        PluginCloseReason::Declined => (IssueState::Declined, CloseReason::Declined),
        PluginCloseReason::Completed => (IssueState::Open, CloseReason::Completed),
        PluginCloseReason::None => (IssueState::Open, CloseReason::NoReason),
    };
    FoundIssue {
        issue_id: id,
        key,
        url,
        destination: destination.to_owned(),
        state,
        close_reason,
    }
}

/// Maps one found plugin issue to the shared state outcome.
fn outcome_of(issue: PluginIssue, destination: &str) -> IssueOutcome {
    let state = issue.state;
    let reason = match issue.close_reason {
        PluginCloseReason::Completed => CloseReason::Completed,
        PluginCloseReason::Declined => CloseReason::Declined,
        PluginCloseReason::None => CloseReason::NoReason,
    };
    let found = found_issue(issue, destination);
    match state {
        PluginState::Open => IssueOutcome::Open(found),
        PluginState::Closed => IssueOutcome::Closed {
            issue: found,
            reason,
        },
    }
}

impl Tracker for PluginTracker {
    fn name(&self) -> &str {
        &self.row.name
    }

    fn kind(&self) -> TrackerKind {
        TrackerKind::Plugin
    }

    fn limits(&self) -> TrackerLimits {
        TrackerLimits {
            title_max_chars: CONTRACT_MAX_TITLE_CHARS,
            body_max_chars: CONTRACT_MAX_BODY_CHARS,
            state_batch: CONTRACT_MAX_STATE_BATCH,
        }
    }

    fn requires_idempotency_key(&self) -> bool {
        true
    }

    fn state_read_plan(&self) -> BoxFuture<'_, Result<StateReadPlan, TrackerError>> {
        Box::pin(async move {
            let description = self.describe().await?;
            Ok(StateReadPlan {
                batch_limit: description.max_state_batch.max(1),
                one_destination: false,
            })
        })
    }

    fn check_connection(&self) -> BoxFuture<'_, Result<String, TrackerError>> {
        Box::pin(async move {
            let description = self.describe().await?;
            self.api.check_unauthorized().await?;
            Ok(format!(
                "Connected to {} (contract {})",
                description.name, description.contract_version
            ))
        })
    }

    fn create_issue<'a>(
        &'a self,
        req: CreateIssue<'a>,
    ) -> BoxFuture<'a, Result<CreatedIssue, TrackerError>> {
        Box::pin(async move {
            let key = IdempotencyKey::generate();
            self.send_create(req, &key).await
        })
    }

    fn create_issue_with_key<'a>(
        &'a self,
        req: CreateIssue<'a>,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<CreatedIssue, TrackerError>> {
        Box::pin(async move { self.send_create(req, key).await })
    }

    fn comment<'a>(
        &'a self,
        issue: &'a IssueRef,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), TrackerError>> {
        Box::pin(async move {
            let key = IdempotencyKey::generate();
            self.send_comment(issue, body, &key).await
        })
    }

    fn comment_with_key<'a>(
        &'a self,
        issue: &'a IssueRef,
        body: &'a str,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<(), TrackerError>> {
        Box::pin(async move { self.send_comment(issue, body, key).await })
    }

    fn close<'a>(
        &'a self,
        issue: &'a IssueRef,
        reason: CloseReason,
    ) -> BoxFuture<'a, Result<(), TrackerError>> {
        Box::pin(async move {
            self.api
                .close(&issue.destination, &issue.issue_id, reason)
                .await
        })
    }

    fn reopen<'a>(&'a self, issue: &'a IssueRef) -> BoxFuture<'a, Result<(), TrackerError>> {
        Box::pin(async move { self.api.reopen(&issue.destination, &issue.issue_id).await })
    }

    fn read_states<'a>(
        &'a self,
        issues: &'a [IssueRef],
    ) -> BoxFuture<'a, Result<Vec<IssueOutcome>, TrackerError>> {
        Box::pin(async move {
            if issues.is_empty() {
                return Ok(Vec::new());
            }
            let description = self.describe().await?;
            let mut outcomes = Vec::with_capacity(issues.len());
            for chunk in issues.chunks(description.max_state_batch) {
                let queries: Vec<StateQuery> = chunk
                    .iter()
                    .map(|issue| StateQuery {
                        destination: issue.destination.clone(),
                        id: issue.issue_id.clone(),
                    })
                    .collect();
                let results = self
                    .api
                    .read_states(&queries)
                    .await
                    .map_err(whole_request)?;
                for result in results {
                    let PluginStateResult {
                        destination,
                        outcome,
                        ..
                    } = result;
                    let outcome = match outcome {
                        PluginStateOutcome::Found(issue) => outcome_of(issue, &destination),
                        PluginStateOutcome::NotFound => IssueOutcome::NotFound {
                            destination_readable: true,
                        },
                        PluginStateOutcome::Moved { moved_to, issue } => IssueOutcome::Moved {
                            readable: issue.map(|found| found_issue(found, &moved_to)),
                            to: moved_to,
                        },
                    };
                    outcomes.push(outcome);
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
            let requested_key = if url.is_some() { None } else { key };
            let issue = self.api.find_issue(destination, requested_key, url).await?;
            Ok(found_issue(issue, destination))
        })
    }
}
