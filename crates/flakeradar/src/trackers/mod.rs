//! The Tracker interface, shared text, HTTP policy and credentials.

// Rust guideline compliant 2026-07-21

pub mod bodies;
pub mod credential;
pub mod filing;
pub mod forgejo;
pub mod github;
pub mod gitlab;
pub mod hook;
pub mod http;
pub mod links;
pub mod notes;
pub mod plugin;
pub mod policy;
pub mod registry;
pub mod sync;
pub mod text;

pub use bodies::{
    BODY_EXECUTIONS, BODY_RUNNERS, SAMPLE_FAILURE_MAX, TestIssueContext, fixed_comment,
    job_issue_body, run_hint, test_issue_body,
};
pub use filing::REOPEN_COMMENT;
pub use forgejo::ForgejoTracker;
pub use github::{API_BASE, API_VERSION, Answer, Api, GithubTracker, Success, TransportError};
pub use notes::note_fixed_for_clients;
pub use policy::{Action, BatchReport, BatchStop, Operation, RemovalReport, Verdict, action};
pub use sync::{CLOSE_COMMENT, sync_closed_issues_for_clients, sync_closed_issues_with_monotonic};

use std::time::Duration;

use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::clock::MonotonicClock;
use flakeradar_db::tracker_write_keys::IdempotencyKey;

use crate::BoxFuture;

/// The filing and sync configuration every Tracker shares.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackerSettings {
    /// The Flakiness score a Test must reach before FlakeRadar files an issue.
    pub issue_min_score: f64,
    /// The Proven flake count a Test must reach before an issue is filed. `0` skips the gate.
    pub issue_min_proven_flakes: i64,
    /// The recent failure count a Test must reach before an issue is filed. `0` skips it.
    pub issue_min_failures: i64,
    /// How many linked Tests, and separately Jobs, one maintenance sync checks.
    pub sync_batch: i64,
    /// The Clean streak at which FlakeRadar comments once that a fix appears to hold.
    pub fixed_streak: i64,
    /// Whether to also close the issue whose fix appears to hold.
    pub close_fixed: bool,
    /// How many days a closed issue stays eligible to be reopened.
    pub reopen_days: i64,
    /// The wall-clock budget of one sync slice for one Tracker, in seconds.
    pub sync_budget_seconds: f64,
}

/// The size limits one Tracker advertises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackerLimits {
    /// Largest issue title the Tracker accepts, in characters.
    pub title_max_chars: usize,
    /// Largest issue body the Tracker accepts, in characters.
    pub body_max_chars: usize,
    /// How many issue states one `read_states` call may carry.
    pub state_batch: usize,
}

/// One issue's stable identity within its Tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRef {
    /// The Tracker's id.
    pub tracker_id: i32,
    /// The Destination the issue lives in.
    pub destination: String,
    /// The stable issue id.
    pub issue_id: String,
    /// The display key.
    pub key: String,
    /// The issue URL.
    pub url: String,
}

/// The fields needed to create one issue.
#[derive(Debug, Clone, Copy)]
pub struct CreateIssue<'a> {
    /// The Destination the issue goes to.
    pub destination: &'a str,
    /// The title.
    pub title: &'a str,
    /// The Markdown body, already shortened and escaped.
    pub body: &'a str,
    /// The issue label.
    pub label: &'a str,
}

/// The identity of a newly created issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedIssue {
    /// The stable issue id.
    pub issue_id: String,
    /// The display key.
    pub key: String,
    /// The issue URL.
    pub url: String,
}

/// One issue as an adapter found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundIssue {
    /// The stable issue id.
    pub issue_id: String,
    /// The display key.
    pub key: String,
    /// The issue URL.
    pub url: String,
    /// The Destination where the issue was found.
    pub destination: String,
    /// The link state.
    pub state: IssueState,
    /// Why a closed issue was closed.
    pub close_reason: CloseReason,
}

/// Why an issue is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// Closed as completed.
    Completed,
    /// Closed as declined, accepted as a known flake.
    Declined,
    /// Closed without a reason.
    NoReason,
}

/// What one state read said about one issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueOutcome {
    /// The issue is open.
    Open(FoundIssue),
    /// The issue is closed.
    Closed {
        /// The issue the adapter found.
        issue: FoundIssue,
        /// Why it closed.
        reason: CloseReason,
    },
    /// The issue moved to `to`; `readable` is present when the new place answered.
    Moved {
        /// The new Destination.
        to: String,
        /// The issue in its new place, when readable.
        readable: Option<FoundIssue>,
    },
    /// The issue is gone; whether its Destination can still be read.
    NotFound {
        /// Whether the token can still read issues in the Destination.
        destination_readable: bool,
    },
    /// A 2xx answer whose state is not usable; keep the link and stamp the check.
    Unchanged(FoundIssue),
    /// The read did not reach this issue; keep the link due without a stamp.
    Unavailable,
    /// One Destination's read failed for this issue; keep the link and judge the error.
    Failed(TrackerError),
}

/// How one Tracker wants the sync to group its issue-state reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateReadPlan {
    /// The largest number of issues one read call carries.
    pub batch_limit: usize,
    /// Whether each read call carries issues from one Destination only.
    pub one_destination: bool,
}

/// The slice budget one issue-state read shares with its sync.
#[derive(Debug)]
pub struct StateReadBudget<'a> {
    monotonic: &'a dyn MonotonicClock,
    started: f64,
    seconds: f64,
}

impl<'a> StateReadBudget<'a> {
    /// A budget that started at `started` and lasts `seconds`.
    #[must_use]
    pub(crate) fn new(monotonic: &'a dyn MonotonicClock, started: f64, seconds: f64) -> Self {
        Self {
            monotonic,
            started,
            seconds,
        }
    }

    /// Whether the slice has spent its budget.
    #[must_use]
    pub(crate) fn spent(&self) -> bool {
        self.monotonic.now() - self.started >= self.seconds
    }
}

/// A normalized failure from one Tracker call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerError {
    /// How the shared policy should judge the failure.
    pub verdict: Verdict,
    /// How long the Tracker asked us to wait, when it said.
    pub retry_after: Option<Duration>,
    /// Scrubbed text safe for answers and logs.
    pub detail: String,
    /// The remaining rate-limit text, for a rate-limit log line.
    pub remaining: Option<String>,
    /// The HTTP status, when an HTTP answer existed.
    pub status: Option<u16>,
    /// Whether the sync must leave the row unstamped so it rotates first.
    pub unstamped: bool,
}

impl TrackerError {
    /// Whether a pending plugin write key stays for the next try.
    ///
    /// A lost answer, throttling, a server error and a credential refusal keep
    /// the key because the plugin may have accepted the request first. Other
    /// 4xx refusals clear it because the plugin rejected the request.
    pub(crate) fn keeps_idempotency_key(&self) -> bool {
        if matches!(self.verdict, Verdict::Unreachable | Verdict::RateLimited) {
            return true;
        }
        match self.status {
            Some(status) if (400..500).contains(&status) => {
                matches!(status, 401 | 403 | 409 | 429)
            }
            _ => true,
        }
    }
}

/// Clears one pending write key after a permanent refusal.
pub(crate) async fn clear_refused_key(
    db: &impl sea_orm::ConnectionTrait,
    target: flakeradar_db::issue_links::IssueTarget,
    operation: flakeradar_db::tracker_write_keys::Operation,
    key: &IdempotencyKey,
    error: &TrackerError,
) {
    if error.keeps_idempotency_key() {
        return;
    }
    if let Err(clear_error) =
        flakeradar_db::tracker_write_keys::clear_matching(db, target, operation, key).await
    {
        tracing::warn!(
            name: "tracker.write_key.clear_failed",
            error = %clear_error,
            "Tracker write key could not be cleared after a permanent refusal"
        );
    }
}

/// One configured Tracker adapter.
pub trait Tracker: Send + Sync {
    /// The Tracker's display name.
    fn name(&self) -> &str;
    /// The Tracker's kind.
    fn kind(&self) -> TrackerKind;
    /// The Tracker's limits.
    fn limits(&self) -> TrackerLimits;
    /// Tests credentials and returns a short success sentence.
    fn check_connection(&self) -> BoxFuture<'_, Result<String, TrackerError>>;
    /// Whether the Tracker requires a persisted idempotency key for writes.
    fn requires_idempotency_key(&self) -> bool {
        false
    }
    /// Creates one issue.
    fn create_issue<'a>(
        &'a self,
        req: CreateIssue<'a>,
    ) -> BoxFuture<'a, Result<CreatedIssue, TrackerError>>;
    /// Creates one issue with `key` when the Tracker supports idempotency.
    fn create_issue_with_key<'a>(
        &'a self,
        req: CreateIssue<'a>,
        _key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<CreatedIssue, TrackerError>> {
        self.create_issue(req)
    }
    /// Comments on one issue.
    fn comment<'a>(
        &'a self,
        issue: &'a IssueRef,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), TrackerError>>;
    /// Comments on one issue with `key` when the Tracker supports idempotency.
    fn comment_with_key<'a>(
        &'a self,
        issue: &'a IssueRef,
        body: &'a str,
        _key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<(), TrackerError>> {
        self.comment(issue, body)
    }
    /// Closes one issue with `reason`.
    fn close<'a>(
        &'a self,
        issue: &'a IssueRef,
        reason: CloseReason,
    ) -> BoxFuture<'a, Result<(), TrackerError>>;
    /// Reopens one issue.
    fn reopen<'a>(&'a self, issue: &'a IssueRef) -> BoxFuture<'a, Result<(), TrackerError>>;
    /// How the sync groups its due rows into state reads.
    fn state_read_plan(&self) -> BoxFuture<'_, Result<StateReadPlan, TrackerError>> {
        let batch_limit = self.limits().state_batch.max(1);
        Box::pin(async move {
            Ok(StateReadPlan {
                batch_limit,
                one_destination: false,
            })
        })
    }
    /// Reads the state of many issues in one call.
    fn read_states<'a>(
        &'a self,
        issues: &'a [IssueRef],
    ) -> BoxFuture<'a, Result<Vec<IssueOutcome>, TrackerError>>;
    /// Reads the state of many issues, leaving rows unreached when `budget` is spent.
    fn read_states_within<'a>(
        &'a self,
        issues: &'a [IssueRef],
        budget: Option<&'a StateReadBudget<'a>>,
    ) -> BoxFuture<'a, Result<Vec<IssueOutcome>, TrackerError>> {
        let _ = budget;
        self.read_states(issues)
    }
    /// Finds one issue in `destination` by its key or its URL.
    fn find_issue<'a>(
        &'a self,
        destination: &'a str,
        key: Option<&'a str>,
        url: Option<&'a str>,
    ) -> BoxFuture<'a, Result<FoundIssue, TrackerError>>;
}
