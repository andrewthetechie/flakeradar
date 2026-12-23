//! Legacy single-client wrappers over the shared Tracker batches.

// Rust guideline compliant 2026-07-21

use std::sync::Arc;

use flakeradar_core::model::{EntityKind, ReportStatus};
use flakeradar_core::tracker::TrackerKind;
use flakeradar_db::filing::FilingGate;
use flakeradar_db::trackers::{self, TrackerRow};
use flakeradar_db::{clock::SharedClock, processing::ProcessOutcome};
use sea_orm::DatabaseConnection;
use tokio_util::sync::CancellationToken;

use crate::settings::Settings;
use crate::trackers::filing::{file_for_clients, filing_gate as gate_of};
use crate::trackers::github::{Api, GithubTracker};
use crate::trackers::notes::note_fixed_for_clients;
use crate::trackers::policy::BatchReport;
use crate::trackers::registry::{LoadedTracker, TrackerState};
use crate::trackers::sync::{close_issues_for_client, sync_closed_issues_for_clients};
use crate::trackers::{IssueRef, Tracker};

/// Builds the default Tracker row for a test fixture.
fn synthetic_row(label: String) -> TrackerRow {
    TrackerRow {
        id: 0,
        name: "GitHub".to_owned(),
        kind: TrackerKind::GitHub,
        address: "https://github.com".to_owned(),
        issue_label: label,
        declined_label: "wontfix".to_owned(),
        default_destination: None,
        enabled: true,
        is_default: true,
        last_success_at: None,
        last_error_at: None,
        last_error: None,
    }
}

/// Builds one loaded Tracker from the database default row and `api`.
async fn loaded_for_api(
    db: &DatabaseConnection,
    settings: &Settings,
    api: &Api,
) -> Option<LoadedTracker> {
    let mut row = match trackers::list_trackers(db).await {
        Ok(rows) => rows
            .into_iter()
            .find(|row| row.is_default)
            .unwrap_or_else(|| synthetic_row(settings.github().issue_label)),
        Err(_) => synthetic_row(settings.github().issue_label),
    };
    row.issue_label.clone_from(&settings.github().issue_label);
    let client = GithubTracker::from_api(row.clone(), api.clone());
    Some(LoadedTracker {
        tracker: row,
        client: Some(Arc::new(client) as Arc<dyn Tracker>),
        state: TrackerState::Ready,
    })
}

/// The filing gate the configuration states.
#[must_use]
pub fn filing_gate(settings: &Settings) -> FilingGate {
    gate_of(settings)
}

/// Files issues through one legacy `Api` against the default Tracker row.
pub async fn file_for(
    db: &DatabaseConnection,
    kind: EntityKind,
    ids: &[i32],
    settings: &Settings,
    api: &Api,
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    if !api.configured() || ids.is_empty() {
        return BatchReport::default();
    }
    let Some(loaded) = loaded_for_api(db, settings, api).await else {
        return BatchReport::default();
    };
    file_for_clients(db, kind, ids, settings, &[loaded], clock, stop).await
}

/// Notes fixed issues through one legacy `Api` against the default Tracker row.
pub async fn note_fixed_for(
    db: &DatabaseConnection,
    kind: EntityKind,
    ids: &[i32],
    settings: &Settings,
    api: &Api,
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    if !api.configured() || settings.github().fixed_streak <= 0 || ids.is_empty() {
        return BatchReport::default();
    }
    let Some(loaded) = loaded_for_api(db, settings, api).await else {
        return BatchReport::default();
    };
    note_fixed_for_clients(db, kind, ids, settings, &[loaded], clock, stop).await
}

/// Syncs links through one legacy `Api` against the default Tracker row.
pub async fn sync_closed_issues(
    db: &DatabaseConnection,
    settings: &Settings,
    api: &Api,
    clock: &SharedClock,
    stop: &CancellationToken,
) -> BatchReport {
    if !api.configured() {
        return BatchReport::default();
    }
    let Some(loaded) = loaded_for_api(db, settings, api).await else {
        return BatchReport::default();
    };
    sync_closed_issues_for_clients(db, settings, &[loaded], clock, stop).await
}

/// Closes issues after an admin delete through one legacy `Api`.
pub async fn close_issues_after_removal(
    repo: &str,
    numbers: &[i32],
    api: &Api,
) -> crate::trackers::RemovalReport {
    if !api.configured() || numbers.is_empty() {
        return crate::trackers::RemovalReport::default();
    }
    let row = synthetic_row("flakeradar".to_owned());
    let client = GithubTracker::from_api(row, api.clone());
    let issues: Vec<IssueRef> = numbers
        .iter()
        .map(|number| IssueRef {
            tracker_id: 0,
            destination: repo.to_owned(),
            issue_id: number.to_string(),
            key: number.to_string(),
            url: String::new(),
        })
        .collect();
    close_issues_for_client(&client, repo, &issues).await
}

/// Processes one Report's touched Tests and Jobs through one legacy `Api`.
pub async fn on_report_processed(
    db: &DatabaseConnection,
    outcome: &ProcessOutcome,
    settings: &Settings,
    api: &Api,
    clock: &SharedClock,
    stop: &CancellationToken,
) {
    if outcome.status != ReportStatus::Processed || !api.configured() {
        return;
    }
    let Some(loaded) = loaded_for_api(db, settings, api).await else {
        return;
    };
    crate::trackers::hook::on_report_processed_with(db, outcome, settings, &[loaded], clock, stop)
        .await;
}
