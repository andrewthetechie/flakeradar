//! Commenting once on the linked issue of a Test or Job whose fix appears to hold.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use flakeradar_core::model::EntityKind;
use flakeradar_db::clock::SharedClock;
use flakeradar_db::filing::{self, NoteCandidate};
use flakeradar_db::issue_links::{self, IssueTarget, NoteRowState};
use flakeradar_db::tracker_write_keys::{self, IdempotencyKey};
use flakeradar_db::trackers::{mark_tracker_error, mark_tracker_success};
use sea_orm::{ConnectionTrait, DatabaseConnection, TransactionSession, TransactionTrait};
use tokio_util::sync::CancellationToken;

use crate::settings::Settings;
use crate::trackers::bodies::fixed_comment;
use crate::trackers::filing::Health;
use crate::trackers::policy::{
    Action, BatchReport, BatchStop, Operation, Verdict, action, batch_stop,
};
use crate::trackers::registry::LoadedTracker;
use crate::trackers::{CloseReason, IssueRef, Tracker, TrackerError};

/// Comments once on the linked issue of each `kind` row whose fix appears to hold.
///
/// Disabled while `fixed_streak` is 0. One comment per fix: a comment that
/// posted is stamped before anything else happens, and only a comment that never
/// reached the Tracker leaves the row noteable for the next Report. Never raises.
pub async fn note_fixed_for_clients(
    db: &DatabaseConnection,
    kind: EntityKind,
    ids: &[i32],
    settings: &Settings,
    trackers: &[LoadedTracker],
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    let github = settings.filing();
    if github.fixed_streak <= 0 || ids.is_empty() {
        return BatchReport::default();
    }
    let candidates = match filing::note_candidates(db, kind, ids, github.fixed_streak).await {
        Ok(candidates) => candidates,
        Err(error) => {
            tracing::warn!(
                name: "tracker.notes.candidates_unreadable",
                error = %error,
                "Tracker fixed-note could not read its candidates",
            );
            return BatchReport::default();
        }
    };
    if candidates.is_empty() {
        return BatchReport::default();
    }
    let mut by_tracker: BTreeMap<i32, Vec<NoteCandidate>> = BTreeMap::new();
    for candidate in candidates {
        by_tracker
            .entry(candidate.tracker_id)
            .or_default()
            .push(candidate);
    }
    let mut combined = BatchReport::default();
    for loaded in trackers {
        if !loaded.tracker.enabled {
            continue;
        }
        let Some(client) = loaded.ready() else {
            continue;
        };
        let Some(rows) = by_tracker.remove(&loaded.tracker.id) else {
            continue;
        };
        let mut health = Health::default();
        let report = note_batch(db, rows, settings, client, clock, stop, &mut health).await;
        let at = clock.now().with_timezone(&Utc);
        if let Some(error) = health.error {
            let _ = mark_tracker_error(db, loaded.tracker.id, at, &error).await;
        }
        if health.accepted {
            let _ = mark_tracker_success(db, loaded.tracker.id, at).await;
        }
        combined.skipped.extend(report.skipped);
        if combined.stopped.is_none() {
            combined.stopped = report.stopped;
        }
    }
    combined.log(Operation::Note, None);
    combined
}

/// What one row of the fixed-note batch came to.
enum Noted {
    /// On to the next row.
    Next,
    /// The Tracker will not take this Repo's calls for the rest of the batch.
    SkipRepo { after_close: bool },
    /// The batch is over, because of this.
    Stop(BatchStop),
}

/// Notes (and maybe closes) one batch of fixed issues for one Tracker.
async fn note_batch(
    db: &DatabaseConnection,
    rows: Vec<NoteCandidate>,
    settings: &Settings,
    client: &dyn Tracker,
    clock: &SharedClock,
    stop: &CancellationToken,
    health: &mut Health,
) -> BatchReport {
    let mut report = BatchReport::default();
    let entity = rows.first().map_or("", |row| row.target.as_str());
    for row in rows {
        if report.skipped.contains(&row.repo) {
            continue;
        }
        if stop.is_cancelled() {
            report.stopped = Some(BatchStop::Stopped);
            break;
        }
        match note_row(db, &row, settings, client, clock, stop, health).await {
            Noted::Next => {}
            Noted::SkipRepo { after_close: false } => {
                report.skipped.insert(row.repo.clone());
            }
            Noted::SkipRepo { after_close: true } => {
                report.skipped.insert(row.repo.clone());
                if stop.is_cancelled() {
                    report.stopped = Some(BatchStop::Stopped);
                    break;
                }
            }
            Noted::Stop(stop_reason) => {
                report.stopped = Some(stop_reason);
                break;
            }
        }
    }
    if report.stopped == Some(BatchStop::Stopped) {
        tracing::info!(
            name: "tracker.notes.stopped",
            entity,
            "stopping the fixed-note batch: leadership ended"
        );
    }
    report
}

/// Comments on one row's issue, stamps the note, and closes it when asked to.
async fn note_row(
    db: &DatabaseConnection,
    row: &NoteCandidate,
    settings: &Settings,
    client: &dyn Tracker,
    clock: &SharedClock,
    stop: &CancellationToken,
    health: &mut Health,
) -> Noted {
    let issue = IssueRef {
        tracker_id: row.tracker_id,
        destination: row.destination.clone(),
        issue_id: row.issue_id.clone(),
        key: row.key.clone(),
        url: String::new(),
    };
    let body = fixed_comment(
        row.target,
        i64::from(row.entity_id),
        i64::from(row.clean_streak),
        row.score,
        row.default_branch.as_deref(),
        settings.public_url.as_str(),
    );
    let target = IssueTarget {
        entity: row.target,
        entity_id: row.entity_id,
    };
    let key = if client.requires_idempotency_key() {
        match tracker_write_keys::key_for(
            db,
            target,
            tracker_write_keys::Operation::NoteFixed,
            row.tracker_id,
            &row.destination,
            &row.issue_id,
            clock.now().with_timezone(&Utc),
        )
        .await
        {
            Ok(key) => Some(key),
            Err(error) => {
                let detail = crate::trackers::http::scrub(
                    &format!("Tracker fixed-note could not store its write key: {error}"),
                    "",
                );
                tracing::warn!(
                    name: "tracker.notes.key_failed",
                    entity = row.target.as_str(),
                    entity_id = row.entity_id,
                    repo = %row.repo,
                    error = %error,
                    "Tracker fixed-note could not store its write key"
                );
                health.fail(&TrackerError {
                    verdict: Verdict::Other,
                    retry_after: None,
                    detail,
                    remaining: None,
                    status: None,
                    unstamped: false,
                });
                return Noted::Next;
            }
        }
    } else {
        None
    };
    let call = match &key {
        Some(key) => client.comment_with_key(&issue, &body, key).await,
        None => client.comment(&issue, &body).await,
    };
    match call {
        Ok(()) => {
            health.ok();
            if !stamp_note(
                db,
                row,
                settings,
                clock.now().with_timezone(&Utc),
                key.as_ref(),
            )
            .await
                || !settings.filing().close_fixed
            {
                return Noted::Next;
            }
            if stop.is_cancelled() {
                return Noted::Stop(BatchStop::Stopped);
            }
            match close_note(row, &issue, client, health).await {
                Closed::Stop(stop_reason) => Noted::Stop(stop_reason),
                Closed::SkipRepo => Noted::SkipRepo { after_close: true },
                Closed::Done if stop.is_cancelled() => Noted::Stop(BatchStop::Stopped),
                Closed::Done => Noted::Next,
            }
        }
        Err(error) => {
            health.fail(&error);
            if let Some(key) = &key
                && !error.keeps_idempotency_key()
                && let Err(clear_error) = tracker_write_keys::clear_matching(
                    db,
                    target,
                    tracker_write_keys::Operation::NoteFixed,
                    key,
                )
                .await
            {
                tracing::warn!(
                    name: "tracker.notes.key_clear_failed",
                    entity = row.target.as_str(),
                    entity_id = row.entity_id,
                    repo = %row.repo,
                    error = %clear_error,
                    "Tracker fixed-note could not clear its write key"
                );
            }
            match action(Operation::Note, error.verdict) {
                Action::Use => Noted::Next,
                Action::Stop => {
                    tracing::warn!(
                        name: "tracker.notes.rate_limited",
                        remaining = %error.remaining.as_deref().unwrap_or("unknown"),
                        "Tracker rate limit; stopping the fixed-note batch"
                    );
                    Noted::Stop(batch_stop(error.verdict))
                }
                Action::SkipRepo => {
                    tracing::warn!(
                        name: "tracker.notes.repo_skipped",
                        repo = %row.repo,
                        body = %error.detail,
                        "Tracker fixed-note skipped for this Repo"
                    );
                    Noted::SkipRepo { after_close: false }
                }
                Action::SkipRow | Action::Rearm => {
                    tracing::warn!(
                        name: "tracker.notes.comment_failed",
                        entity = row.target.as_str(),
                        entity_id = row.entity_id,
                        repo = %row.repo,
                        status = error.status.unwrap_or(0),
                        body = %error.detail,
                        "Tracker fixed-note comment failed"
                    );
                    Noted::Next
                }
            }
        }
    }
}

/// Lands the fixed-note stamp for one row, answering whether it landed.
async fn stamp_note(
    db: &(impl ConnectionTrait + TransactionTrait),
    row: &NoteCandidate,
    settings: &Settings,
    now: DateTime<Utc>,
    key: Option<&IdempotencyKey>,
) -> bool {
    let threshold = i32::try_from(settings.filing().fixed_streak).unwrap_or(i32::MAX);
    let transaction = match db.begin().await {
        Ok(transaction) => transaction,
        Err(error) => {
            tracing::warn!(
                name: "tracker.notes.stamp_failed",
                error = %error,
                "Tracker fixed-note could not start its stamp transaction",
            );
            return false;
        }
    };
    let stamp = match issue_links::stamp_fixed_note(
        &transaction,
        row.target,
        i64::from(row.entity_id),
        &row.issue_id,
        threshold,
        now,
    )
    .await
    {
        Ok(stamp) => stamp,
        Err(error) => {
            let _ = transaction.rollback().await;
            tracing::warn!(
                name: "tracker.notes.stamp_failed",
                error = %error,
                "Tracker fixed-note could not stamp its row",
            );
            return false;
        }
    };
    if let Some(key) = key
        && let Err(error) = tracker_write_keys::clear_matching(
            &transaction,
            IssueTarget {
                entity: row.target,
                entity_id: row.entity_id,
            },
            tracker_write_keys::Operation::NoteFixed,
            key,
        )
        .await
    {
        let _ = transaction.rollback().await;
        tracing::warn!(
            name: "tracker.notes.key_clear_failed",
            error = %error,
            "Tracker fixed-note could not clear its write key",
        );
        return false;
    }
    if let Err(error) = transaction.commit().await {
        tracing::warn!(
            name: "tracker.notes.stamp_failed",
            error = %error,
            "Tracker fixed-note could not commit its stamp",
        );
        return false;
    }
    if !stamp.stamped {
        log_note_stamp_failure(stamp.state, row);
        return false;
    }
    tracing::info!(
        name: "tracker.notes.noted",
        repo = %row.repo,
        issue_id = %row.issue_id,
        entity = row.target.as_str(),
        entity_id = row.entity_id,
        "noted that the fix appears to hold"
    );
    true
}

/// Logs why a note's stamp did not land: the row vanished or stopped being noteable.
fn log_note_stamp_failure(state: Option<NoteRowState>, row: &NoteCandidate) {
    match state {
        None => tracing::warn!(
            name: "tracker.notes.row_gone",
            entity = row.target.as_str(),
            entity_id = row.entity_id,
            repo = %row.repo,
            issue_id = row.issue_id,
            "row deleted (admin delete) while noting its issue"
        ),
        Some(state) => tracing::warn!(
            name: "tracker.notes.no_longer_noteable",
            entity = row.target.as_str(),
            entity_id = row.entity_id,
            streak = state.clean_streak,
            issue_id = ?state.issue_id,
            "row stopped being noteable while its comment was posted"
        ),
    }
}

/// What one fixed-close answered, in the terms its batch needs.
enum Closed {
    /// The close landed, or cost this row only.
    Done,
    /// The Tracker will not take this Repo's calls for the rest of the batch.
    SkipRepo,
    /// The batch is over, because of this.
    Stop(BatchStop),
}

/// Closes the issue a fix was noted on, when the configuration asks for it.
async fn close_note(
    row: &NoteCandidate,
    issue: &IssueRef,
    client: &dyn Tracker,
    health: &mut Health,
) -> Closed {
    match client.close(issue, CloseReason::Completed).await {
        Ok(()) => {
            health.ok();
            tracing::info!(
                name: "tracker.notes.closed",
                repo = %row.repo,
                issue_id = %row.issue_id,
                "closed an issue after noting the fix"
            );
            Closed::Done
        }
        Err(error) => {
            health.fail(&error);
            match action(Operation::CloseNote, error.verdict) {
                Action::Use => Closed::Done,
                Action::Stop => {
                    tracing::warn!(
                        name: "tracker.notes.close_rate_limited",
                        remaining = %error.remaining.as_deref().unwrap_or("unknown"),
                        repo = %row.repo,
                        issue_id = %row.issue_id,
                        "Tracker rate limit; stopping the fixed-close batch"
                    );
                    Closed::Stop(batch_stop(error.verdict))
                }
                Action::SkipRepo => {
                    tracing::warn!(
                        name: "tracker.notes.close_repo_skipped",
                        repo = %row.repo,
                        body = %error.detail,
                        "Tracker issue close skipped for this Repo"
                    );
                    Closed::SkipRepo
                }
                Action::SkipRow | Action::Rearm => {
                    tracing::warn!(
                        name: "tracker.notes.close_failed",
                        repo = %row.repo,
                        issue_id = %row.issue_id,
                        status = error.status.unwrap_or(0),
                        body = %error.detail,
                        "Tracker close after noting the fix failed"
                    );
                    Closed::Done
                }
            }
        }
    }
}
