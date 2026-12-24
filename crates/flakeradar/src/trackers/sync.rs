//! The shared issue-state sync and the post-delete close.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use flakeradar_core::model::EntityKind;
use flakeradar_db::trackers::{mark_tracker_error, mark_tracker_success};
use flakeradar_db::{
    clock::SharedClock, clock::SharedMonotonic, clock::SystemMonotonic, issue_links,
};
use futures_util::StreamExt as _;
use sea_orm::DatabaseConnection;
use tokio_util::sync::CancellationToken;

use crate::trackers::policy::{
    Action, BatchReport, BatchStop, Operation, RemovalReport, Verdict, action, batch_stop,
};
use crate::trackers::registry::LoadedTracker;
use crate::trackers::{
    CloseReason, IssueOutcome, IssueRef, StateReadBudget, Tracker, TrackerError,
};
use crate::worker::until_stopped;

/// The comment every issue an admin delete stranded receives.
pub const CLOSE_COMMENT: &str = "FlakeRadar deleted the tracked flaky test or CI job this issue \
was filed for via the admin delete API, so the permalinks in this issue no longer resolve. \
Closing it automatically; if the test or job is uploaded again, FlakeRadar files a fresh issue.";

/// One Tracker's part of a sync pass: a snapshot of its rotation rows and
/// where the pass has reached.
struct TrackerPass {
    loaded: LoadedTracker,
    rows: Vec<(EntityKind, issue_links::LinkedIssue)>,
    report: BatchReport,
    accepted: bool,
    last_error: Option<String>,
    unreadable_destinations: BTreeSet<String>,
    deferred_rows: BTreeSet<(EntityKind, i32)>,
    sent_batches: BTreeSet<Vec<(EntityKind, i32)>>,
    done: bool,
}

/// One issue-state sync pass, in wall-clock slices.
///
/// A pass snapshots at most `SYNC_BATCH` rows of each kind for each ready
/// Tracker. Each [`SyncPass::slice`] works every Tracker for the configured
/// wall-clock budget and leaves the rest for the next slice, so a long pass
/// yields to queued filing between slices while still checking every due row of
/// the pass.
pub(crate) struct SyncPass {
    trackers: Vec<TrackerPass>,
    logged: bool,
}

impl SyncPass {
    /// Snapshots the due rows of every ready, enabled Tracker.
    pub(crate) async fn start(
        db: &DatabaseConnection,
        settings: &crate::settings::Settings,
        trackers: &[LoadedTracker],
    ) -> Self {
        let batch = settings.filing().sync_batch;
        let mut states = Vec::new();
        for loaded in trackers
            .iter()
            .filter(|loaded| loaded.ready().is_some() && loaded.tracker.enabled)
            .cloned()
        {
            let mut rows = Vec::new();
            let mut failed = false;
            for target in EntityKind::ALL {
                match issue_links::linked_for_check(db, target, loaded.tracker.id, batch).await {
                    Ok(linked) => rows.extend(linked.into_iter().map(|row| (target, row))),
                    Err(error) => {
                        tracing::warn!(
                            name: "tracker.sync.rotation_unreadable",
                            tracker = loaded.tracker.id,
                            error = %error,
                            "Tracker issue-state sync could not read its rotation list",
                        );
                        failed = true;
                        break;
                    }
                }
            }
            let done = failed || rows.is_empty();
            states.push(TrackerPass {
                loaded,
                rows,
                report: BatchReport::default(),
                accepted: false,
                last_error: None,
                unreadable_destinations: BTreeSet::new(),
                deferred_rows: BTreeSet::new(),
                sent_batches: BTreeSet::new(),
                done,
            });
        }
        Self {
            trackers: states,
            logged: false,
        }
    }

    /// Runs one wall-clock slice of every unfinished Tracker, answering whether
    /// any row of this pass is still waiting.
    pub(crate) async fn slice(
        &mut self,
        db: &DatabaseConnection,
        settings: &crate::settings::Settings,
        clock: &SharedClock,
        monotonic: &SharedMonotonic,
        stop: &CancellationToken,
    ) -> bool {
        let states = std::mem::take(&mut self.trackers);
        let results = futures_util::stream::iter(states.into_iter().map(|state| async move {
            slice_tracker(state, db, settings, clock, monotonic.as_ref(), stop).await
        }))
        .buffer_unordered(8)
        .collect::<Vec<_>>()
        .await;
        self.trackers = results;
        let pending = self.trackers.iter().any(|state| !state.done);
        if !pending && !self.logged {
            self.logged = true;
            self.report().log(Operation::Sync, None);
        }
        pending
    }

    /// The pass's combined report so far.
    pub(crate) fn report(&self) -> BatchReport {
        let mut combined = BatchReport::default();
        for state in &self.trackers {
            combined
                .skipped
                .extend(state.report.skipped.iter().cloned());
            if combined.stopped.is_none() {
                combined.stopped = state.report.stopped;
            }
        }
        combined
    }
}

/// Checks stored links of every ready Tracker and re-arms the closed ones.
///
/// Each Tracker gets its own rotation and wall-clock budget, so a slow or failing
/// Tracker never delays the others. Never raises.
pub async fn sync_closed_issues_for_clients(
    db: &DatabaseConnection,
    settings: &crate::settings::Settings,
    trackers: &[LoadedTracker],
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    let monotonic: SharedMonotonic = std::sync::Arc::new(SystemMonotonic::new());
    sync_closed_issues_with_monotonic(db, settings, trackers, clock, &monotonic, stop).await
}

/// The same pass, with the wall-clock budget read from `monotonic`.
pub async fn sync_closed_issues_with_monotonic(
    db: &DatabaseConnection,
    settings: &crate::settings::Settings,
    trackers: &[LoadedTracker],
    clock: &SharedClock,
    monotonic: &SharedMonotonic,
    stop: &CancellationToken,
) -> BatchReport {
    let mut pass = SyncPass::start(db, settings, trackers).await;
    while pass.slice(db, settings, clock, monotonic, stop).await {}
    pass.report()
}

/// Runs one Tracker in one slice, up to the configured budget.
#[expect(
    clippy::too_many_lines,
    reason = "one slice states each outcome and each verdict once"
)]
async fn slice_tracker(
    mut state: TrackerPass,
    db: &DatabaseConnection,
    settings: &crate::settings::Settings,
    clock: &SharedClock,
    monotonic: &dyn flakeradar_db::clock::MonotonicClock,
    stop: &CancellationToken,
) -> TrackerPass {
    if state.done {
        return state;
    }
    let Some(client) = state.loaded.client.clone() else {
        state.done = true;
        return state;
    };
    let budget_seconds = settings.filing().sync_budget_seconds;
    let started = monotonic.now();
    let budget = StateReadBudget::new(monotonic, started, budget_seconds);
    let now = clock.now().with_timezone(&Utc);
    let mut checked_in_slice = 0_usize;
    while !state.rows.is_empty() {
        if stop.is_cancelled() {
            tracing::info!(
                name: "tracker.sync.stopped",
                "stopping the Tracker issue-state sync: leadership ended",
            );
            state.report.stopped = Some(BatchStop::Stopped);
            state.done = true;
            break;
        }
        if checked_in_slice > 0 && budget.spent() {
            let left = state.rows.len();
            tracing::info!(
                name: "tracker.sync.budget_spent",
                tracker = state.loaded.tracker.id,
                checked = checked_in_slice,
                left,
                "Tracker sync slice reached its budget; the rest waits for the next slice",
            );
            break;
        }
        let Some(plan_result) = until_stopped(stop, client.state_read_plan()).await else {
            tracing::info!(
                name: "tracker.sync.stopped",
                "stopping the Tracker issue-state sync: leadership ended",
            );
            state.report.stopped = Some(BatchStop::Stopped);
            state.done = true;
            break;
        };
        let (limit, one_destination, plan_error) = match plan_result {
            Ok(plan) => (plan.batch_limit.max(1), plan.one_destination, None),
            Err(error) => (client.limits().state_batch.max(1), false, Some(error)),
        };
        let batch: Vec<(EntityKind, issue_links::LinkedIssue)> = if one_destination {
            take_destination_batch(&mut state.rows, limit)
        } else {
            let count = limit.min(state.rows.len());
            state.rows.drain(..count).collect()
        };
        checked_in_slice += batch.len();
        let mut pending: Vec<(EntityKind, issue_links::LinkedIssue, IssueRef)> =
            Vec::with_capacity(batch.len());
        for (target, row) in batch {
            if state.unreadable_destinations.contains(&row.destination) {
                state.last_error =
                    Some("the issue is gone but its Destination cannot be read".to_owned());
                record_check(
                    db,
                    target,
                    &row,
                    issue_links::Check::Kept {
                        key: row.key.clone(),
                        url: row.url.clone(),
                    },
                    now,
                )
                .await;
                continue;
            }
            if state.report.skipped.contains(&row.destination) {
                record_check(
                    db,
                    target,
                    &row,
                    issue_links::Check::Kept {
                        key: row.key.clone(),
                        url: row.url.clone(),
                    },
                    now,
                )
                .await;
                continue;
            }
            let issue = IssueRef {
                tracker_id: row.tracker_id,
                destination: row.destination.clone(),
                issue_id: row.issue_id.clone(),
                key: row.key.clone(),
                url: row.url.clone(),
            };
            pending.push((target, row, issue));
        }
        if pending.is_empty() {
            continue;
        }
        let signature: Vec<(EntityKind, i32)> = pending
            .iter()
            .map(|(target, row, _)| (*target, row.entity_id))
            .collect();
        if state.sent_batches.contains(&signature) {
            state.rows.clear();
            state.done = true;
            break;
        }
        state.sent_batches.insert(signature);
        let result = if let Some(error) = plan_error {
            Err(error)
        } else {
            let issues: Vec<IssueRef> = pending.iter().map(|(_, _, issue)| issue.clone()).collect();
            let Some(result) =
                until_stopped(stop, client.read_states_within(&issues, Some(&budget))).await
            else {
                tracing::info!(
                    name: "tracker.sync.stopped",
                    "stopping the Tracker issue-state sync: leadership ended",
                );
                state.report.stopped = Some(BatchStop::Stopped);
                state.done = true;
                break;
            };
            result
        };
        match result {
            Ok(outcomes) if outcomes.len() == pending.len() || pending.len() == 1 => {
                let single = pending.len() == 1;
                if single {
                    if outcomes.first().is_some_and(is_accepted_outcome) {
                        state.accepted = true;
                    }
                } else if outcomes.iter().any(is_accepted_outcome) {
                    state.accepted = true;
                }
                let answers: Vec<Option<IssueOutcome>> = if single {
                    vec![outcomes.into_iter().next()]
                } else {
                    outcomes.into_iter().map(Some).collect()
                };
                let mut retry: Vec<(EntityKind, issue_links::LinkedIssue)> = Vec::new();
                for ((target, row, _), answer) in pending.into_iter().zip(answers) {
                    let Some(outcome) = answer else {
                        record_check(
                            db,
                            target,
                            &row,
                            issue_links::Check::Kept {
                                key: row.key.clone(),
                                url: row.url.clone(),
                            },
                            now,
                        )
                        .await;
                        continue;
                    };
                    let mut rearm_issue_id: Option<String> = None;
                    let checked = match outcome {
                        IssueOutcome::Open(found) => issue_links::Check::Open {
                            key: found.key,
                            url: found.url,
                        },
                        IssueOutcome::Closed {
                            issue: found,
                            reason,
                        } => match reason {
                            CloseReason::Declined => {
                                tracing::info!(
                                    name: "tracker.sync.issue_declined",
                                    repo = %row.destination,
                                    number = %row.key,
                                    target = target.as_str(),
                                    entity_id = row.entity_id,
                                    "issue closed as not planned; keeping the link"
                                );
                                issue_links::Check::Declined {
                                    key: found.key,
                                    url: found.url,
                                }
                            }
                            other => {
                                tracing::info!(
                                    name: "tracker.sync.issue_closed",
                                    repo = %row.destination,
                                    number = %row.key,
                                    target = target.as_str(),
                                    entity_id = row.entity_id,
                                    reason = ?other,
                                    "issue closed; re-arming the link"
                                );
                                issue_links::Check::Rearmed
                            }
                        },
                        IssueOutcome::Moved {
                            readable: Some(found),
                            ..
                        } => {
                            if found.close_reason == CloseReason::Completed {
                                rearm_issue_id = Some(found.issue_id.clone());
                            }
                            issue_links::Check::Moved {
                                destination: found.destination,
                                issue_id: found.issue_id,
                                key: found.key,
                                url: found.url,
                                state: found.state,
                            }
                        }
                        IssueOutcome::Moved { readable: None, .. } => {
                            tracing::info!(
                                name: "tracker.sync.issue_moved_unreadable",
                                repo = %row.destination,
                                number = %row.key,
                                target = target.as_str(),
                                entity_id = row.entity_id,
                                "issue moved where the token cannot read it; keeping the link moved"
                            );
                            issue_links::Check::MovedUnreadable
                        }
                        IssueOutcome::NotFound {
                            destination_readable,
                        } => {
                            if destination_readable {
                                tracing::info!(
                                    name: "tracker.sync.issue_gone",
                                    repo = %row.destination,
                                    number = %row.key,
                                    target = target.as_str(),
                                    entity_id = row.entity_id,
                                    "issue gone; re-arming the link"
                                );
                                issue_links::Check::Gone
                            } else {
                                state
                                    .unreadable_destinations
                                    .insert(row.destination.clone());
                                state.last_error = Some(
                                    "the issue is gone but its Destination cannot be read"
                                        .to_owned(),
                                );
                                tracing::warn!(
                                    name: "tracker.sync.destination_unreadable",
                                    repo = %row.destination,
                                    target = target.as_str(),
                                    entity_id = row.entity_id,
                                    "issue gone but Destination cannot be read; keeping the link"
                                );
                                issue_links::Check::Kept {
                                    key: row.key.clone(),
                                    url: row.url.clone(),
                                }
                            }
                        }
                        IssueOutcome::Unchanged(found) => {
                            tracing::warn!(
                                name: "tracker.sync.unusable_body",
                                repo = %row.destination,
                                number = %row.key,
                                "Tracker issue-state sync got an unusable 200 body"
                            );
                            issue_links::Check::Kept {
                                key: found.key,
                                url: found.url,
                            }
                        }
                        IssueOutcome::Unavailable => {
                            retry.push((target, row));
                            continue;
                        }
                        IssueOutcome::Failed(error) => {
                            state.last_error = Some(error.detail.clone());
                            if error.unstamped {
                                tracing::warn!(
                                    name: "tracker.sync.issue_unavailable",
                                    repo = %row.destination,
                                    number = %row.key,
                                    target = target.as_str(),
                                    entity_id = row.entity_id,
                                    body = %error.detail,
                                    "Tracker issue-state sync could not learn the issue state"
                                );
                                continue;
                            }
                            let verdict = match error.verdict {
                                Verdict::NotFound | Verdict::Gone => Verdict::Other,
                                other => other,
                            };
                            match action(Operation::Sync, verdict) {
                                Action::SkipRepo => {
                                    tracing::warn!(
                                        name: "tracker.sync.repo_skipped",
                                        repo = %row.destination,
                                        body = %error.detail,
                                        "Tracker issue-state sync skipped for this Destination"
                                    );
                                    state.report.skipped.insert(row.destination.clone());
                                    issue_links::Check::Kept {
                                        key: row.key.clone(),
                                        url: row.url.clone(),
                                    }
                                }
                                Action::Use | Action::SkipRow | Action::Rearm => {
                                    issue_links::Check::Kept {
                                        key: row.key.clone(),
                                        url: row.url.clone(),
                                    }
                                }
                                Action::Stop => {
                                    tracing::warn!(
                                        name: "tracker.sync.rate_limited",
                                        "Tracker rate limit in sync; stopping the batch",
                                    );
                                    state.report.stopped = Some(batch_stop(error.verdict));
                                    state.done = true;
                                    break;
                                }
                            }
                        }
                    };
                    record_check(db, target, &row, checked, now).await;
                    if let Some(issue_id) = rearm_issue_id {
                        record_check_for(
                            db,
                            target,
                            row.entity_id,
                            row.tracker_id,
                            &issue_id,
                            issue_links::Check::Rearmed,
                            now,
                        )
                        .await;
                    }
                }
                if state.done {
                    break;
                }
                if !retry.is_empty() {
                    let already_deferred = retry.iter().any(|(target, row)| {
                        state.deferred_rows.contains(&(*target, row.entity_id))
                    });
                    if already_deferred {
                        state.rows.clear();
                        state.done = true;
                        break;
                    }
                    for (target, row) in &retry {
                        state.deferred_rows.insert((*target, row.entity_id));
                    }
                    retry.extend(std::mem::take(&mut state.rows));
                    state.rows = retry;
                    break;
                }
            }
            Ok(outcomes) => {
                tracing::warn!(
                    name: "tracker.sync.invalid_batch_answer",
                    tracker = state.loaded.tracker.id,
                    expected = pending.len(),
                    got = outcomes.len(),
                    "Tracker issue-state sync got a different number of answers than asked",
                );
                state.last_error =
                    Some("the Tracker answered a different number of issue states".to_owned());
                for (target, row, _) in &pending {
                    record_check(
                        db,
                        *target,
                        row,
                        issue_links::Check::Kept {
                            key: row.key.clone(),
                            url: row.url.clone(),
                        },
                        now,
                    )
                    .await;
                }
            }
            Err(error) => {
                if record_batch_error(&mut state, db, &pending, &error, now).await {
                    break;
                }
            }
        }
    }
    if state.rows.is_empty() {
        state.done = true;
    }
    if state.done {
        let at = clock.now().with_timezone(&Utc);
        if let Some(error) = state.last_error.take() {
            let _ = mark_tracker_error(db, state.loaded.tracker.id, at, &error).await;
        }
        if state.accepted {
            let _ = mark_tracker_success(db, state.loaded.tracker.id, at).await;
        }
    }
    state
}

/// Takes the next rows of one Destination out of `rows`, up to `limit`.
fn take_destination_batch(
    rows: &mut Vec<(EntityKind, issue_links::LinkedIssue)>,
    limit: usize,
) -> Vec<(EntityKind, issue_links::LinkedIssue)> {
    let Some((_, first)) = rows.first() else {
        return Vec::new();
    };
    let destination = first.destination.clone();
    let mut batch = Vec::new();
    let mut rest = Vec::with_capacity(rows.len());
    for item in rows.drain(..) {
        if batch.len() < limit && item.1.destination == destination {
            batch.push(item);
        } else {
            rest.push(item);
        }
    }
    *rows = rest;
    batch
}

/// Records one whole-batch error on every pending row, returning whether it stopped the Tracker.
async fn record_batch_error(
    state: &mut TrackerPass,
    db: &DatabaseConnection,
    pending: &[(EntityKind, issue_links::LinkedIssue, IssueRef)],
    error: &TrackerError,
    now: DateTime<Utc>,
) -> bool {
    state.last_error = Some(error.detail.clone());
    let verdict = if pending.len() > 1 && matches!(error.verdict, Verdict::NotFound | Verdict::Gone)
    {
        Verdict::Other
    } else {
        error.verdict
    };
    match action(Operation::Sync, verdict) {
        Action::Rearm => {
            for (target, row, _) in pending {
                tracing::info!(
                    name: "tracker.sync.issue_gone",
                    repo = %row.destination,
                    number = row.key,
                    target = target.as_str(),
                    entity_id = row.entity_id,
                    "issue gone; re-arming the link"
                );
                record_check(db, *target, row, issue_links::Check::Gone, now).await;
            }
            false
        }
        Action::SkipRepo => {
            for (target, row, _) in pending {
                tracing::warn!(
                    name: "tracker.sync.repo_skipped",
                    repo = %row.destination,
                    body = %error.detail,
                    "Tracker issue-state sync skipped for this Destination"
                );
                state.report.skipped.insert(row.destination.clone());
                record_check(
                    db,
                    *target,
                    row,
                    issue_links::Check::Kept {
                        key: row.key.clone(),
                        url: row.url.clone(),
                    },
                    now,
                )
                .await;
            }
            false
        }
        Action::Use | Action::SkipRow => {
            if !error.unstamped {
                for (target, row, _) in pending {
                    record_check(
                        db,
                        *target,
                        row,
                        issue_links::Check::Kept {
                            key: row.key.clone(),
                            url: row.url.clone(),
                        },
                        now,
                    )
                    .await;
                }
            }
            false
        }
        Action::Stop => {
            tracing::warn!(
                name: "tracker.sync.rate_limited",
                "Tracker rate limit in sync; stopping the batch",
            );
            state.report.stopped = Some(batch_stop(error.verdict));
            state.done = true;
            true
        }
    }
}

/// Whether one issue outcome says the Tracker answered for the issue.
fn is_accepted_outcome(outcome: &IssueOutcome) -> bool {
    matches!(
        outcome,
        IssueOutcome::Open(_)
            | IssueOutcome::Closed { .. }
            | IssueOutcome::Moved {
                readable: Some(_),
                ..
            }
            | IssueOutcome::Unchanged(_)
    )
}

/// Writes one row's check, warning when the write cannot land.
async fn record_check(
    db: &impl sea_orm::ConnectionTrait,
    target: EntityKind,
    row: &issue_links::LinkedIssue,
    check: issue_links::Check,
    at: DateTime<Utc>,
) {
    record_check_for(
        db,
        target,
        row.entity_id,
        row.tracker_id,
        &row.issue_id,
        check,
        at,
    )
    .await;
}

async fn record_check_for(
    db: &impl sea_orm::ConnectionTrait,
    target: EntityKind,
    entity_id: i32,
    tracker_id: i32,
    issue_id: &str,
    check: issue_links::Check,
    at: DateTime<Utc>,
) {
    if let Err(error) = issue_links::record_check(
        db,
        issue_links::IssueTarget {
            entity: target,
            entity_id,
        },
        tracker_id,
        issue_id,
        check,
        at,
    )
    .await
    {
        tracing::warn!(
            name: "tracker.sync.check_unwritable",
            error = %error,
            "Tracker issue-state sync could not write its check",
        );
    }
}

/// Closes issues whose Tests or Jobs an admin delete removed, best effort.
pub async fn close_issues_for_client(
    client: &dyn Tracker,
    destination: &str,
    issues: &[IssueRef],
) -> RemovalReport {
    let mut report = RemovalReport::default();
    if issues.is_empty() {
        return report;
    }
    for issue in issues {
        let Ok(number) = issue.issue_id.parse::<i32>() else {
            continue;
        };
        match client.comment(issue, CLOSE_COMMENT).await {
            Ok(()) => {}
            Err(error) => {
                if close_error(&mut report, number, &error, destination) {
                    report.stopped = Some(batch_stop(error.verdict));
                    break;
                }
                continue;
            }
        }
        match client.close(issue, CloseReason::NoReason).await {
            Ok(()) => {
                report.closed.insert(number);
                tracing::info!(
                    name: "tracker.sync.closed",
                    repo = %destination,
                    number,
                    "closed an issue after an admin delete",
                );
            }
            Err(error) => {
                if close_error(&mut report, number, &error, destination) {
                    report.stopped = Some(batch_stop(error.verdict));
                    break;
                }
            }
        }
    }
    report.log(client.name());
    report
}

/// Records one close refusal and answers whether it stops the batch.
fn close_error(
    report: &mut RemovalReport,
    number: i32,
    error: &TrackerError,
    destination: &str,
) -> bool {
    if error.verdict == Verdict::Unreachable {
        report.refused.insert(number, Verdict::Unreachable);
        return false;
    }
    let stop = action(Operation::CloseDeleted, error.verdict) == Action::Stop;
    if matches!(error.verdict, Verdict::NotFound | Verdict::Gone) {
        tracing::info!(
            name: "tracker.sync.close_already_gone",
            repo = %destination,
            number,
            "issue already gone after an admin delete",
        );
    } else {
        tracing::warn!(
            name: "tracker.sync.close_failed",
            repo = %destination,
            number,
            body = %error.detail,
            "Tracker close after an admin delete failed"
        );
    }
    report.refused.insert(number, error.verdict);
    stop
}

/// Closes the issues whose Tests or Jobs a delete removed; wrapper for tests.
pub async fn close_filed_for_trackers(
    db: &DatabaseConnection,
    keys: &crate::totp_key::TotpKeys,
    http: &crate::trackers::http::Http,
    filed: &[flakeradar_db::FiledIssue],
) {
    let mut by_tracker: std::collections::BTreeMap<i32, Vec<(String, IssueRef)>> =
        std::collections::BTreeMap::new();
    for issue in filed {
        by_tracker.entry(issue.tracker_id).or_default().push((
            issue.destination.clone(),
            IssueRef {
                tracker_id: issue.tracker_id,
                destination: issue.destination.clone(),
                issue_id: issue.issue_id.clone(),
                key: issue.issue_id.clone(),
                url: String::new(),
            },
        ));
    }
    for (tracker_id, entries) in by_tracker {
        let Ok(Some(loaded)) =
            crate::trackers::registry::load_one(db, keys, http, tracker_id).await
        else {
            continue;
        };
        let Some(client) = loaded.ready() else {
            continue;
        };
        if !loaded.tracker.enabled {
            continue;
        }
        let mut by_destination: std::collections::BTreeMap<String, Vec<IssueRef>> =
            std::collections::BTreeMap::new();
        for (destination, issue) in entries {
            by_destination.entry(destination).or_default().push(issue);
        }
        for (destination, issues) in by_destination {
            let _ = close_issues_for_client(client, &destination, &issues).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use flakeradar_db::clock::{SharedClock, SharedMonotonic, SystemMonotonic};
    use flakeradar_test_support::{TestDb, system_clock};
    use tokio_util::sync::CancellationToken;

    use super::SyncPass;
    use crate::settings::Settings;

    #[tokio::test]
    async fn an_empty_sync_pass_logs_once_and_stays_done() {
        let db = TestDb::new().await.expect("a test database");
        let settings = Settings::default();
        let clock: SharedClock = system_clock();
        let monotonic: SharedMonotonic = Arc::new(SystemMonotonic::new());
        let stop = CancellationToken::new();
        let mut pass = SyncPass {
            trackers: Vec::new(),
            logged: false,
        };
        assert!(
            !pass
                .slice(db.connection(), &settings, &clock, &monotonic, &stop)
                .await
        );
        assert!(
            !pass
                .slice(db.connection(), &settings, &clock, &monotonic, &stop)
                .await
        );
        assert_eq!(pass.report().stopped, None);
    }

    #[test]
    fn taking_a_destination_batch_from_no_rows_answers_empty() {
        let mut rows: Vec<(
            flakeradar_core::model::EntityKind,
            flakeradar_db::issue_links::LinkedIssue,
        )> = Vec::new();
        assert_eq!(super::take_destination_batch(&mut rows, 10).len(), 0);
    }
}
