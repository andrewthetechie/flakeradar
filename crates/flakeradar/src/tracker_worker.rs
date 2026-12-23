//! The leader-only Tracker task: files issues and re-arms closed links.
//!
//! Every outgoing Tracker call runs here, never in the processor loop. The task
//! drains the queue and runs the issue-state sync once per interval, the first
//! time at start-up. Each pass reloads its Trackers from the database, so admin
//! changes apply without a restart.

// Rust guideline compliant 2026-07-21

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use flakeradar_db::clock::{SharedClock, SharedMonotonic, SystemClock, SystemMonotonic};
use flakeradar_db::processing::ProcessOutcome;
use sea_orm::DatabaseConnection;
use tokio_util::sync::CancellationToken;

use crate::BoxFuture;
use crate::queue::BatchQueue;
use crate::settings::Settings;
use crate::trackers::hook::on_report_processed_with;
use crate::trackers::http::Http;
use crate::trackers::registry;
use crate::trackers::sync::sync_closed_issues_for_clients;
use crate::worker::{LeaderRun, LeaderTask};

/// How many outcomes the queue holds before it drops the oldest.
pub const QUEUE_MAX: usize = 1000;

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
        let last = *guard(&self.last_sync);
        let elapsed = self.monotonic.now() - last?;
        let interval = self.sync_interval.as_secs_f64();
        (elapsed < interval).then_some(interval - elapsed)
    }

    fn push(&self, outcome: ProcessOutcome) {
        if self.queue.push(outcome).is_some() {
            tracing::warn!(
                name: "github.queue.dropped",
                dropped = self.queue.dropped(),
                "Tracker queue full; dropped the oldest outcome"
            );
        }
    }

    async fn load(&self) -> Option<Vec<registry::LoadedTracker>> {
        for attempt in 0..2 {
            match registry::load(&self.pool, &self.settings.totp_keys, &self.http).await {
                Ok(loaded) => return Some(loaded),
                Err(error) if attempt == 0 => {
                    tracing::warn!(
                        name: "github.registry_unreadable",
                        error = %error,
                        "Tracker batch could not load its Trackers; retrying once"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        name: "github.registry_unreadable",
                        error = %error,
                        "Tracker batch could not load its Trackers"
                    );
                }
            }
        }
        None
    }

    async fn file(&self, outcome: ProcessOutcome, stop: &CancellationToken) {
        let Some(loaded) = self.load().await else {
            tracing::warn!(
                name: "github.registry_requeued",
                "Tracker filing requeued the outcome after its registry could not be read"
            );
            self.push(outcome);
            return;
        };
        on_report_processed_with(
            &self.pool,
            &outcome,
            &self.settings,
            &loaded,
            &self.clock,
            stop,
        )
        .await;
    }

    async fn sync(&self, stop: &CancellationToken) {
        let Some(loaded) = self.load().await else {
            // A failed read still counts as this interval's attempt, so a broken
            // database is retried once per interval rather than in a tight loop.
            *guard(&self.last_sync) = Some(self.monotonic.now());
            return;
        };
        sync_closed_issues_for_clients(&self.pool, &self.settings, &loaded, &self.clock, stop)
            .await;
        // The next sync is one interval after this pass finishes. Marking the
        // start would make a pass that takes longer than the interval run back to
        // back and starve queued filings.
        *guard(&self.last_sync) = Some(self.monotonic.now());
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
        while !cancel.is_cancelled() {
            match self.seconds_until_sync() {
                None => self.sync(cancel).await,
                Some(seconds) => {
                    if let Some(outcome) = self.next_outcome(seconds, cancel).await {
                        self.file(outcome, cancel).await;
                        self.queue.finish();
                    }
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
