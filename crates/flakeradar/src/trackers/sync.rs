//! The shared issue-state sync and the post-delete close.

// Rust guideline compliant 2026-07-21

use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use flakeradar_core::model::EntityKind;
use flakeradar_db::trackers::{mark_tracker_error, mark_tracker_success};
use flakeradar_db::{clock::SharedClock, issue_links};
use futures_util::StreamExt as _;
use sea_orm::DatabaseConnection;
use tokio_util::sync::CancellationToken;

use crate::trackers::policy::{
    Action, BatchReport, BatchStop, Operation, RemovalReport, Verdict, action, batch_stop,
};
use crate::trackers::registry::LoadedTracker;
use crate::trackers::{CloseReason, IssueOutcome, IssueRef, Tracker, TrackerError};
use crate::worker::until_stopped;

/// The comment every issue an admin delete stranded receives.
pub const CLOSE_COMMENT: &str = "FlakeRadar deleted the tracked flaky test or CI job this issue \
was filed for via the admin delete API, so the permalinks in this issue no longer resolve. \
Closing it automatically; if the test or job is uploaded again, FlakeRadar files a fresh issue.";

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
    let mut combined = BatchReport::default();
    #[expect(
        clippy::needless_collect,
        reason = "owned clones keep the batch futures independent of the slice lifetime"
    )]
    let ready: Vec<LoadedTracker> = trackers
        .iter()
        .filter(|loaded| loaded.ready().is_some() && loaded.tracker.enabled)
        .cloned()
        .collect();
    let results = futures_util::stream::iter(
        ready
            .into_iter()
            .map(|loaded| async move { sync_tracker(db, settings, &loaded, clock, stop).await }),
    )
    .buffer_unordered(8)
    .collect::<Vec<_>>()
    .await;
    for report in results {
        combined.skipped.extend(report.skipped);
        if combined.stopped.is_none() {
            combined.stopped = report.stopped;
        }
    }
    combined.log(Operation::Sync);
    combined
}

/// One Tracker's sync pass, bounded by the configured budget.
#[expect(
    clippy::too_many_lines,
    reason = "one pass states each outcome and each verdict once"
)]
async fn sync_tracker(
    db: &DatabaseConnection,
    settings: &crate::settings::Settings,
    loaded: &LoadedTracker,
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    let mut report = BatchReport::default();
    let Some(client) = loaded.ready() else {
        return report;
    };
    let batch = settings.filing().sync_batch;
    let budget = Duration::from_secs_f64(settings.filing().sync_budget_seconds.max(0.0));
    let started = Instant::now();
    let mut rows = Vec::new();
    for target in EntityKind::ALL {
        match issue_links::linked_for_check(db, target, loaded.tracker.id, batch).await {
            Ok(linked) => rows.extend(linked.into_iter().map(|row| (target, row))),
            Err(error) => {
                tracing::warn!(
                    name: "github.sync.rotation_unreadable",
                    error = %error,
                    "Tracker issue-state sync could not read its rotation list",
                );
                return report;
            }
        }
    }
    let now = clock.now().with_timezone(&Utc);
    let mut accepted = false;
    let mut last_error: Option<String> = None;
    for (target, row) in rows {
        if stop.is_cancelled() {
            tracing::info!(
                name: "github.sync.stopped",
                "stopping the Tracker issue-state sync: leadership ended",
            );
            report.stopped = Some(BatchStop::Stopped);
            break;
        }
        if started.elapsed() >= budget {
            break;
        }
        if report.skipped.contains(&row.destination) {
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
        let Some(result) =
            until_stopped(stop, client.read_states(std::slice::from_ref(&issue))).await
        else {
            tracing::info!(
                name: "github.sync.stopped",
                "stopping the Tracker issue-state sync: leadership ended",
            );
            report.stopped = Some(BatchStop::Stopped);
            break;
        };
        let checked = match result {
            Ok(outcomes) => {
                if outcomes.first().is_some_and(|outcome| {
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
                }) {
                    accepted = true;
                }
                match outcomes.into_iter().next() {
                    Some(IssueOutcome::Open(found)) => issue_links::Check::Open {
                        key: found.key,
                        url: found.url,
                    },
                    Some(IssueOutcome::Closed {
                        issue: found,
                        reason,
                    }) => match reason {
                        CloseReason::Declined => {
                            tracing::info!(
                                name: "github.sync.issue_declined",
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
                                name: "github.sync.issue_closed",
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
                    Some(IssueOutcome::Moved {
                        readable: Some(found),
                        ..
                    }) => issue_links::Check::Moved {
                        destination: found.destination,
                        issue_id: found.issue_id,
                        key: found.key,
                        url: found.url,
                        state: found.state,
                    },
                    Some(IssueOutcome::Moved { readable: None, .. }) => {
                        tracing::info!(
                            name: "github.sync.issue_moved_unreadable",
                            repo = %row.destination,
                            number = %row.key,
                            target = target.as_str(),
                            entity_id = row.entity_id,
                            "issue moved where the token cannot read it; keeping the link moved"
                        );
                        issue_links::Check::MovedUnreadable
                    }
                    None => issue_links::Check::Kept {
                        key: row.key.clone(),
                        url: row.url.clone(),
                    },
                    Some(IssueOutcome::NotFound {
                        destination_readable,
                    }) => {
                        if destination_readable {
                            tracing::info!(
                                name: "github.sync.issue_gone",
                                repo = %row.destination,
                                number = %row.key,
                                target = target.as_str(),
                                entity_id = row.entity_id,
                                "issue gone; re-arming the link"
                            );
                            issue_links::Check::Gone
                        } else {
                            last_error = Some(
                                "the issue is gone but its Destination cannot be read".to_owned(),
                            );
                            tracing::warn!(
                                name: "github.sync.destination_unreadable",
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
                    Some(IssueOutcome::Unchanged(found)) => {
                        tracing::warn!(
                            name: "github.sync.unusable_body",
                            repo = %row.destination,
                            number = %row.key,
                            "GitHub issue-state sync got an unusable 200 body"
                        );
                        issue_links::Check::Kept {
                            key: found.key,
                            url: found.url,
                        }
                    }
                }
            }
            Err(error) => {
                last_error = Some(error.detail.clone());
                match action(Operation::Sync, error.verdict) {
                    Action::Rearm => {
                        tracing::info!(
                            name: "github.sync.issue_gone",
                            repo = %row.destination,
                            number = row.key,
                            target = target.as_str(),
                            entity_id = row.entity_id,
                            "issue gone; re-arming the link"
                        );
                        issue_links::Check::Gone
                    }
                    Action::SkipRepo => {
                        tracing::warn!(
                            name: "github.sync.repo_skipped",
                            repo = %row.destination,
                            body = %error.detail,
                            "GitHub issue-state sync skipped for this Destination"
                        );
                        report.skipped.insert(row.destination.clone());
                        issue_links::Check::Kept {
                            key: row.key.clone(),
                            url: row.url.clone(),
                        }
                    }
                    Action::Use | Action::SkipRow => {
                        if error.unstamped {
                            continue;
                        }
                        issue_links::Check::Kept {
                            key: row.key.clone(),
                            url: row.url.clone(),
                        }
                    }
                    Action::Stop => {
                        tracing::warn!(
                            name: "github.sync.rate_limited",
                            "GitHub rate limit in sync; stopping the batch",
                        );
                        report.stopped = Some(batch_stop(error.verdict));
                        break;
                    }
                }
            }
        };
        record_check(db, target, &row, checked, now).await;
    }
    let at = clock.now().with_timezone(&Utc);
    if let Some(error) = last_error {
        let _ = mark_tracker_error(db, loaded.tracker.id, at, &error).await;
    }
    if accepted {
        let _ = mark_tracker_success(db, loaded.tracker.id, at).await;
    }
    report
}

/// Writes one row's check, warning when the write cannot land.
async fn record_check(
    db: &impl sea_orm::ConnectionTrait,
    target: EntityKind,
    row: &issue_links::LinkedIssue,
    check: issue_links::Check,
    at: DateTime<Utc>,
) {
    if let Err(error) = issue_links::record_check(
        db,
        issue_links::IssueTarget {
            entity: target,
            entity_id: row.entity_id,
        },
        row.tracker_id,
        &row.issue_id,
        check,
        at,
    )
    .await
    {
        tracing::warn!(
            name: "github.sync.check_unwritable",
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
                    name: "github.sync.closed",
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
    report.log();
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
            name: "github.sync.close_already_gone",
            repo = %destination,
            number,
            "issue already gone after an admin delete",
        );
    } else {
        tracing::warn!(
            name: "github.sync.close_failed",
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
