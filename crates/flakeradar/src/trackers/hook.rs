//! The `ReportWorker` hook composing filing and fixed notes for all Trackers.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use flakeradar_core::model::{EntityKind, ReportStatus};
use flakeradar_db::clock::SharedClock;
use flakeradar_db::processing::ProcessOutcome;
use sea_orm::DatabaseConnection;
use tokio_util::sync::CancellationToken;

use crate::settings::Settings;
use crate::trackers::filing::file_for_clients;
use crate::trackers::notes::note_fixed_for_clients;
use crate::trackers::policy::{BatchReport, BatchStop};
use crate::trackers::registry::LoadedTracker;

/// Files issues and then notes fixes for the Tests and Jobs a Report touched.
pub async fn on_report_processed_with(
    db: &DatabaseConnection,
    outcome: &ProcessOutcome,
    settings: &Settings,
    trackers: &[LoadedTracker],
    clock: &SharedClock,
    stop: &CancellationToken,
) {
    if outcome.status != ReportStatus::Processed {
        return;
    }
    let ready = trackers
        .iter()
        .any(|tracker| tracker.ready().is_some() && tracker.tracker.enabled);
    if !ready {
        return;
    }
    let mut filed: BTreeMap<EntityKind, BatchReport> = BTreeMap::new();
    for kind in EntityKind::ALL {
        let ids = match kind {
            EntityKind::Test => &outcome.touched_test_ids,
            EntityKind::Job => &outcome.touched_job_ids,
        };
        let report = file_for_clients(db, kind, ids, settings, trackers, clock, stop).await;
        if report.stopped == Some(BatchStop::StoreFailed) {
            return;
        }
        let _ = filed.insert(kind, report);
    }
    for (kind, report) in filed {
        let ids: Vec<i32> = match kind {
            EntityKind::Test => &outcome.touched_test_ids,
            EntityKind::Job => &outcome.touched_job_ids,
        }
        .iter()
        .copied()
        .filter(|id| !report.linked.contains(id))
        .collect();
        note_fixed_for_clients(db, kind, &ids, settings, trackers, clock, stop).await;
    }
}
