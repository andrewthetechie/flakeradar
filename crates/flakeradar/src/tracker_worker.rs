//! The leader-only Tracker task: files issues and re-arms closed links.
//!
//! Every outgoing Tracker call runs here, never in the processor loop, so a slow
//! or hanging Tracker API cannot delay Report processing. The processor hands
//! outcomes over with a non-blocking [`TrackerWorker::enqueue`]; the task drains
//! the queue and runs the issue-state sync once per interval, the first time at
//! start-up. Each pass reloads its Trackers from the database, so admin changes
//! apply without a restart.
//!
//! Queue contents live in this process only: if it dies, outcomes that were
//! queued but not filed are lost, which is accepted because the next Report that
//! touches the Test or Job files it. The queue is bounded, so a Tracker outage
//! cannot grow it without limit: past the bound the oldest outcome is dropped,
//! logged, and the stalest news loses, as the Notification queue does.
//!
//! The task stops when leadership does. A sync's `GET` ends at once, because it
//! is read-only and a retry costs nothing. A call that changes something at the
//! Tracker runs to its answer and the batch stops after it: the issue-creating
//! `POST` through storing its link, and a fixed note's comment through its stamp
//! and the close it asks for. Cancelling one of those mid-flight could strand an
//! issue, post the same comment again on the next Report, or leave a fixed issue
//! open, so a stop waits for at most the one request that was in flight.

// Rust guideline compliant 2026-07-21

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::Utc;
use flakeradar_core::model::ReportStatus;
use flakeradar_db::clock::{SharedClock, SharedMonotonic, SystemClock, SystemMonotonic};
use flakeradar_db::processing::ProcessOutcome;
use flakeradar_db::tracker_write_keys;
use sea_orm::DatabaseConnection;
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use crate::BoxFuture;
use crate::queue::BatchQueue;
use crate::settings::Settings;
use crate::telemetry::spans::{self, BackgroundTask, TraceLink};
use crate::trackers::hook::on_report_processed_with;
use crate::trackers::http::Http;
use crate::trackers::registry;
use crate::trackers::sync::SyncPass;
use crate::worker::{LeaderRun, LeaderTask};

/// How many outcomes the queue holds before it drops the oldest.
pub const QUEUE_MAX: usize = 1000;

/// How long a requeued outcome waits before its next try.
///
/// A database that is starting again must not be hammered, and a read that was
/// just denied must not be retried in a tight loop. It uses the default worker
/// poll delay.
const RETRY_DELAY: Duration = flakeradar_core::defaults::WORKER_POLL;

fn guard<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Everything the Tracker task shares with its loop.
struct Shared {
    pool: DatabaseConnection,
    settings: Arc<Settings>,
    http: Http,
    sync_interval: Duration,
    queue: BatchQueue<ProcessOutcome>,
    last_sync: Mutex<Option<f64>>,
    monotonic: SharedMonotonic,
    clock: SharedClock,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackerShared")
            .field("sync_interval", &self.sync_interval)
            .finish_non_exhaustive()
    }
}

impl Shared {
    fn seconds_until_sync(&self) -> Option<f64> {
        let last = (*guard(&self.last_sync))?;
        let elapsed = self.monotonic.now() - last;
        let interval = self.sync_interval.as_secs_f64();
        (elapsed < interval).then_some(interval - elapsed)
    }

    fn push(&self, outcome: ProcessOutcome) {
        if self.queue.push(outcome).is_some() {
            tracing::warn!(
                name: "tracker.queue.dropped",
                dropped = self.queue.dropped(),
                "Tracker queue full; dropped the oldest outcome"
            );
            crate::telemetry::metrics::dropped(crate::telemetry::metrics::DroppedQueue::Filing);
        }
    }

    async fn load(&self) -> Option<Vec<registry::LoadedTracker>> {
        for attempt in 0..2 {
            match registry::load(&self.pool, &self.settings.totp_keys, &self.http).await {
                Ok(loaded) => return Some(loaded),
                Err(error) if attempt == 0 => {
                    tracing::warn!(
                        name: "tracker.registry_unreadable",
                        error = %error,
                        "Tracker batch could not load its Trackers; retrying once"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        name: "tracker.registry_unreadable",
                        error = %error,
                        "Tracker batch could not load its Trackers"
                    );
                }
            }
        }
        None
    }

    /// Files one outcome, answering `false` when the registry could not be read
    /// and the outcome went back on the queue.
    async fn file(&self, outcome: ProcessOutcome, stop: &CancellationToken) -> bool {
        if outcome.status != ReportStatus::Processed {
            return true;
        }
        if stop.is_cancelled() {
            self.push(outcome);
            return false;
        }
        let Some(loaded) = self.load().await else {
            tracing::warn!(
                name: "tracker.registry_requeued",
                "Tracker filing requeued the outcome after its registry could not be read"
            );
            self.push(outcome);
            return false;
        };
        if stop.is_cancelled() {
            self.push(outcome);
            return false;
        }
        if !loaded
            .iter()
            .any(|tracker| tracker.tracker.enabled && tracker.ready().is_some())
        {
            return true;
        }
        let links: Vec<TraceLink> = outcome
            .trace
            .as_deref()
            .and_then(spans::link)
            .into_iter()
            .collect();
        let span = spans::background(BackgroundTask::Filing, &links);
        if let Some(repo) = outcome.repo.as_deref() {
            spans::name_span(&span, repo, outcome.project.as_deref());
        }
        async {
            if stop.is_cancelled() {
                self.push(outcome);
                return false;
            }
            let completed = on_report_processed_with(
                &self.pool,
                &outcome,
                &self.settings,
                &loaded,
                &self.clock,
                stop,
            )
            .await;
            if completed {
                true
            } else {
                self.push(outcome);
                false
            }
        }
        .instrument(span)
        .await
    }

    /// Queues one outcome for the Tests and Jobs a stopped filing left pending.
    ///
    /// A process that stopped between candidates leaves their pending create
    /// rows in `tracker_write_keys`, so the next leader, in this process or
    /// another one, files them once.
    async fn recover_pending_creates(&self) {
        let now = self.clock.now().with_timezone(&Utc);
        let targets = match tracker_write_keys::pending_creates(&self.pool, now).await {
            Ok(targets) => targets,
            Err(error) => {
                tracing::warn!(
                    name: "tracker.filing.pending_creates_unreadable",
                    error = %error,
                    "Tracker filing could not read its pending creates"
                );
                return;
            }
        };
        if targets.is_empty() {
            return;
        }
        let mut touched_test_ids = Vec::new();
        let mut touched_job_ids = Vec::new();
        for target in targets {
            match target.entity {
                flakeradar_core::model::EntityKind::Test => touched_test_ids.push(target.entity_id),
                flakeradar_core::model::EntityKind::Job => touched_job_ids.push(target.entity_id),
            }
        }
        touched_test_ids.sort_unstable();
        touched_job_ids.sort_unstable();
        self.push(ProcessOutcome {
            report_id: 0,
            status: ReportStatus::Processed,
            run_id: None,
            counts: None,
            touched_test_ids,
            error: None,
            touched_job_ids,
            tier_changes: Vec::new(),
            retry_count: 0,
            trace: None,
            repo: None,
            project: None,
        });
    }

    /// Starts a sync pass, or stamps the interval when the registry cannot be read.
    async fn begin_sync(&self) -> Option<SyncPass> {
        let Some(loaded) = self.load().await else {
            // A failed read still counts as this interval's attempt, so a broken
            // database is retried once per interval rather than in a tight loop.
            *guard(&self.last_sync) = Some(self.monotonic.now());
            return None;
        };
        Some(SyncPass::start(&self.pool, &self.settings, &loaded).await)
    }

    /// Runs one slice of `pass` and drains the queue before the next slice.
    async fn advance_sync(&self, pass: &mut SyncPass, stop: &CancellationToken) -> bool {
        let pending = pass
            .slice(
                &self.pool,
                &self.settings,
                &self.clock,
                &self.monotonic,
                stop,
            )
            .await;
        // A slice yields to queued filings: drain what is waiting now before
        // the next slice continues this pass. A requeued outcome stays queued
        // for the main loop, never in a tight retry here.
        while !stop.is_cancelled() {
            let Some(outcome) = self.queue.pop() else {
                break;
            };
            if !self.file(outcome, stop).await {
                break;
            }
            self.queue.finish();
        }
        if !pending {
            // The next sync is one interval after the whole pass finishes. Marking
            // the start or each slice would make a long pass run back to back.
            *guard(&self.last_sync) = Some(self.monotonic.now());
        }
        pending
    }

    async fn next_outcome(
        &self,
        seconds: f64,
        cancel: &CancellationToken,
    ) -> Option<ProcessOutcome> {
        let delay = Duration::try_from_secs_f64(seconds.max(0.0)).unwrap_or_default();
        loop {
            let notified = self.queue.notified();
            if let Some(outcome) = self.queue.pop() {
                return Some(outcome);
            }
            tokio::select! {
                () = cancel.cancelled() => return None,
                () = tokio::time::sleep(delay) => return None,
                () = notified => {}
            }
        }
    }

    async fn run(&self, cancel: &CancellationToken) {
        self.recover_pending_creates().await;
        let mut pass: Option<(SyncPass, tracing::Span)> = None;
        while !cancel.is_cancelled() {
            if pass.is_none() {
                match self.seconds_until_sync() {
                    None => {
                        let span = spans::background(BackgroundTask::IssueSync, &[]);
                        let started = async { self.begin_sync().await }
                            .instrument(span.clone())
                            .await;
                        pass = started.map(|current| (current, span));
                        if pass.is_none() {
                            continue;
                        }
                    }
                    Some(seconds) => {
                        if let Some(outcome) = self.next_outcome(seconds, cancel).await {
                            if self.file(outcome, cancel).await {
                                self.queue.finish();
                            } else {
                                tokio::select! {
                                    () = cancel.cancelled() => {}
                                    () = tokio::time::sleep(RETRY_DELAY) => {}
                                }
                            }
                        }
                        continue;
                    }
                }
            }
            if let Some((current, span)) = pass.as_mut() {
                let pending = async { self.advance_sync(current, cancel).await }
                    .instrument(span.clone())
                    .await;
                if !pending {
                    pass = None;
                }
            }
        }
    }
}

/// The leader-only Tracker task.
pub struct TrackerWorker {
    shared: Arc<Shared>,
    run: LeaderRun,
}

impl std::fmt::Debug for TrackerWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackerWorker")
            .field("shared", &self.shared)
            .field("running", &self.run.is_running())
            .finish_non_exhaustive()
    }
}

impl TrackerWorker {
    /// A task over `pool`, with the shared HTTP client and settings.
    #[must_use]
    pub fn new(
        pool: DatabaseConnection,
        settings: Arc<Settings>,
        http: Http,
        sync_interval: Duration,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                pool,
                settings,
                http,
                sync_interval,
                queue: BatchQueue::new(QUEUE_MAX),
                last_sync: Mutex::new(None),
                monotonic: Arc::new(SystemMonotonic::new()),
                clock: Arc::new(SystemClock),
            }),
            run: LeaderRun::new(),
        }
    }

    /// Reads the sync interval from `monotonic` instead of the real clock.
    #[must_use]
    pub fn with_monotonic(mut self, monotonic: SharedMonotonic) -> Self {
        if let Some(shared) = Arc::get_mut(&mut self.shared) {
            shared.monotonic = monotonic;
        }
        self
    }

    /// Reads the instant it stamps a checked link with from `clock`.
    #[must_use]
    pub fn with_clock(mut self, clock: SharedClock) -> Self {
        if let Some(shared) = Arc::get_mut(&mut self.shared) {
            shared.clock = clock;
        }
        self
    }

    /// The queue the task drains.
    #[must_use]
    pub fn queue(&self) -> &BatchQueue<ProcessOutcome> {
        &self.shared.queue
    }
}

impl LeaderTask for TrackerWorker {
    fn name(&self) -> &'static str {
        "Trackers"
    }

    fn start(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let shared = Arc::clone(&self.shared);
            self.run
                .start(move |cancel| async move { shared.run(&cancel).await })
                .await;
        })
    }

    fn stop(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async move { self.run.stop().await })
    }

    fn enqueue(&self, outcome: &ProcessOutcome) -> anyhow::Result<()> {
        self.shared.push(outcome.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use flakeradar_core::model::ReportStatus;
    use flakeradar_db::processing::ProcessOutcome;
    use flakeradar_test_support::{CapturedLog, TestDb};
    use sea_orm::ConnectionTrait as _;
    use tokio_util::sync::CancellationToken;

    use super::TrackerWorker;
    use crate::settings::Settings;
    use crate::trackers::http::Http;
    use crate::trackers::sync::SyncPass;

    fn an_outcome() -> ProcessOutcome {
        ProcessOutcome {
            report_id: 1,
            status: ReportStatus::Processed,
            run_id: Some(1),
            counts: None,
            touched_test_ids: Vec::new(),
            error: None,
            touched_job_ids: Vec::new(),
            tier_changes: Vec::new(),
            retry_count: 0,
            trace: None,
            repo: None,
            project: None,
        }
    }

    const TEST_KEY: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";

    fn settings() -> Settings {
        let map = std::iter::once(("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        Settings::from_map(&map).expect("the test settings are valid")
    }

    #[tokio::test]
    async fn an_outcome_reaching_a_cancelled_file_is_requeued_without_filing() {
        let db = TestDb::new().await.expect("a test database");
        let worker = TrackerWorker::new(
            db.connection().clone(),
            Arc::new(settings()),
            Http::new().expect("http"),
            Duration::from_secs(3600),
        );
        let stop = CancellationToken::new();
        stop.cancel();
        assert!(!worker.shared.file(an_outcome(), &stop).await);
        assert_eq!(worker.queue().len(), 1);
    }

    #[tokio::test]
    async fn a_broken_registry_during_a_drain_requeues_once_and_stops() {
        let db = TestDb::new().await.expect("a test database");
        db.connection()
            .execute_unprepared("ALTER TABLE trackers RENAME TO trackers_hidden")
            .await
            .expect("the table is hidden");
        let settings = settings();
        let worker = TrackerWorker::new(
            db.connection().clone(),
            Arc::new(settings.clone()),
            Http::new().expect("http"),
            Duration::from_secs(3600),
        );
        worker.shared.push(an_outcome());
        let mut pass = SyncPass::start(db.connection(), &settings, &[]).await;
        let stop = CancellationToken::new();
        assert!(!worker.shared.advance_sync(&mut pass, &stop).await);
        assert_eq!(worker.queue().len(), 1);
    }

    #[tokio::test]
    async fn an_unreadable_pending_create_read_leaves_the_queue_empty() {
        let db = TestDb::new().await.expect("a test database");
        db.connection()
            .execute_unprepared(
                "ALTER TABLE tracker_write_keys RENAME TO tracker_write_keys_hidden",
            )
            .await
            .expect("the table is hidden");
        let worker = TrackerWorker::new(
            db.connection().clone(),
            Arc::new(settings()),
            Http::new().expect("http"),
            Duration::from_secs(3600),
        );
        let ((), logged) = CapturedLog::during_call(async {
            worker.shared.recover_pending_creates().await;
        })
        .await;
        assert!(worker.queue().is_empty());
        assert!(
            logged.contains("could not read its pending creates"),
            "{logged}"
        );
        worker.shared.recover_pending_creates().await;
        assert!(
            worker.queue().is_empty(),
            "a repeated unreadable read still queues nothing"
        );
    }

    #[tokio::test]
    async fn an_outcome_that_is_not_processed_files_nothing() {
        let db = TestDb::new().await.expect("a test database");
        db.connection()
            .execute_unprepared("ALTER TABLE trackers RENAME TO trackers_hidden")
            .await
            .expect("the table is hidden");
        let worker = TrackerWorker::new(
            db.connection().clone(),
            Arc::new(settings()),
            Http::new().expect("http"),
            Duration::from_secs(3600),
        );
        let mut outcome = an_outcome();
        outcome.status = ReportStatus::Pending;
        assert!(worker.shared.file(outcome, &CancellationToken::new()).await);
        assert!(worker.queue().is_empty());
    }
}
