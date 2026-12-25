//! The Report processor: one elected process drains the queue, prunes and stops cleanly.
//!
//! Every server process runs one [`ReportWorker`], and only the holder of the
//! Report processor advisory lock leads (ADR 0002: scoring depends on Execution
//! order, so exactly one processor runs). The others stay on standby and take
//! over when the leader stops or its connection dies.
//!
//! The loop claims one Report at a time, prunes at most once per interval, and
//! hands each outcome to the [`LeaderTask`]s that need it — the Tracker and
//! Webhook work — without waiting for their I/O. Hands over are
//! non-blocking, so a slow or hanging external call cannot stop processing. When
//! leadership ends, the leader tasks stop *before* the lock is released, so a
//! replacement leader never sees the lock free while this process still has an
//! issue POST in flight.
//!
//! Everything the loop reads from the outside — the processor, the prune, the
//! waits, the monotonic clock and the lock session — is a trait this module
//! takes, so a test drives the loop without a clock or a real interval.

// Rust guideline compliant 2026-07-21

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use flakeradar_core::model::ReportStatus;
use flakeradar_db::{
    DATABASE_APPLICATION_NAME, DbError, WORKER_LOCK_KEY, clock::SharedMonotonic,
    clock::SystemMonotonic, entities::reports, processing::ProcessAttempt,
    processing::ProcessOutcome, processing::ProcessingSettings, processing::ProcessingTrace,
    processing::process_next_attempt, processor_lock_holder, retention::PruneResult,
    retention::RetentionSettings, retention::run_prune,
};
use sea_orm::DatabaseConnection;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use crate::BoxFuture;
use crate::settings::Settings;

mod leader_task;
mod lock;

#[doc(inline)]
pub use leader_task::{LeaderRun, LeaderTask, until_stopped};
#[doc(inline)]
pub use lock::{AdvisoryLock, LockSession};

/// Claims and processes the next pending Report.
///
/// The loop holds [`DatabaseProcessor`]; a test substitutes its own to reach the
/// loop's error and backoff paths without a database that fails on cue.
pub trait ReportProcessor: fmt::Debug + Send + Sync {
    /// Processes the oldest pending Report, or returns `None` when none is available.
    ///
    /// `None` means either the queue is empty or another processing
    /// transaction holds the processing lock and this leader waits.
    fn process_next(
        &self,
        pool: DatabaseConnection,
        settings: ProcessingSettings,
    ) -> BoxFuture<'static, Result<Option<ProcessOutcome>, DbError>>;
}

/// The real processor: [`flakeradar_db::processing::process_next_attempt`].
#[derive(Debug, Default)]
pub struct DatabaseProcessor {
    /// Whether the last poll deferred to another processing transaction.
    deferred: Arc<AtomicBool>,
}

/// The processing span of one claimed Report, with its trace context.
fn report_trace(report: &reports::Model, queue_wait: Duration) -> ProcessingTrace {
    let span = crate::telemetry::spans::report(
        report.id,
        &report.kind,
        queue_wait,
        report.trace_context.as_deref(),
    );
    let traceparent = crate::telemetry::spans::traceparent_of(&span);
    ProcessingTrace { span, traceparent }
}

impl ReportProcessor for DatabaseProcessor {
    fn process_next(
        &self,
        pool: DatabaseConnection,
        settings: ProcessingSettings,
    ) -> BoxFuture<'static, Result<Option<ProcessOutcome>, DbError>> {
        let deferred = Arc::clone(&self.deferred);
        Box::pin(async move {
            let settings = ProcessingSettings {
                report_span: report_trace,
                ..settings
            };
            match process_next_attempt(&pool, &settings).await {
                Ok(ProcessAttempt::Outcome(outcome)) => {
                    deferred.store(false, Ordering::SeqCst);
                    Ok(Some(*outcome))
                }
                Ok(ProcessAttempt::Empty) => {
                    deferred.store(false, Ordering::SeqCst);
                    Ok(None)
                }
                Ok(ProcessAttempt::Deferred) => {
                    if !deferred.swap(true, Ordering::SeqCst) {
                        tracing::warn!(
                            name: "worker.processor.deferred",
                            "another Report-processing transaction holds the processing lock. This leader waits",
                        );
                    }
                    Ok(None)
                }
                Err(error) => {
                    deferred.store(false, Ordering::SeqCst);
                    Err(error)
                }
            }
        })
    }
}

/// The retention run the leader repeats once per interval.
pub trait Pruner: fmt::Debug + Send + Sync {
    /// Prunes one time-budgeted run of the expired backlog.
    fn prune(&self, pool: DatabaseConnection) -> BoxFuture<'static, Result<PruneResult, DbError>>;
}

/// The real retention run: [`flakeradar_db::retention::run_prune`] with these settings.
#[derive(Debug)]
pub struct RetentionPrune {
    retention: RetentionSettings,
    processing: ProcessingSettings,
    monotonic: SharedMonotonic,
}

impl RetentionPrune {
    /// A prune run with the settings the server was configured with.
    #[must_use]
    pub fn new(retention: RetentionSettings, processing: ProcessingSettings) -> Self {
        Self {
            retention,
            processing,
            monotonic: Arc::new(SystemMonotonic::new()),
        }
    }
}

impl Pruner for RetentionPrune {
    fn prune(&self, pool: DatabaseConnection) -> BoxFuture<'static, Result<PruneResult, DbError>> {
        let retention = self.retention;
        let processing = self.processing.clone();
        let monotonic = Arc::clone(&self.monotonic);
        Box::pin(async move { run_prune(&pool, &retention, &processing, monotonic.as_ref()).await })
    }
}

/// How the loop waits, so a test never spends real time on an interval.
pub trait Waiter: fmt::Debug + Send + Sync {
    /// Resolves after `delay`, unless the worker is cancelled first.
    fn wait(&self, delay: Duration) -> BoxFuture<'_, ()>;
}

/// The real wait: [`tokio::time::sleep`], which `tokio::time::pause` controls.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioWaiter;

impl Waiter for TokioWaiter {
    fn wait(&self, delay: Duration) -> BoxFuture<'_, ()> {
        Box::pin(tokio::time::sleep(delay))
    }
}

/// How long a standby replica waits before it asks for the lock again.
///
/// A standby's whole loop is one `pg_try_advisory_lock`, run on every replica
/// that is not the leader, so five seconds keeps that query off the database's
/// hot path while still handing a lost leadership over within one poll. Raising
/// it delays every takeover by that much, and a Report waits in the queue for
/// the whole delay; lowering it puts an idle write to `pg_locks` on every
/// standby several times a second.
const STANDBY_WAIT: Duration = Duration::from_secs(5);

/// How long a foreign session may hold the processor lock before the worker warns.
///
/// The lock holder is read from `pg_stat_activity` only after this time, so a
/// brief overlap during a redeploy or a session teardown does not warn. Raising
/// it delays the warning for a lock that a non-FlakeRadar session holds and
/// Reports stay pending; lowering it warns about a holder that may already be
/// releasing the lock.
pub const FOREIGN_LOCK_WARNING_AFTER: Duration = Duration::from_secs(60);

/// What the worker has seen of a processor lock held by another session.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct LockWatch {
    /// The monotonic second this worker first saw the lock held by another session.
    held_since: Option<f64>,
    /// Whether the foreign-holder warning for this outage was logged.
    warned: bool,
}

/// What a holder lookup found.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LockProbe {
    /// The query failed.
    Failed,
    /// No session holds the lock, or a FlakeRadar replica holds it.
    NotForeign,
    /// A session whose application name is not FlakeRadar holds the lock.
    Foreign(String),
}

/// What one lookup does to the lock watch and the log.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WatchAction {
    /// Nothing changes and nothing is logged.
    Nothing,
    /// Log the one warning for this foreign outage.
    Warn(String),
    /// Log the one end of a warned outage.
    Ended,
}

/// The longest wait between the retries of one Report.
///
/// A Report requeued for a retry waits `poll * 2^retry_count`, so the wait grows
/// with each failure; this ceiling stops that growth at 30 seconds, which keeps
/// the last of `max_report_retries` retries inside a few minutes. Removing it
/// would let a long database outage space one Report's retries hours apart;
/// lowering it makes a still-failing Report spend its retries before the
/// database is back.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// The loop's intervals, so no test depends on a real one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerSettings {
    /// How long the leader waits before asking for another Report.
    pub poll: Duration,
    /// How long a standby replica waits before trying the lock again.
    pub standby: Duration,
    /// How long the leader waits between retention runs.
    pub prune_interval: Duration,
    /// The ceiling for the wait after a Report was requeued for a retry.
    pub max_backoff: Duration,
}

impl WorkerSettings {
    /// The configured poll and prune intervals with the two fixed waits.
    #[must_use]
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            poll: settings.worker_poll,
            standby: STANDBY_WAIT,
            prune_interval: settings.prune_interval,
            max_backoff: MAX_BACKOFF,
        }
    }
}

/// The single elected Report processor of one server process.
///
/// [`ReportWorker::start`] spawns the loop, [`ReportWorker::stop`] cancels it,
/// waits for it and then ends leadership. A worker that never started is
/// stopped without any task to cancel.
pub struct ReportWorker {
    pool: DatabaseConnection,
    lock: Arc<dyn LockSession>,
    processing: ProcessingSettings,
    settings: WorkerSettings,
    processor: Arc<dyn ReportProcessor>,
    pruner: Option<Arc<dyn Pruner>>,
    waiter: Arc<dyn Waiter>,
    monotonic: SharedMonotonic,
    leader_tasks: Vec<Arc<dyn LeaderTask>>,
    leader: AtomicBool,
    lock_watch: Mutex<LockWatch>,
    last_prune: Mutex<Option<f64>>,
    cancel: CancellationToken,
    task: tokio::sync::Mutex<Option<JoinHandle<()>>>,
    /// Signals when the loop `start` spawned has ended, by stop or by panic.
    ended: tokio::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
}

impl fmt::Debug for ReportWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReportWorker")
            .field("settings", &self.settings)
            .field("leader", &self.is_leader())
            .field("leader_tasks", &self.leader_tasks)
            .finish_non_exhaustive()
    }
}

impl ReportWorker {
    /// A worker over `pool` that elects itself through `lock`.
    #[must_use]
    pub fn new(
        pool: DatabaseConnection,
        lock: Arc<dyn LockSession>,
        processing: ProcessingSettings,
        settings: WorkerSettings,
    ) -> Self {
        Self {
            pool,
            lock,
            processing,
            settings,
            processor: Arc::new(DatabaseProcessor::default()),
            pruner: None,
            waiter: Arc::new(TokioWaiter),
            monotonic: Arc::new(SystemMonotonic::new()),
            leader_tasks: Vec::new(),
            leader: AtomicBool::new(false),
            lock_watch: Mutex::new(LockWatch::default()),
            last_prune: Mutex::new(None),
            cancel: CancellationToken::new(),
            task: tokio::sync::Mutex::new(None),
            ended: tokio::sync::Mutex::new(None),
        }
    }

    /// Replaces the claim of the next Report.
    #[must_use]
    pub fn with_processor(mut self, processor: Arc<dyn ReportProcessor>) -> Self {
        self.processor = processor;
        self
    }

    /// Adds the retention run the leader repeats.
    #[must_use]
    pub fn with_pruner(mut self, pruner: Arc<dyn Pruner>) -> Self {
        self.pruner = Some(pruner);
        self
    }

    /// Adds a task that starts and stops with leadership.
    #[must_use]
    pub fn with_leader_task(mut self, task: Arc<dyn LeaderTask>) -> Self {
        self.leader_tasks.push(task);
        self
    }

    /// Replaces the wait, so a test never spends a configured interval.
    #[must_use]
    pub fn with_waiter(mut self, waiter: Arc<dyn Waiter>) -> Self {
        self.waiter = waiter;
        self
    }

    /// Reads the prune interval from `monotonic` instead of the real clock.
    #[must_use]
    pub fn with_monotonic(mut self, monotonic: SharedMonotonic) -> Self {
        self.monotonic = monotonic;
        self
    }

    /// Whether this process currently holds the processor lock.
    #[must_use]
    pub fn is_leader(&self) -> bool {
        self.leader.load(Ordering::SeqCst)
    }

    /// Starts the loop. Starting a running worker is a no-op.
    ///
    /// The worker is handed over rather than borrowed because the loop outlives
    /// the call; keep the other handle to [`ReportWorker::stop`] it.
    pub async fn start(self: Arc<Self>) {
        let worker = Arc::clone(&self);
        let mut task = self.task.lock().await;
        if task.as_ref().is_some_and(|handle| !handle.is_finished()) {
            return;
        }
        // A fresh end signal per run. The loop is awaited on a second task, so a
        // panic inside it is captured by the JoinHandle and still signals an end;
        // that is what lets `serve` turn a dead leader into a process exit.
        let ended = Arc::new(tokio::sync::Notify::new());
        *self.ended.lock().await = Some(Arc::clone(&ended));
        let run = tokio::spawn(async move { worker.run().await });
        let ended_in_loop = Arc::clone(&ended);
        let supervisor = tokio::spawn(async move {
            match run.await {
                Ok(()) => {}
                Err(error) => {
                    // A panic inside `run` is held by the JoinHandle and only
                    // surfaces here, so this line is what an operator sees when
                    // a leader stopped processing without a stop.
                    tracing::error!(
                        name: "worker.processor.panicked",
                        error = %error,
                        "the Report worker loop ended with a panic",
                    );
                }
            }
            ended_in_loop.notify_one();
        });
        *task = Some(supervisor);
    }

    /// Resolves once the loop `start` spawned has ended.
    ///
    /// `serve` selects on this as well as on the shutdown signal, so a loop that
    /// ended before a stop — the panic case — becomes an error and the process
    /// exits. A worker that never started, or whose loop is still going,
    /// resolves nothing.
    pub async fn ended(&self) {
        let notify = {
            let guard = self.ended.lock().await;
            guard.clone()
        };
        if let Some(notify) = notify {
            notify.notified().await;
        } else {
            std::future::pending::<()>().await;
        }
    }

    /// Cancels the loop, waits for it and then ends leadership.
    ///
    /// The wait is the graceful part: the loop checks the token between Reports,
    /// not inside one, so a Report whose processing has started runs on to its
    /// commit and the stop costs at most that one Report. Leadership ends in the
    /// worker's own release step, which stops the leader tasks before it unlocks.
    pub async fn stop(&self) {
        self.cancel.cancel();
        let handle = self.task.lock().await.take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
        self.release().await;
    }

    /// The loop: elect, prove the lock, prune, claim, hand over, wait.
    async fn run(&self) {
        // Consecutive `process_next` failures, so a persistent one backs off up
        // to `max_backoff` instead of claiming the same Report every poll. The
        // count resets as soon as a claim or an empty queue answers.
        let mut consecutive_errors = 0i32;
        while !self.cancel.is_cancelled() {
            if !self.is_leader() {
                match self.lock.try_lock().await {
                    Ok(true) => self.take_leadership().await,
                    Ok(false) => {
                        self.watch_held_lock().await;
                        self.sleep(self.settings.standby).await;
                        continue;
                    }
                    Err(error) => {
                        self.drop_leadership(&error, self.settings.poll).await;
                        continue;
                    }
                }
            }
            // The leader proves its lock is still the session that took it on
            // every loop, on a backlog as well as on an empty queue: a lock
            // connection that died frees the lock for a standby even while
            // Reports keep arriving. Checking only an empty queue would let the
            // two claim the same Report.
            if let Err(error) = self.lock.check().await {
                self.drop_leadership(&error, self.settings.poll).await;
                continue;
            }
            self.maybe_prune().await;
            match self
                .processor
                .process_next(self.pool.clone(), self.processing.clone())
                .await
            {
                Ok(Some(outcome)) => {
                    consecutive_errors = 0;
                    self.deliver(&outcome).await;
                }
                Ok(None) => {
                    consecutive_errors = 0;
                    self.sleep(self.settings.poll).await;
                }
                Err(error) => {
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    self.drop_leadership(&error, self.backoff(consecutive_errors))
                        .await;
                }
            }
        }
    }

    /// Marks this process as the leader and starts every leader task.
    async fn take_leadership(&self) {
        self.end_lock_watch();
        self.leader.store(true, Ordering::SeqCst);
        for task in &self.leader_tasks {
            task.start().await;
        }
        tracing::info!(
            name: "worker.processor.elected",
            "This process is now the Report processor",
        );
    }

    /// Logs the error, ends leadership and waits `wait` before trying again.
    async fn drop_leadership(&self, error: &DbError, wait: Duration) {
        tracing::error!(
            name: "worker.processor.failed",
            error = %error,
            "Report worker error; dropping leadership and retrying",
        );
        self.release().await;
        self.sleep(wait).await;
    }

    /// Hands one outcome to every leader task, then waits out a retry's backoff.
    async fn deliver(&self, outcome: &ProcessOutcome) {
        for task in &self.leader_tasks {
            if let Err(error) = task.enqueue(outcome) {
                let task = task.name();
                let report_id = outcome.report_id;
                tracing::error!(
                    name: "worker.leader_task.enqueue_failed",
                    task,
                    report_id,
                    error = %error,
                    "a leader task failed to take a processed Report",
                );
            }
        }
        if outcome.status == ReportStatus::Pending {
            self.sleep(self.backoff(outcome.retry_count)).await;
        }
    }

    /// The wait after a Report was requeued for a retry: `poll * 2^retry_count`, capped.
    ///
    /// Without the wait, a transiently failed Report is still the oldest pending
    /// one, so claiming again right away would spend the whole retry budget in
    /// milliseconds.
    fn backoff(&self, retry_count: i32) -> Duration {
        let seconds = (self.settings.poll.as_secs_f64() * 2f64.powi(retry_count))
            .min(self.settings.max_backoff.as_secs_f64());
        Duration::from_secs_f64(seconds.max(0.0))
    }

    /// Runs the retention prune, at most once per `prune_interval`.
    ///
    /// The interval is claimed before the run, so a failed prune waits a whole
    /// interval instead of retrying on every poll; it is logged and the loop
    /// carries on.
    async fn maybe_prune(&self) {
        let Some(pruner) = &self.pruner else {
            return;
        };
        let now = self.monotonic.now();
        let last = *self.last_prune();
        if last.is_some_and(|last| now - last < self.settings.prune_interval.as_secs_f64()) {
            return;
        }
        *self.last_prune() = Some(now);
        let span = crate::telemetry::spans::background(
            crate::telemetry::spans::BackgroundTask::Prune,
            &[],
        );
        if let Err(error) = pruner
            .prune(self.pool.clone())
            .instrument(span.clone())
            .await
        {
            span.record("error.type", "database");
            tracing::error!(
                name: "worker.prune.failed",
                error = %error,
                "Retention prune failed; will retry next interval",
            );
        }
    }

    /// Watches a lock held by another session and warns once per foreign outage.
    ///
    /// The first time the lock is seen taken, the wait starts. Once the threshold
    /// passes the holder is read from `pg_stat_activity`: another FlakeRadar
    /// replica is a working leader and resets the wait, while any other session
    /// is named in one warning. A failed holder lookup before the warning resets
    /// the wait; after the warning it keeps the warning, so a lookup error never
    /// repeats the warning or hides the end of the outage.
    async fn watch_held_lock(&self) {
        let now = self.monotonic.now();
        {
            let mut watch = self
                .lock_watch
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match watch.held_since {
                None => {
                    watch.held_since = Some(now);
                    return;
                }
                Some(since)
                    if !watch.warned && now - since < FOREIGN_LOCK_WARNING_AFTER.as_secs_f64() =>
                {
                    return;
                }
                Some(_) => {}
            }
        }
        let probe = classify_holder(processor_lock_holder(&self.pool, WORKER_LOCK_KEY).await);
        let action = {
            let mut watch = self
                .lock_watch
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            apply_lock_probe(&mut watch, probe)
        };
        match action {
            WatchAction::Nothing => {}
            WatchAction::Warn(application_name) => {
                tracing::warn!(name: "worker.processor.foreign_lock", application_name = ?application_name, seconds = FOREIGN_LOCK_WARNING_AFTER.as_secs(), "a database session that is not FlakeRadar holds the Report processor lock");
            }
            WatchAction::Ended => {
                tracing::info!(name: "worker.processor.foreign_lock_ended", "the Report processor lock outage ended");
            }
        }
    }

    /// Clears the foreign-lock watch and logs the end of the outage once.
    fn end_lock_watch(&self) {
        let warned = {
            let mut watch = self
                .lock_watch
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            reset_lock_watch(&mut watch)
        };
        if warned {
            tracing::info!(name: "worker.processor.foreign_lock_ended", "the Report processor lock outage ended");
        }
    }

    /// Ends leadership: the leader tasks stop first, then the lock is given up.
    ///
    /// The order matters. Unlocking while a leader task still has a call in
    /// flight would let a replacement leader take the lock and file the same
    /// issue twice. A task that cannot stop is logged, and the lock is released
    /// anyway rather than held by a process that no longer processes.
    async fn release(&self) {
        for task in &self.leader_tasks {
            if let Err(error) = task.stop().await {
                let task = task.name();
                tracing::error!(
                    name: "worker.leader_task.stop_failed",
                    task,
                    error = %error,
                    "a leader task failed to stop; the lock is released anyway",
                );
            }
        }
        self.leader.store(false, Ordering::SeqCst);
        if let Err(error) = self.lock.unlock().await {
            // The server already dropped the session lock with the connection.
            tracing::warn!(
                name: "worker.leadership.lock_lost",
                error = %error,
                "the lock connection is broken; it has been dropped",
            );
        }
    }

    /// Waits `delay`, or returns early when the worker is cancelled.
    async fn sleep(&self, delay: Duration) {
        tokio::select! {
            () = self.waiter.wait(delay) => {}
            () = self.cancel.cancelled() => {}
        }
    }

    /// The last prune time, tolerating a panic in another task that held the lock.
    fn last_prune(&self) -> MutexGuard<'_, Option<f64>> {
        self.last_prune
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Classifies what the holder lookup answered.
fn classify_holder(result: Result<Option<String>, DbError>) -> LockProbe {
    match result {
        Ok(Some(name)) if name != DATABASE_APPLICATION_NAME => LockProbe::Foreign(name),
        Ok(_) => LockProbe::NotForeign,
        Err(_) => LockProbe::Failed,
    }
}

/// Applies one holder probe to the watch and says what to log.
fn apply_lock_probe(watch: &mut LockWatch, probe: LockProbe) -> WatchAction {
    match probe {
        LockProbe::Failed => {
            if !watch.warned {
                *watch = LockWatch::default();
            }
            WatchAction::Nothing
        }
        LockProbe::NotForeign => {
            if reset_lock_watch(watch) {
                WatchAction::Ended
            } else {
                WatchAction::Nothing
            }
        }
        LockProbe::Foreign(name) => {
            if watch.warned {
                WatchAction::Nothing
            } else {
                watch.warned = true;
                WatchAction::Warn(name)
            }
        }
    }
}

/// Clears the watch, answering whether it had warned about a foreign holder.
fn reset_lock_watch(watch: &mut LockWatch) -> bool {
    let warned = watch.warned;
    *watch = LockWatch::default();
    warned
}

#[cfg(test)]
mod tests {
    //! The lock watch's transitions need no database.

    use flakeradar_db::DbError;

    use super::{LockProbe, LockWatch, WatchAction, apply_lock_probe, classify_holder};

    #[test]
    fn a_foreign_holder_warns_once_and_a_free_or_flakeradar_lock_ends_the_watch() {
        let mut watch = LockWatch::default();
        assert_eq!(
            apply_lock_probe(&mut watch, LockProbe::Foreign("dba".to_owned())),
            WatchAction::Warn("dba".to_owned())
        );
        assert!(watch.warned);
        assert_eq!(
            apply_lock_probe(&mut watch, LockProbe::Foreign("dba".to_owned())),
            WatchAction::Nothing
        );
        assert_eq!(
            apply_lock_probe(&mut watch, LockProbe::NotForeign),
            WatchAction::Ended
        );
        assert_eq!(watch, LockWatch::default());
        assert_eq!(
            apply_lock_probe(&mut watch, LockProbe::NotForeign),
            WatchAction::Nothing
        );
    }

    #[test]
    fn a_failed_lookup_resets_only_before_the_warning() {
        let mut watch = LockWatch {
            held_since: Some(0.0),
            warned: false,
        };
        assert_eq!(
            apply_lock_probe(&mut watch, LockProbe::Failed),
            WatchAction::Nothing
        );
        assert_eq!(watch, LockWatch::default());

        watch.held_since = Some(61.0);
        assert_eq!(
            apply_lock_probe(&mut watch, LockProbe::Foreign("dba".to_owned())),
            WatchAction::Warn("dba".to_owned())
        );
        assert_eq!(
            apply_lock_probe(&mut watch, LockProbe::Failed),
            WatchAction::Nothing
        );
        assert!(watch.warned, "a failed lookup keeps the warning");
        assert_eq!(watch.held_since, Some(61.0));
        assert_eq!(
            apply_lock_probe(&mut watch, LockProbe::Foreign("dba".to_owned())),
            WatchAction::Nothing
        );
        assert_eq!(
            apply_lock_probe(&mut watch, LockProbe::NotForeign),
            WatchAction::Ended
        );
    }

    #[test]
    fn a_holder_answer_is_classified_for_every_shape() {
        assert_eq!(classify_holder(Ok(None)), LockProbe::NotForeign);
        assert_eq!(
            classify_holder(Ok(Some("flakeradar".to_owned()))),
            LockProbe::NotForeign
        );
        assert_eq!(
            classify_holder(Ok(Some("dba-console".to_owned()))),
            LockProbe::Foreign("dba-console".to_owned())
        );
        assert_eq!(
            classify_holder(Err(DbError::Database(sea_orm::DbErr::Custom(
                "the lookup failed".to_owned()
            )))),
            LockProbe::Failed
        );
    }
}
