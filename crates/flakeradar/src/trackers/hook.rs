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
///
/// Answers `false` when the stop signal ended a batch before its end, so the
/// caller hands the outcome back instead of counting it finished.
pub async fn on_report_processed_with(
    db: &DatabaseConnection,
    outcome: &ProcessOutcome,
    settings: &Settings,
    trackers: &[LoadedTracker],
    clock: &SharedClock,
    stop: &CancellationToken,
) -> bool {
    if outcome.status != ReportStatus::Processed {
        return true;
    }
    let ready = trackers
        .iter()
        .any(|tracker| tracker.ready().is_some() && tracker.tracker.enabled);
    if !ready {
        return true;
    }
    // `EntityKind::ALL` lists Tests first, so the four batches run in the order
    // this hook has always used: Test filing, Job filing, Test notes, Job notes.
    let mut filed: BTreeMap<EntityKind, BatchReport> = BTreeMap::new();
    let mut completed = true;
    for kind in EntityKind::ALL {
        let ids = match kind {
            EntityKind::Test => &outcome.touched_test_ids,
            EntityKind::Job => &outcome.touched_job_ids,
        };
        let report = file_for_clients(db, kind, ids, settings, trackers, clock, stop).await;
        if report.stopped == Some(BatchStop::StoreFailed) {
            return true;
        }
        if report.stopped == Some(BatchStop::Stopped) {
            completed = false;
        }
        let _ = filed.insert(kind, report);
    }
    if !completed {
        return false;
    }
    // A filing that stopped the store returned above, so this map holds one report
    // per entity, and it walks its keys in `EntityKind`'s declared order — the
    // order `EntityKind::ALL` lists. Each entity filters its own note batch
    // against the ids its own filing linked.
    for (kind, report) in filed {
        let ids: Vec<i32> = match kind {
            EntityKind::Test => &outcome.touched_test_ids,
            EntityKind::Job => &outcome.touched_job_ids,
        }
        .iter()
        .copied()
        .filter(|id| !report.linked.contains(id))
        .collect();
        let notes = note_fixed_for_clients(db, kind, &ids, settings, trackers, clock, stop).await;
        if notes.stopped == Some(BatchStop::Stopped) {
            completed = false;
        }
    }
    completed
}
