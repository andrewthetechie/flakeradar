//! The Report worker: election, the loop, the hooks and the release order.
//!
//! Each test owns a database and states the intervals it runs on, so nothing
//! here waits for a real one. The worker's own seams — the processor, the prune,
//! the wait, the monotonic clock and the lock session — are the test doubles.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when the worker does not lead, process or release, \
              and one stages a leader task whose loop panics"
)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, FixedOffset};
use flakeradar::BoxFuture;
use flakeradar::webhooks::WebhookWorker;
use flakeradar::worker::{
    AdvisoryLock, DatabaseProcessor, LeaderRun, LockSession, Pruner, ReportProcessor, ReportWorker,
    Waiter, WorkerSettings,
};
use flakeradar_core::model::ReportStatus;
use flakeradar_core::notify::WebhookFormat;
use flakeradar_db::entities::{projects, reports};
use flakeradar_db::{
    DATABASE_APPLICATION_NAME, DbError, DbSettings, PROCESSING_LOCK_KEY, WORKER_LOCK_KEY,
    clock::MonotonicClock, processing::ProcessOutcome, processing::ProcessingSettings,
};
use flakeradar_test_support::{
    CapturedLog, CountingLock, CountingPruner, FailingLock, FailingOnceProcessor,
    FailingUnlockLock, FixedClock, GateWaiter, ManualMonotonic, RecordingTask, RecordingWaiter,
    ScriptedProcessor, StopProbe, TestDb, database_name, end_session, lock_holder, lock_is_free,
    make_junit, make_project, make_report, set_connections_allowed, terminate_lock_session,
    wait_until,
};
use sea_orm::{
    ConnectionTrait as _, DatabaseConnection, DbBackend, EntityTrait, QueryOrder as _, Statement,
};
use serde_json::Value as Json;
use tokio::sync::{Notify, Semaphore};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A fixed instant, so every stored timestamp is deterministic.
fn at() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-10-20T09:00:00+00:00").expect("a fixed instant")
}

/// The processor settings on the shipped defaults, with a stopped clock.
fn processing() -> ProcessingSettings {
    ProcessingSettings {
        clock: Arc::new(FixedClock::new(at())),
        ..ProcessingSettings::default()
    }
}

/// Intervals a test runs on: short enough to observe, never asserted on.
fn fast() -> WorkerSettings {
    WorkerSettings {
        poll: Duration::from_millis(1),
        standby: Duration::from_millis(1),
        prune_interval: Duration::from_secs(3600),
        max_backoff: Duration::from_secs(30),
    }
}

/// A worker over `db` that elects itself through `lock`.
fn worker(db: &TestDb, lock: Arc<dyn LockSession>, settings: WorkerSettings) -> ReportWorker {
    ReportWorker::new(db.connection().clone(), lock, processing(), settings)
}

/// The real advisory lock over `db`'s database.
fn lock(db: &TestDb) -> Arc<AdvisoryLock> {
    Arc::new(AdvisoryLock::new(db.url(), DbSettings::default()))
}

/// A second handle to a lock double as the trait object the worker takes.
fn shared_lock<T: LockSession + 'static>(lock: &Arc<T>) -> Arc<dyn LockSession> {
    let shared: Arc<T> = Arc::clone(lock);
    shared
}

/// A second handle to a prune double as the trait object the worker takes.
fn shared_pruner<T: Pruner + 'static>(pruner: &Arc<T>) -> Arc<dyn Pruner> {
    let shared: Arc<T> = Arc::clone(pruner);
    shared
}

/// A second handle to a processor double as the trait object the worker takes.
fn shared_processor<T: ReportProcessor + 'static>(processor: &Arc<T>) -> Arc<dyn ReportProcessor> {
    let shared: Arc<T> = Arc::clone(processor);
    shared
}

/// A second handle to a monotonic clock double the worker can carry.
fn shared_monotonic<T: MonotonicClock + 'static>(monotonic: &Arc<T>) -> Arc<dyn MonotonicClock> {
    let shared: Arc<T> = Arc::clone(monotonic);
    shared
}

/// A second handle to a waiter double as the trait object the worker takes.
fn shared_waiter<T: Waiter + 'static>(waiter: &Arc<T>) -> Arc<dyn Waiter> {
    let shared: Arc<T> = Arc::clone(waiter);
    shared
}

/// A real `process_next` wrapped to record that a worker attempted one transaction.
#[derive(Debug)]
struct CountingRealProcessor {
    attempts: Arc<AtomicUsize>,
    processed: Arc<AtomicUsize>,
}

impl ReportProcessor for CountingRealProcessor {
    fn process_next(
        &self,
        pool: DatabaseConnection,
        settings: ProcessingSettings,
    ) -> BoxFuture<'static, Result<Option<ProcessOutcome>, DbError>> {
        let attempts = Arc::clone(&self.attempts);
        let processed = Arc::clone(&self.processed);
        Box::pin(async move {
            let answer = flakeradar_db::processing::process_next(&pool, &settings).await;
            attempts.fetch_add(1, Ordering::SeqCst);
            if matches!(&answer, Ok(Some(outcome)) if outcome.status == ReportStatus::Processed) {
                processed.fetch_add(1, Ordering::SeqCst);
            }
            answer
        })
    }
}

/// A one-connection session with `application_name` set.
async fn session_named(db: &TestDb, name: &str) -> DatabaseConnection {
    let session = flakeradar_db::connect_session(db.url(), DbSettings::default())
        .await
        .expect("a session opens");
    session
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT set_config('application_name', $1, false) AS name",
            [name.into()],
        ))
        .await
        .expect("the application name sets")
        .expect("set_config answers a row");
    session
}

/// Takes session advisory lock `key` on a session of its own.
async fn hold_test_advisory(db: &TestDb, key: i64) -> DatabaseConnection {
    let session = flakeradar_db::connect_session(db.url(), DbSettings::default())
        .await
        .expect("the holder session opens");
    session
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_advisory_lock($1)",
            [key.into()],
        ))
        .await
        .expect("the holder takes the advisory lock");
    session
}

/// Releases advisory lock `key` and closes the session that held it.
async fn release_test_advisory(session: DatabaseConnection, key: i64) {
    session
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_advisory_unlock($1) AS released",
            [key.into()],
        ))
        .await
        .expect("the holder releases the advisory lock")
        .expect("pg_advisory_unlock answers a row");
    session.close().await.expect("the holder session closes");
}

/// Whether the named session waits on advisory lock `key`.
async fn waits_on_advisory(db: &TestDb, app: &str, key: i64) -> bool {
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT count(*)::bigint AS n \
               FROM pg_stat_activity a JOIN pg_locks l ON l.pid = a.pid \
              WHERE a.datname = current_database() \
                AND a.application_name = $1 \
                AND a.wait_event_type = 'Lock' \
                AND l.locktype = 'advisory' AND NOT l.granted \
                AND l.classid = 0 AND l.objid::bigint = $2 AND l.objsubid = 1",
            [app.into(), key.into()],
        ))
        .await
        .expect("the advisory wait query runs")
        .expect("the advisory wait query answers");
    row.try_get::<i64>("", "n").expect("a count") > 0
}

/// The statuses of every Report, ordered by id.
async fn report_statuses(db: &TestDb) -> Vec<String> {
    reports::Entity::find()
        .order_by_asc(reports::Column::Id)
        .all(db.connection())
        .await
        .expect("the Reports read")
        .into_iter()
        .map(|report| report.status)
        .collect()
}

/// Queues one passing JUnit Report for `project` at `sha`.
async fn queue(db: &TestDb, project: &projects::Model, sha: &str) {
    make_report(project, project.repo_id)
        .commit_sha(sha)
        .body(&make_junit(&[("t", "passed")]))
        .create(db)
        .await;
}

/// A Project in `acme/app`, created through the worker's own get-or-create.
async fn project(db: &TestDb) -> projects::Model {
    make_project()
        .repo("acme/app")
        .project("backend")
        .create(db)
        .await
}

#[tokio::test]
async fn a_worker_that_never_started_never_resolves_its_end() {
    let db = TestDb::new().await.expect("a test database");
    let worker = worker(&db, shared_lock(&lock(&db)), fast());
    // `serve` selects on `ended` as well as the shutdown signal, so a loop that
    // never ran must hold that select open rather than end the process.
    tokio::time::timeout(Duration::from_millis(20), worker.ended())
        .await
        .expect_err("a loop that never started resolves nothing");
}

#[tokio::test]
async fn a_loop_that_panics_resolves_the_ended_signal() {
    let db = TestDb::new().await.expect("a test database");
    let worker = Arc::new(
        worker(&db, shared_lock(&lock(&db)), fast()).with_processor(Arc::new(PanickingProcessor)),
    );
    let log = CapturedLog::install();
    Arc::clone(&worker).start().await;
    tokio::time::timeout(flakeradar_test_support::WAIT_DEADLINE, worker.ended())
        .await
        .expect("a panicked loop resolves the end signal");
    assert!(
        log.lines_holding("the Report worker loop ended with a panic")
            .len()
            == 1,
        "the panic is logged: {}",
        log.lines()
    );
    drop(log);
    worker.stop().await;
}

#[tokio::test]
async fn the_leader_processes_queued_reports_and_hands_them_over() {
    let db = TestDb::new().await.expect("a test database");
    let project = project(&db).await;
    for sha in ["a", "b"] {
        queue(&db, &project, sha).await;
    }
    let events = Arc::new(Mutex::new(Vec::new()));
    let task = Arc::new(RecordingTask::new("hook", Arc::clone(&events)));
    let worker = Arc::new(worker(&db, lock(&db), fast()).with_leader_task(task));
    Arc::clone(&worker).start().await;

    wait_until("both Reports are processed", || async {
        report_statuses(&db).await == ["processed", "processed"]
    })
    .await;
    worker.stop().await;

    let events = events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(events.first().map(String::as_str), Some("hook:start"));
    assert_eq!(events.last().map(String::as_str), Some("hook:stop"));
    // Both outcomes reached the hook, in the order the queue held them.
    let handed = events
        .iter()
        .filter(|event| event.contains("enqueue"))
        .count();
    assert_eq!(handed, 2, "{events:?}");
    assert!(events.contains(&"hook:stop".to_owned()), "{events:?}");
    assert!(!worker.is_leader());
}

#[tokio::test]
async fn a_single_leader_processes_and_a_standby_takes_over() {
    let db = TestDb::new().await.expect("a test database");
    let first_lock = Arc::new(CountingLock::new(&db));
    let second_lock = Arc::new(CountingLock::new(&db));
    let first = Arc::new(worker(&db, shared_lock(&first_lock), fast()));
    let second = Arc::new(worker(&db, shared_lock(&second_lock), fast()));

    Arc::clone(&first).start().await;
    wait_until("the first worker leads", || async { first.is_leader() }).await;
    Arc::clone(&second).start().await;
    // A standby that has tried at least twice is really on standby, and it lost
    // both elections: the first worker still leads.
    wait_until("the standby has tried the lock", || async {
        second_lock.try_locks() >= 2
    })
    .await;
    assert!(first.is_leader());
    assert!(!second.is_leader(), "only one process may lead");

    first.stop().await;
    wait_until("the standby takes over", || async { second.is_leader() }).await;
    second.stop().await;
    wait_until("the lock is free", || async {
        lock_is_free(db.url()).await
    })
    .await;
}

#[tokio::test]
async fn stopping_releases_the_lock() {
    let db = TestDb::new().await.expect("a test database");
    let worker = Arc::new(worker(&db, lock(&db), fast()));
    Arc::clone(&worker).start().await;
    wait_until("the worker leads", || async { worker.is_leader() }).await;
    assert!(!lock_is_free(db.url()).await, "the leader holds the lock");

    worker.stop().await;

    assert!(!worker.is_leader());
    wait_until("the lock is free after the stop", || async {
        lock_is_free(db.url()).await
    })
    .await;
}

#[tokio::test]
async fn a_failing_unlock_is_logged_and_the_lock_is_let_go() {
    let db = TestDb::new().await.expect("a test database");
    let lock = Arc::new(FailingUnlockLock::new(&db));
    let worker = Arc::new(worker(&db, shared_lock(&lock), fast()));
    Arc::clone(&worker).start().await;
    wait_until("the worker leads", || async { worker.is_leader() }).await;

    let log = CapturedLog::install();
    worker.stop().await;

    assert!(!worker.is_leader());
    assert!(
        log.lines()
            .contains("the lock connection is broken; it has been dropped"),
        "the failed unlock is logged: {}",
        log.lines()
    );
    wait_until("the lock is free", || async {
        lock_is_free(db.url()).await
    })
    .await;
}

#[tokio::test]
async fn an_unreachable_database_drops_leadership_and_re_elects_after_recovery() {
    let db = TestDb::new().await.expect("a test database");
    let counted = Arc::new(CountingLock::new(&db));
    let worker = Arc::new(worker(&db, shared_lock(&counted), fast()));
    Arc::clone(&worker).start().await;
    wait_until("the worker leads", || async { worker.is_leader() }).await;

    // Kill the session that holds the lock: the server drops the lock with it,
    // so a replacement leader could take over at any moment. New connections are
    // refused as well, which stages a database no session can reach: the lock
    // connection has nowhere left to answer from, which is the failure a server
    // restart or a network partition gives.
    //
    // The holder is read first: the refusal can make the worker's own pool fail,
    // which drops leadership and releases the lock, so a read after it would race
    // the release it is about to stage.
    let database = database_name(&db).await;
    let holder = lock_holder(&db, &database).await;
    set_connections_allowed(&db, &database, false).await;
    end_session(&db, holder).await;

    // The next empty-queue check cannot be answered, so the worker releases and
    // re-elects once connections are allowed again; stopping then still ends with
    // no lock held.
    wait_until("leadership was released after the break", || async {
        counted.unlocks() >= 1
    })
    .await;
    assert!(!worker.is_leader(), "a broken session never keeps leading");
    set_connections_allowed(&db, &database, true).await;
    wait_until("the worker re-elects", || async {
        worker.is_leader() && counted.try_locks() >= 2
    })
    .await;
    worker.stop().await;
    assert!(!worker.is_leader());
    wait_until("the lock is free", || async {
        lock_is_free(db.url()).await
    })
    .await;
}

#[tokio::test]
async fn a_killed_lock_session_hands_leadership_to_the_standby() {
    // The ordinary failure: the backend holding the lock dies while the server
    // keeps accepting connections, so the pool opens a replacement session that
    // holds no lock and answers a statement just the same.
    let db = TestDb::new().await.expect("a test database");
    let project = project(&db).await;
    let first_lock = Arc::new(CountingLock::new(&db));
    let second_lock = Arc::new(CountingLock::new(&db));
    // The first worker's waits stop as soon as it loses leadership, so it cannot
    // win the lock back while the test asserts the hand-over.
    let gate = Arc::new(GateWaiter::default());
    let first = Arc::new(
        worker(&db, shared_lock(&first_lock), fast())
            .with_waiter(shared_waiter(&gate))
            .with_leader_task(Arc::new(
                RecordingTask::new("GitHub", Arc::new(Mutex::new(Vec::new())))
                    .closing_gate(Arc::clone(&gate)),
            )),
    );
    let second = Arc::new(worker(&db, shared_lock(&second_lock), fast()));

    Arc::clone(&first).start().await;
    wait_until("the first worker leads", || async { first.is_leader() }).await;
    Arc::clone(&second).start().await;
    wait_until("the standby tried the lock", || async {
        second_lock.try_locks() >= 2
    })
    .await;
    assert!(!second.is_leader(), "only one process may lead");

    // The server still accepts connections while the lock session dies.
    terminate_lock_session(&db, &database_name(&db).await).await;

    // The leader that lost its session drops leadership first; only then is the
    // lock free for the standby, so the two never lead at the same time.
    wait_until("the killed leader drops leadership", || async {
        !first.is_leader()
    })
    .await;
    wait_until("the standby takes over", || async { second.is_leader() }).await;
    assert!(
        !first.is_leader(),
        "the worker whose lock session died never keeps leading"
    );

    // The new leader is a working processor, not just a flag.
    queue(&db, &project, "a").await;
    wait_until("the new leader processes the Report", || async {
        report_statuses(&db).await == ["processed"]
    })
    .await;

    // The old leader tries again once its waits return, and finds the lock taken.
    gate.open();
    let attempts = first_lock.try_locks();
    wait_until("the old leader tries the lock again", || async {
        first_lock.try_locks() > attempts
    })
    .await;
    assert!(
        !first.is_leader(),
        "the standby holds the lock, so the old leader stays on standby"
    );

    first.stop().await;
    second.stop().await;
    assert!(!first.is_leader() && !second.is_leader());
    wait_until("the lock is free", || async {
        lock_is_free(db.url()).await
    })
    .await;
}

#[tokio::test]
async fn a_deferred_processing_poll_answers_no_outcome_without_a_capture() {
    let db = TestDb::new().await.expect("a test database");
    let holder = hold_test_advisory(&db, PROCESSING_LOCK_KEY).await;
    let processor = DatabaseProcessor::default();

    let first = processor
        .process_next(db.connection().clone(), processing())
        .await
        .expect("the deferred poll runs");
    assert!(
        first.is_none(),
        "another holder defers the poll without an error"
    );
    let second = processor
        .process_next(db.connection().clone(), processing())
        .await
        .expect("the repeated deferred poll runs");
    assert!(second.is_none(), "a repeated deferral is still no outcome");

    release_test_advisory(holder, PROCESSING_LOCK_KEY).await;
}

#[tokio::test]
async fn a_deferred_processing_poll_logs_once_per_outage() {
    let db = TestDb::new().await.expect("a test database");
    let holder = hold_test_advisory(&db, PROCESSING_LOCK_KEY).await;
    let step = Arc::new(StepWaiter::new());
    let worker = Arc::new(worker(&db, lock(&db), fast()).with_waiter(shared_waiter(&step)));
    let log = CapturedLog::install();
    Arc::clone(&worker).start().await;
    wait_until("the worker leads", || async { worker.is_leader() }).await;
    step.next_wait().await;
    assert_eq!(
        log.lines_holding("holds the processing lock").len(),
        1,
        "the deferred poll logs once: {}",
        log.lines()
    );

    step.allow_one();
    step.next_wait().await;
    assert_eq!(
        log.lines_holding("holds the processing lock").len(),
        1,
        "the same outage logs once: {}",
        log.lines()
    );

    release_test_advisory(holder, PROCESSING_LOCK_KEY).await;
    step.allow_one();
    step.next_wait().await;
    let holder = hold_test_advisory(&db, PROCESSING_LOCK_KEY).await;
    step.allow_one();
    step.next_wait().await;
    assert_eq!(
        log.lines_holding("holds the processing lock").len(),
        2,
        "the next outage logs again: {}",
        log.lines()
    );
    release_test_advisory(holder, PROCESSING_LOCK_KEY).await;
    worker.stop().await;
}

#[tokio::test]
async fn a_killed_lock_session_does_not_let_a_second_leader_process_at_once() {
    const KEY: i64 = 726_310_005;
    let db = TestDb::new().await.expect("a test database");
    let project = project(&db).await;
    let _first = make_report(&project, project.repo_id)
        .body(&make_junit(&[("t_first", "passed")]))
        .commit_sha("first")
        .branch("main")
        .create(&db)
        .await;
    let _second = make_report(&project, project.repo_id)
        .body(&make_junit(&[("t_second", "passed")]))
        .commit_sha("second")
        .branch("main")
        .create(&db)
        .await;

    // Worker one's processing transaction pauses when it inserts its Run.
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION test_pause_worker_one() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
               IF current_setting('application_name', true) = 'worker-one' THEN \
                 PERFORM pg_advisory_xact_lock(726310005); \
               END IF; \
               RETURN NULL; \
             END $$; \
             CREATE TRIGGER test_pause_worker_one BEFORE INSERT ON test_runs \
             FOR EACH STATEMENT EXECUTE FUNCTION test_pause_worker_one()",
        )
        .await
        .expect("the pause trigger creates");
    let holder = hold_test_advisory(&db, KEY).await;

    let pool_one = session_named(&db, "worker-one").await;
    let worker_one = Arc::new(ReportWorker::new(pool_one, lock(&db), processing(), fast()));
    Arc::clone(&worker_one).start().await;
    wait_until("worker one leads", || async { worker_one.is_leader() }).await;
    wait_until("worker one's processing pauses", || async {
        waits_on_advisory(&db, "worker-one", KEY).await
    })
    .await;

    // Kill only the lock connection. Worker one's processing transaction on
    // the pool connection stays open.
    terminate_lock_session(&db, &database_name(&db).await).await;

    let attempts = Arc::new(AtomicUsize::new(0));
    let processed = Arc::new(AtomicUsize::new(0));
    let worker_two = Arc::new(
        ReportWorker::new(db.connection().clone(), lock(&db), processing(), fast()).with_processor(
            Arc::new(CountingRealProcessor {
                attempts: Arc::clone(&attempts),
                processed: Arc::clone(&processed),
            }),
        ),
    );
    Arc::clone(&worker_two).start().await;
    wait_until("worker two takes the freed lock", || async {
        worker_two.is_leader()
    })
    .await;
    wait_until("worker two tries a processing transaction", || {
        let attempts = Arc::clone(&attempts);
        async move { attempts.load(Ordering::SeqCst) >= 1 }
    })
    .await;

    assert_eq!(
        report_statuses(&db).await,
        ["pending", "pending"],
        "the second Report waits while the first processing transaction is open"
    );
    assert_eq!(
        processed.load(Ordering::SeqCst),
        0,
        "worker two processed no Report while worker one's transaction held the lock"
    );

    release_test_advisory(holder, KEY).await;
    wait_until("both Reports are processed", || async {
        report_statuses(&db).await == ["processed", "processed"]
    })
    .await;
    wait_until("worker one notices the lost lock", || async {
        !worker_one.is_leader()
    })
    .await;
    worker_one.stop().await;
    worker_two.stop().await;
}

#[tokio::test]
async fn a_killed_lock_session_is_never_alive_again() {
    // The server keeps accepting connections here, so after the first statement
    // finds the session dead the pool opens a replacement for it. That
    // replacement answers a statement, but it holds no lock, so the check must
    // never report this process alive.
    let db = TestDb::new().await.expect("a test database");
    let session = AdvisoryLock::new(db.url(), DbSettings::default());
    assert!(
        session.try_lock().await.expect("the first election"),
        "the lock is free at the start"
    );
    terminate_lock_session(&db, &database_name(&db).await).await;

    session
        .check()
        .await
        .expect_err("the killed session cannot be alive");
    // This answer comes from the replacement, which is not the backend that took
    // the lock: the comparison with the recorded backend is what catches it.
    session
        .check()
        .await
        .expect_err("a replacement session does not hold the lock");
    session
        .unlock()
        .await
        .expect("a dropped session is not unlocked again");
    wait_until("the lock is free", || async {
        lock_is_free(db.url()).await
    })
    .await;
}

#[tokio::test]
async fn a_lock_session_that_never_won_an_election_never_checks_alive() {
    let db = TestDb::new().await.expect("a test database");
    // A session that never even tried the lock has nothing to prove.
    let untried = AdvisoryLock::new(db.url(), DbSettings::default());
    untried
        .check()
        .await
        .expect_err("a session that never tried the lock cannot be alive");
    // A session that tried and lost is a standby, and a standby does not lead.
    let holder = AdvisoryLock::new(db.url(), DbSettings::default());
    assert!(holder.try_lock().await.expect("the holder's election"));
    let standby = AdvisoryLock::new(db.url(), DbSettings::default());
    assert!(
        !standby.try_lock().await.expect("the standby's election"),
        "only one session can take the lock"
    );
    standby
        .check()
        .await
        .expect_err("a standby session does not lead");
    standby
        .unlock()
        .await
        .expect("a standby session holds no lock to release");
    holder.unlock().await.expect("the holder releases the lock");
    wait_until("the lock is free", || async {
        lock_is_free(db.url()).await
    })
    .await;
}

#[tokio::test]
async fn a_failed_lock_statement_drops_the_session() {
    // A session the server closed has already lost the lock, so a failed lock
    // statement must end that session: a worker that kept using it would go on
    // believing it leads on a connection that no longer holds the lock.
    let db = TestDb::new().await.expect("a test database");
    let database = database_name(&db).await;
    let session = AdvisoryLock::new(db.url(), DbSettings::default());
    assert!(
        session.try_lock().await.expect("the first election"),
        "the lock is free at the start"
    );
    // Refuse new connections first, so the pool cannot replace the session this
    // statement is about to run on, and end that session from the maintenance
    // database, which the refusal does not touch. The holder is read before the
    // refusal, because only the refusal comes between the read and the end.
    let holder = lock_holder(&db, &database).await;
    set_connections_allowed(&db, &database, false).await;
    end_session(&db, holder).await;

    let failed = session.try_lock().await;
    // The failed statement dropped the session, so ending it needs no statement
    // of its own: a session that was kept would try to unlock over a connection
    // the pool can no longer open, and report that instead of nothing.
    let ended = session.unlock().await;
    // Connections are allowed again before either answer is asserted, so a
    // failure here cannot leave a database that refuses them.
    set_connections_allowed(&db, &database, true).await;
    failed.expect_err("a statement on the dead session fails");
    ended.expect("a dropped session is not unlocked again");
    // The next election opens a fresh session, which wins the lock the server
    // freed with the old one; a reused broken session would fail again.
    assert!(
        session.try_lock().await.expect("the re-election"),
        "the session was replaced"
    );
    session.unlock().await.expect("the lock is released");
    wait_until("the lock is free", || async {
        lock_is_free(db.url()).await
    })
    .await;
}

#[tokio::test]
async fn stopping_a_worker_that_never_started_is_a_no_op() {
    let db = TestDb::new().await.expect("a test database");
    let worker = Arc::new(worker(&db, lock(&db), fast()));
    worker.stop().await;
    assert!(!worker.is_leader());
}

#[tokio::test]
async fn a_failed_election_is_retried() {
    let db = TestDb::new().await.expect("a test database");
    let failing = Arc::new(FailingLock::default());
    let worker = Arc::new(worker(&db, shared_lock(&failing), fast()));
    let log = CapturedLog::install();
    Arc::clone(&worker).start().await;
    wait_until("the election was retried", || async {
        failing.try_locks() >= 2
    })
    .await;
    assert!(!worker.is_leader());
    worker.stop().await;
    assert!(
        log.lines()
            .contains("Report worker error; dropping leadership and retrying"),
        "a failed election is logged: {}",
        log.lines()
    );
    assert!(
        !worker.is_leader(),
        "a failed election never makes a leader"
    );
}

#[tokio::test]
async fn a_failed_prune_is_logged_and_processing_continues() {
    let db = TestDb::new().await.expect("a test database");
    let project = project(&db).await;
    queue(&db, &project, "a").await;
    let pruner = Arc::new(CountingPruner::new(true));
    let worker = Arc::new(worker(&db, lock(&db), fast()).with_pruner(shared_pruner(&pruner)));
    let log = CapturedLog::install();
    Arc::clone(&worker).start().await;

    // The prune runs before the claim, so a processed Report proves the loop
    // carried on after the prune failed.
    wait_until("the Report is processed", || async {
        report_statuses(&db).await == ["processed"]
    })
    .await;
    worker.stop().await;
    assert_eq!(pruner.runs(), 1, "the failed prune is not retried per poll");
    assert!(
        log.lines()
            .contains("Retention prune failed; will retry next interval"),
        "the failed prune is logged: {}",
        log.lines()
    );
}

#[tokio::test]
async fn processing_works_without_any_leader_task() {
    let db = TestDb::new().await.expect("a test database");
    let project = project(&db).await;
    queue(&db, &project, "a").await;
    let worker = Arc::new(worker(&db, lock(&db), fast()));
    Arc::clone(&worker).start().await;
    wait_until("the Report is processed", || async {
        report_statuses(&db).await == ["processed"]
    })
    .await;
    worker.stop().await;
}

#[tokio::test]
async fn a_failing_leader_task_stop_is_logged_and_the_lock_released_anyway() {
    let db = TestDb::new().await.expect("a test database");
    let events = Arc::new(Mutex::new(Vec::new()));
    let github = Arc::new(RecordingTask::new("GitHub", Arc::clone(&events)).failing_to_stop());
    let webhook = Arc::new(RecordingTask::new("Notification", Arc::clone(&events)));
    let worker = Arc::new(
        worker(&db, lock(&db), fast())
            .with_leader_task(github)
            .with_leader_task(webhook),
    );
    Arc::clone(&worker).start().await;
    wait_until("the worker leads", || async { worker.is_leader() }).await;

    let log = CapturedLog::install();
    worker.stop().await;
    let line = log.only_line_holding("a leader task failed to stop");
    assert!(
        line.contains("task=\"GitHub\""),
        "the failed stop names its task: {line}"
    );
    assert!(
        line.contains("error=GitHub could not stop"),
        "the failed stop carries the reason it gave: {line}"
    );

    assert!(!worker.is_leader());
    // The second task still stopped, in order, after the first one failed.
    let recorded = events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert!(recorded.contains(&"GitHub:stop".to_owned()), "{recorded:?}");
    assert!(
        recorded.contains(&"Notification:stop".to_owned()),
        "{recorded:?}"
    );
    wait_until("the lock is free despite the failed stop", || async {
        lock_is_free(db.url()).await
    })
    .await;
}

#[tokio::test]
async fn a_failing_notification_stop_is_logged_and_the_lock_released_anyway() {
    // The Notification task is the second one to stop, so a failure there must
    // not keep the lock either: a process that no longer processes must not hold it.
    let db = TestDb::new().await.expect("a test database");
    let events = Arc::new(Mutex::new(Vec::new()));
    let github = Arc::new(RecordingTask::new("GitHub", Arc::clone(&events)));
    let notification =
        Arc::new(RecordingTask::new("Notification", Arc::clone(&events)).failing_to_stop());
    let worker = Arc::new(
        worker(&db, lock(&db), fast())
            .with_leader_task(github)
            .with_leader_task(notification),
    );
    Arc::clone(&worker).start().await;
    wait_until("the worker leads", || async { worker.is_leader() }).await;

    let log = CapturedLog::install();
    worker.stop().await;
    let line = log.only_line_holding("a leader task failed to stop");
    assert!(
        line.contains("task=\"Notification\""),
        "the second task's failure is the logged one: {line}"
    );

    assert!(!worker.is_leader());
    wait_until("the lock is free despite the failed stop", || async {
        lock_is_free(db.url()).await
    })
    .await;
}

#[tokio::test]
async fn leader_tasks_stop_before_the_lock_is_released() {
    let db = TestDb::new().await.expect("a test database");
    let probe = Arc::new(StopProbe::new(&db));
    let task = Arc::new(
        RecordingTask::new("GitHub", Arc::new(Mutex::new(Vec::new()))).probing(Arc::clone(&probe)),
    );
    let worker = Arc::new(worker(&db, lock(&db), fast()).with_leader_task(task));
    Arc::clone(&worker).start().await;
    wait_until("the worker leads", || async { worker.is_leader() }).await;

    worker.stop().await;

    // A replacement leader must never see the lock free while this process still
    // has an issue POST in flight, so the probe saw it held when the task stopped.
    assert_eq!(
        probe.saw_free(),
        Some(false),
        "the lock was released too early"
    );
    wait_until("the lock is free after the release", || async {
        lock_is_free(db.url()).await
    })
    .await;
}

#[tokio::test]
async fn a_failing_hook_does_not_stop_processing() {
    let db = TestDb::new().await.expect("a test database");
    let project = project(&db).await;
    for sha in ["a", "b"] {
        queue(&db, &project, sha).await;
    }
    let events = Arc::new(Mutex::new(Vec::new()));
    let task = Arc::new(RecordingTask::new("hook", Arc::clone(&events)).failing_to_enqueue());
    let worker = Arc::new(worker(&db, lock(&db), fast()).with_leader_task(task));
    let log = CapturedLog::install();
    Arc::clone(&worker).start().await;

    wait_until("both Reports are processed", || async {
        report_statuses(&db).await == ["processed", "processed"]
    })
    .await;
    worker.stop().await;
    let failures = log.lines_holding("a leader task failed to take a processed Report");
    assert_eq!(
        failures.len(),
        2,
        "one line for each Report the hand-over lost: {failures:?}"
    );
    let lost: Vec<i32> = reports::Entity::find()
        .all(db.connection())
        .await
        .expect("the Reports read")
        .into_iter()
        .map(|report| report.id)
        .collect();
    for line in &failures {
        assert!(
            line.contains("task=\"hook\""),
            "the line names its task: {line}"
        );
        assert!(
            line.contains("error=hook could not take the outcome"),
            "the line carries the reason it gave: {line}"
        );
        assert!(
            lost.iter()
                .any(|id| line.contains(&format!("report_id={id}"))),
            "the line names the Report it lost: {line}"
        );
    }
    let handed = events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|event| event.contains("enqueue"))
        .count();
    assert_eq!(handed, 2, "a failed hand-over is logged, not fatal");
}

#[tokio::test]
async fn an_unexpected_loop_error_drops_leadership_and_processing_goes_on() {
    let db = TestDb::new().await.expect("a test database");
    let project = project(&db).await;
    queue(&db, &project, "a").await;
    let counted = Arc::new(CountingLock::new(&db));
    let worker = Arc::new(
        worker(&db, shared_lock(&counted), fast())
            .with_processor(Arc::new(FailingOnceProcessor::default())),
    );
    Arc::clone(&worker).start().await;

    wait_until("the Report is processed after the error", || async {
        report_statuses(&db).await == ["processed"]
    })
    .await;
    assert!(worker.is_leader(), "leadership was dropped and taken again");
    assert!(counted.unlocks() >= 1, "the error dropped leadership");
    assert!(counted.try_locks() >= 2, "the worker re-elected itself");
    worker.stop().await;
}

#[tokio::test]
async fn a_pending_outcome_backs_off_before_the_next_claim() {
    // Each outcome is a transient failure that requeued the Report; 99 is far
    // past the retry cap, to show the wait is bounded.
    let db = TestDb::new().await.expect("a test database");
    let processor = Arc::new(ScriptedProcessor::requeued([1, 2, 3, 99]));
    let waiter = Arc::new(RecordingWaiter::default());
    let lock = Arc::new(CountingLock::new(&db));
    let settings = WorkerSettings {
        poll: Duration::from_millis(50),
        ..fast()
    };
    let worker = Arc::new(
        worker(&db, lock, settings)
            .with_processor(shared_processor(&processor))
            .with_waiter(shared_waiter(&waiter)),
    );
    Arc::clone(&worker).start().await;

    wait_until("the scripted outcomes were claimed", || async {
        processor.claims() >= 5
    })
    .await;
    worker.stop().await;

    // Poll waits are exactly the poll interval; the backoff waits are the
    // doubling ones, capped at 30 seconds.
    let poll = Duration::from_millis(50).as_secs_f64();
    let backoffs: Vec<f64> = waiter
        .waits()
        .into_iter()
        .map(|wait| wait.as_secs_f64())
        .filter(|wait| *wait > poll && *wait <= 30.0)
        .collect();
    assert_eq!(backoffs, [0.1, 0.2, 0.4, 30.0], "{:?}", waiter.waits());
}

#[tokio::test]
async fn the_leader_prunes_once_per_interval() {
    let db = TestDb::new().await.expect("a test database");
    let pruner = Arc::new(CountingPruner::new(false));
    let processor = Arc::new(ScriptedProcessor::empty());
    let monotonic = Arc::new(ManualMonotonic::default());
    let worker = Arc::new(
        worker(&db, lock(&db), fast())
            .with_pruner(shared_pruner(&pruner))
            .with_processor(shared_processor(&processor))
            .with_monotonic(shared_monotonic(&monotonic)),
    );
    Arc::clone(&worker).start().await;

    // The first leading loop prunes, and the polls that follow do not.
    wait_until("the first prune ran", || async { pruner.runs() == 1 }).await;
    wait_until("the loop polled again", || async {
        processor.claims() >= 3
    })
    .await;
    assert_eq!(pruner.runs(), 1, "a prune ran inside the interval");

    // A clock past the interval lets the next loop prune again.
    monotonic.set(3601.0);
    wait_until("the second prune ran", || async { pruner.runs() == 2 }).await;
    worker.stop().await;
}

#[tokio::test]
async fn starting_a_running_worker_is_a_no_op() {
    let db = TestDb::new().await.expect("a test database");
    let processor = Arc::new(ScriptedProcessor::empty());
    let counted = Arc::new(CountingLock::new(&db));
    let worker = Arc::new(
        worker(&db, shared_lock(&counted), fast()).with_processor(shared_processor(&processor)),
    );
    Arc::clone(&worker).start().await;
    wait_until("the worker leads", || async { worker.is_leader() }).await;
    // A second start leaves the running loop alone rather than spawning another.
    Arc::clone(&worker).start().await;
    let elections = counted.try_locks();
    wait_until("the loop polled again", || async {
        processor.claims() >= 3
    })
    .await;
    assert!(
        counted.try_locks() <= elections + 1,
        "a second start did not spawn a second leader loop"
    );
    assert!(
        format!("{worker:?}").contains("leader: true"),
        "the worker describes its leadership: {worker:?}"
    );
    worker.stop().await;
}

#[tokio::test]
async fn the_leader_checks_its_lock_connection() {
    let db = TestDb::new().await.expect("a test database");
    let counted = Arc::new(CountingLock::new(&db));
    let processor = Arc::new(ScriptedProcessor::empty());
    let worker = Arc::new(
        worker(&db, shared_lock(&counted), fast()).with_processor(shared_processor(&processor)),
    );
    Arc::clone(&worker).start().await;

    wait_until("the lock connection was checked", || async {
        processor.claims() >= 2 && counted.checks() >= 1
    })
    .await;
    worker.stop().await;
}

#[tokio::test]
async fn a_tier_change_reaches_the_webhook_task() {
    let db = TestDb::new().await.expect("a test database");
    let project = project(&db).await;
    for (status, sha) in [("failed", "a"), ("passed", "b")] {
        make_report(&project, project.repo_id)
            .commit_sha(sha)
            .body(&make_junit(&[("t", status)]))
            .create(&db)
            .await;
    }
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let webhook = Arc::new(
        WebhookWorker::new(
            vec![format!("{}/hook", server.uri())],
            WebhookFormat::Json,
            "",
        )
        .expect("the HTTP client builds"),
    );
    let processing = ProcessingSettings {
        flake_threshold: 0.05,
        score_decay: 0.0,
        clock: Arc::new(FixedClock::new(at())),
        ..ProcessingSettings::default()
    };
    let worker = Arc::new(
        ReportWorker::new(db.connection().clone(), lock(&db), processing, fast())
            .with_leader_task(webhook),
    );
    Arc::clone(&worker).start().await;

    wait_until("the tier change is delivered", || async {
        server
            .received_requests()
            .await
            .is_some_and(|requests| requests.len() == 1)
    })
    .await;
    worker.stop().await;

    let requests = server
        .received_requests()
        .await
        .expect("the stub records requests");
    assert_eq!(requests.len(), 1);
    let body: Json = serde_json::from_slice(&requests[0].body).expect("the body is JSON");
    let events: Vec<&str> = body
        .as_array()
        .expect("the payload is a list")
        .iter()
        .map(|event| event["event"].as_str().expect("an event name"))
        .collect();
    assert_eq!(events, vec!["test.flaky"]);
    assert!(
        lock_is_free(db.url()).await,
        "the Notification task stopped before the lock was released"
    );
}

/// Holds the processor lock on a dedicated session named `application_name`.
async fn hold_processor_lock(db: &TestDb, application_name: &str) -> DatabaseConnection {
    let session = flakeradar_db::connect_session(db.url(), DbSettings::default())
        .await
        .expect("the holder's session opens");
    session
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT set_config('application_name', $1, false) AS name",
            [application_name.into()],
        ))
        .await
        .expect("the session takes an application name")
        .expect("set_config answers a row");
    session
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_advisory_lock($1)",
            [WORKER_LOCK_KEY.into()],
        ))
        .await
        .expect("the holder takes the processor lock");
    session
}

/// Holds the processor key as a two-integer advisory lock, a different lock.
async fn hold_two_integer_processor_lock(
    db: &TestDb,
    application_name: &str,
) -> DatabaseConnection {
    let session = flakeradar_db::connect_session(db.url(), DbSettings::default())
        .await
        .expect("the holder's session opens");
    session
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT set_config('application_name', $1, false) AS name",
            [application_name.into()],
        ))
        .await
        .expect("the session takes an application name")
        .expect("set_config answers a row");
    let key: i32 = WORKER_LOCK_KEY
        .try_into()
        .expect("the processor key fits an i32");
    session
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_advisory_lock(0, $1)",
            [key.into()],
        ))
        .await
        .expect("the holder takes the two-integer lock");
    session
}

/// Releases the processor lock and closes the session that held it.
async fn release_processor_lock(session: DatabaseConnection) {
    session
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_advisory_unlock($1)",
            [WORKER_LOCK_KEY.into()],
        ))
        .await
        .expect("the holder releases the processor lock");
    session.close().await.expect("the holder's session closes");
}

/// A waiter that parks each standby sleep until the test lets it go once more.
#[derive(Debug)]
struct StepWaiter {
    arrived: Notify,
    permits: Semaphore,
}

impl StepWaiter {
    /// A waiter with no permit, so the first sleep parks.
    fn new() -> Self {
        Self {
            arrived: Notify::new(),
            permits: Semaphore::new(0),
        }
    }

    /// Lets one parked wait return.
    fn allow_one(&self) {
        self.permits.add_permits(1);
    }

    /// Resolves once the worker reaches a wait.
    async fn next_wait(&self) {
        self.arrived.notified().await;
    }
}

impl Waiter for StepWaiter {
    fn wait(&self, _delay: Duration) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.arrived.notify_one();
            let permit = self
                .permits
                .acquire()
                .await
                .expect("the waiter's semaphore is never closed");
            permit.forget();
        })
    }
}

/// Whether a session is queued for the processor lock in this database.
async fn processor_lock_is_requested(db: &TestDb) -> bool {
    db.connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT EXISTS(SELECT 1 FROM pg_locks \
             WHERE locktype = 'advisory' AND classid = 0 AND objid::bigint = $1 \
               AND objsubid = 1 AND NOT granted \
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database())) AS waiting",
            [WORKER_LOCK_KEY.into()],
        ))
        .await
        .expect("the lock request query runs")
        .expect("the lock request query returns a row")
        .try_get("", "waiting")
        .expect("the answer is a boolean")
}

/// A worker that cannot lead because `holder` took the lock, with a manual clock.
fn standby_under(
    db: &TestDb,
    counted: &Arc<CountingLock>,
    monotonic: &Arc<ManualMonotonic>,
) -> Arc<ReportWorker> {
    let processor = Arc::new(ScriptedProcessor::empty());
    Arc::new(
        worker(db, shared_lock(counted), fast())
            .with_processor(shared_processor(&processor))
            .with_monotonic(shared_monotonic(monotonic)),
    )
}

#[tokio::test]
async fn the_processor_lock_holder_query_reads_the_application_name() {
    let db = TestDb::new().await.expect("a test database");
    assert_eq!(
        flakeradar_db::processor_lock_holder(db.connection(), WORKER_LOCK_KEY)
            .await
            .expect("the holder read runs"),
        None,
        "a free lock has no holder"
    );
    let holder = hold_processor_lock(&db, "reporting-tool").await;
    assert_eq!(
        flakeradar_db::processor_lock_holder(db.connection(), WORKER_LOCK_KEY)
            .await
            .expect("the holder read runs"),
        Some("reporting-tool".to_owned())
    );
    release_processor_lock(holder).await;
    assert_eq!(
        flakeradar_db::processor_lock_holder(db.connection(), WORKER_LOCK_KEY)
            .await
            .expect("the holder read runs"),
        None
    );
}

#[tokio::test]
async fn a_two_integer_lock_on_the_processor_key_is_not_the_processor_lock() {
    let db = TestDb::new().await.expect("a test database");
    let two = hold_two_integer_processor_lock(&db, "two-int-holder").await;
    assert_eq!(
        flakeradar_db::processor_lock_holder(db.connection(), WORKER_LOCK_KEY)
            .await
            .expect("the holder read runs"),
        None,
        "a two-integer lock on the same key is not the processor lock"
    );
    assert!(
        !flakeradar_db::queue_facts(db.connection(), WORKER_LOCK_KEY)
            .await
            .expect("the queue read runs")
            .leader,
        "the readiness query ignores the two-integer lock too"
    );
    let real = hold_processor_lock(&db, "reporting-tool").await;
    assert_eq!(
        flakeradar_db::processor_lock_holder(db.connection(), WORKER_LOCK_KEY)
            .await
            .expect("the holder read runs"),
        Some("reporting-tool".to_owned()),
        "the one-key holder is the processor lock"
    );
    release_processor_lock(real).await;
    two.close()
        .await
        .expect("the two-integer lock session closes");
}

#[tokio::test]
async fn a_foreign_lock_holder_warns_once_after_the_threshold_and_when_it_ends() {
    let db = TestDb::new().await.expect("a test database");
    let holder = hold_processor_lock(&db, "foreign-holder").await;
    let counted = Arc::new(CountingLock::new(&db));
    let monotonic = Arc::new(ManualMonotonic::default());
    let worker = standby_under(&db, &counted, &monotonic);
    let log = CapturedLog::install();
    Arc::clone(&worker).start().await;

    wait_until("the worker tried the taken lock", || async {
        counted.try_locks() >= 2
    })
    .await;
    assert!(
        log.lines_holding("not FlakeRadar holds the Report processor lock")
            .is_empty(),
        "no warning before the threshold: {}",
        log.lines()
    );

    let before = counted.try_locks();
    monotonic.set(61.0);
    wait_until("the worker retried the taken lock", || async {
        counted.try_locks() >= before + 3
    })
    .await;
    assert_eq!(
        log.lines_holding("not FlakeRadar holds the Report processor lock")
            .len(),
        1,
        "the foreign holder is warned once: {}",
        log.lines()
    );

    // More standby attempts while the clock is past the threshold do not warn
    // again.
    let before = counted.try_locks();
    wait_until("the worker tried a few more times", || async {
        counted.try_locks() >= before + 3
    })
    .await;
    assert_eq!(
        log.lines_holding("not FlakeRadar holds the Report processor lock")
            .len(),
        1,
        "the warning stays once per outage: {}",
        log.lines()
    );

    release_processor_lock(holder).await;
    wait_until("the worker leads after the lock is free", || async {
        worker.is_leader()
    })
    .await;
    assert_eq!(
        log.lines_holding("the Report processor lock outage ended")
            .len(),
        1,
        "the end of the outage is logged once: {}",
        log.lines()
    );
    worker.stop().await;
}

#[tokio::test]
async fn a_flakeradar_replica_taking_the_lock_ends_a_foreign_outage_once() {
    let db = TestDb::new().await.expect("a test database");
    let foreign = hold_processor_lock(&db, "foreign-holder").await;
    let counted = Arc::new(CountingLock::new(&db));
    let monotonic = Arc::new(ManualMonotonic::default());
    let step = Arc::new(StepWaiter::new());
    let processor = Arc::new(ScriptedProcessor::empty());
    let worker = Arc::new(
        worker(&db, shared_lock(&counted), fast())
            .with_processor(shared_processor(&processor))
            .with_monotonic(shared_monotonic(&monotonic))
            .with_waiter(shared_waiter(&step)),
    );
    let log = CapturedLog::install();
    Arc::clone(&worker).start().await;

    // The first standby attempt records when it saw the lock taken and parks.
    step.next_wait().await;
    assert_eq!(counted.try_locks(), 1);
    assert!(
        log.lines_holding("not FlakeRadar holds the Report processor lock")
            .is_empty(),
        "no warning before the threshold: {}",
        log.lines()
    );

    // Past the threshold, the foreign holder is named once.
    monotonic.set(61.0);
    step.allow_one();
    step.next_wait().await;
    assert_eq!(counted.try_locks(), 2);
    let warning = log.lines_holding("not FlakeRadar holds the Report processor lock");
    assert_eq!(
        warning.len(),
        1,
        "the foreign holder is warned once: {}",
        log.lines()
    );
    assert!(
        warning[0].contains("foreign-holder"),
        "the warning names the holder: {}",
        warning[0]
    );

    // Another FlakeRadar replica queues behind the foreign holder and takes the
    // lock the moment the foreign session releases it.
    let url = db.url().to_owned();
    let newcomer = tokio::spawn(async move {
        let session = flakeradar_db::connect_session(&url, DbSettings::default())
            .await
            .expect("the replica's session opens");
        session
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT pg_advisory_lock($1)",
                [WORKER_LOCK_KEY.into()],
            ))
            .await
            .expect("the replica waits for and takes the processor lock");
        session
    });
    wait_until("the replica queued for the processor lock", || async {
        processor_lock_is_requested(&db).await
    })
    .await;
    release_processor_lock(foreign).await;
    let replica = newcomer.await.expect("the replica's task finished");
    assert_eq!(
        flakeradar_db::processor_lock_holder(db.connection(), WORKER_LOCK_KEY)
            .await
            .expect("the holder read runs"),
        Some(DATABASE_APPLICATION_NAME.to_owned()),
        "the replica holds the processor lock"
    );

    // The standby sees a FlakeRadar holder and logs the end of the outage once.
    step.allow_one();
    step.next_wait().await;
    assert_eq!(counted.try_locks(), 3);
    assert_eq!(
        log.lines_holding("the Report processor lock outage ended")
            .len(),
        1,
        "the end of the outage is logged once: {}",
        log.lines()
    );
    assert!(
        log.lines_holding("not FlakeRadar holds the Report processor lock")
            .len()
            == 1,
        "the warning is not repeated after the outage: {}",
        log.lines()
    );
    assert!(!worker.is_leader(), "the FlakeRadar replica keeps the lock");

    // Later standby attempts under the replica neither warn nor end the outage
    // again.
    step.allow_one();
    step.next_wait().await;
    assert_eq!(counted.try_locks(), 4);
    assert_eq!(
        log.lines_holding("the Report processor lock outage ended")
            .len(),
        1,
        "the end stays once per outage: {}",
        log.lines()
    );
    worker.stop().await;
    release_processor_lock(replica).await;
}

#[tokio::test]
async fn another_flakeradar_holding_the_lock_never_warns() {
    let db = TestDb::new().await.expect("a test database");
    let holder = hold_processor_lock(&db, "flakeradar").await;
    let counted = Arc::new(CountingLock::new(&db));
    let monotonic = Arc::new(ManualMonotonic::default());
    let worker = standby_under(&db, &counted, &monotonic);
    let log = CapturedLog::install();
    Arc::clone(&worker).start().await;

    wait_until("the worker tried the taken lock", || async {
        counted.try_locks() >= 2
    })
    .await;
    let before = counted.try_locks();
    monotonic.set(61.0);
    wait_until(
        "the worker retried the taken lock past the threshold",
        || async { counted.try_locks() >= before + 3 },
    )
    .await;
    assert!(
        log.lines_holding("not FlakeRadar holds the Report processor lock")
            .is_empty(),
        "another FlakeRadar replica is a working leader: {}",
        log.lines()
    );
    assert!(!worker.is_leader(), "only one replica leads");
    worker.stop().await;
    release_processor_lock(holder).await;
}

#[tokio::test]
async fn a_failed_lock_holder_lookup_neither_warns_nor_stops_standby() {
    let db = TestDb::new().await.expect("a test database");
    let holder = hold_processor_lock(&db, "foreign-holder").await;
    // A worker pool of its own, closed so the holder lookup fails while the
    // dedicated lock session still sees the lock taken.
    let pool = flakeradar_db::connect(db.url(), DbSettings::default())
        .await
        .expect("the worker's own pool opens");
    pool.clone()
        .close()
        .await
        .expect("the worker's pool closes");
    let counted = Arc::new(CountingLock::new(&db));
    let monotonic = Arc::new(ManualMonotonic::default());
    let worker = Arc::new(
        ReportWorker::new(pool, shared_lock(&counted), processing(), fast())
            .with_processor(shared_processor(&Arc::new(ScriptedProcessor::empty())))
            .with_monotonic(shared_monotonic(&monotonic)),
    );
    let log = CapturedLog::install();
    Arc::clone(&worker).start().await;
    wait_until("the worker tried the taken lock", || async {
        counted.try_locks() >= 2
    })
    .await;
    let before = counted.try_locks();
    monotonic.set(61.0);
    wait_until("the worker retried the taken lock", || async {
        counted.try_locks() >= before + 3
    })
    .await;
    assert!(
        log.lines_holding("not FlakeRadar holds the Report processor lock")
            .is_empty(),
        "an unreadable lock holder is not named foreign: {}",
        log.lines()
    );
    assert!(!worker.is_leader(), "the worker stays on standby");
    worker.stop().await;
    release_processor_lock(holder).await;
}

#[tokio::test]
async fn a_failed_holder_lookup_after_the_warning_keeps_the_warning() {
    let db = TestDb::new().await.expect("a test database");
    let holder = hold_processor_lock(&db, "foreign-holder").await;
    let pool = flakeradar_db::connect(db.url(), DbSettings::default())
        .await
        .expect("the worker's own pool opens");
    let counted = Arc::new(CountingLock::new(&db));
    let monotonic = Arc::new(ManualMonotonic::default());
    let worker = Arc::new(
        ReportWorker::new(pool.clone(), shared_lock(&counted), processing(), fast())
            .with_processor(shared_processor(&Arc::new(ScriptedProcessor::empty())))
            .with_monotonic(shared_monotonic(&monotonic)),
    );
    let log = CapturedLog::install();
    Arc::clone(&worker).start().await;
    wait_until("the worker tried the taken lock", || async {
        counted.try_locks() >= 2
    })
    .await;
    let before = counted.try_locks();
    monotonic.set(61.0);
    wait_until("the foreign holder is warned", || async {
        counted.try_locks() >= before + 2
            && log
                .lines_holding("not FlakeRadar holds the Report processor lock")
                .len()
                == 1
    })
    .await;
    pool.close().await.expect("the worker's pool closes");
    let before = counted.try_locks();
    wait_until("the worker retried after its pool closed", || async {
        counted.try_locks() >= before + 2
    })
    .await;
    assert_eq!(
        log.lines_holding("not FlakeRadar holds the Report processor lock")
            .len(),
        1,
        "a failed lookup keeps the warning: {}",
        log.lines()
    );
    assert!(!worker.is_leader(), "the worker stays on standby");
    worker.stop().await;
    release_processor_lock(holder).await;
}

/// A processor that answers one claimed Report after another, an endless backlog.
#[derive(Debug)]
struct AlwaysSomeProcessor {
    claims: Arc<AtomicUsize>,
}

impl AlwaysSomeProcessor {
    /// A processor with a backlog that never drains.
    #[must_use]
    fn new() -> Self {
        Self {
            claims: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// How many claims the worker made.
    #[must_use]
    fn claims(&self) -> usize {
        self.claims.load(Ordering::SeqCst)
    }
}

impl ReportProcessor for AlwaysSomeProcessor {
    fn process_next(
        &self,
        _pool: DatabaseConnection,
        _settings: ProcessingSettings,
    ) -> BoxFuture<'static, Result<Option<ProcessOutcome>, DbError>> {
        let claims = Arc::clone(&self.claims);
        Box::pin(async move {
            claims.fetch_add(1, Ordering::SeqCst);
            Ok(Some(ProcessOutcome {
                report_id: 1,
                status: ReportStatus::Pending,
                run_id: None,
                counts: None,
                touched_test_ids: Vec::new(),
                error: None,
                touched_job_ids: Vec::new(),
                tier_changes: Vec::new(),
                retry_count: 0,
                trace: None,
                repo: None,
                project: None,
            }))
        })
    }
}

/// A processor whose first claim panics, a bug that ends the worker loop.
#[derive(Debug)]
struct PanickingProcessor;

impl ReportProcessor for PanickingProcessor {
    fn process_next(
        &self,
        _pool: DatabaseConnection,
        _settings: ProcessingSettings,
    ) -> BoxFuture<'static, Result<Option<ProcessOutcome>, DbError>> {
        Box::pin(async { panic!("the test processor panicked on purpose") })
    }
}

/// A processor whose every claim fails at the database, a persistent outage.
#[derive(Debug, Default)]
struct AlwaysErrProcessor;

impl ReportProcessor for AlwaysErrProcessor {
    fn process_next(
        &self,
        _pool: DatabaseConnection,
        _settings: ProcessingSettings,
    ) -> BoxFuture<'static, Result<Option<ProcessOutcome>, DbError>> {
        Box::pin(async {
            Err(DbError::Database(sea_orm::DbErr::Custom(
                "a persistent processing failure".to_owned(),
            )))
        })
    }
}

/// A lock session that elects at once and fails every liveness check.
#[derive(Debug, Default)]
struct DeadLock {
    try_locks: AtomicUsize,
    checks: AtomicUsize,
}

impl DeadLock {
    /// A session whose check always fails, like a lock connection that died.
    #[must_use]
    fn new() -> Self {
        Self::default()
    }

    /// How many liveness checks were asked for.
    #[must_use]
    fn checks(&self) -> usize {
        self.checks.load(Ordering::SeqCst)
    }
}

impl LockSession for DeadLock {
    fn try_lock(&self) -> BoxFuture<'_, Result<bool, DbError>> {
        self.try_locks.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(true) })
    }

    fn check(&self) -> BoxFuture<'_, Result<(), DbError>> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Err(DbError::Database(sea_orm::DbErr::Custom(
                "the lock connection died".to_owned(),
            )))
        })
    }

    fn unlock(&self) -> BoxFuture<'_, Result<(), DbError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn a_leader_with_a_backlog_checks_its_lock_between_reports() {
    let db = TestDb::new().await.expect("a test database");
    let processor = Arc::new(AlwaysSomeProcessor::new());
    let lock = Arc::new(DeadLock::new());
    let worker = Arc::new(
        worker(&db, shared_lock(&lock), fast()).with_processor(shared_processor(&processor)),
    );
    Arc::clone(&worker).start().await;

    // The lock's check runs on a backlog as well as on an empty queue, so a
    // leader whose lock connection died stops claiming at once instead of
    // draining Reports alongside the standby that took the lock.
    wait_until("the failing lock check stopped the claims", || async {
        lock.checks() >= 1 && processor.claims() == 0
    })
    .await;
    worker.stop().await;
}

#[tokio::test]
async fn a_persistent_process_error_backs_off_up_to_the_cap() {
    let db = TestDb::new().await.expect("a test database");
    let processor = Arc::new(AlwaysErrProcessor);
    let waiter = Arc::new(RecordingWaiter::default());
    let lock = Arc::new(CountingLock::new(&db));
    let settings = WorkerSettings {
        poll: Duration::from_millis(1),
        standby: Duration::from_millis(1),
        prune_interval: Duration::from_secs(3600),
        max_backoff: Duration::from_millis(8),
    };
    let worker = Arc::new(
        worker(&db, lock, settings)
            .with_processor(shared_processor(&processor))
            .with_waiter(shared_waiter(&waiter)),
    );
    Arc::clone(&worker).start().await;

    wait_until("the backoff reached its cap", || async {
        waiter
            .waits()
            .iter()
            .any(|wait| *wait >= settings.max_backoff)
    })
    .await;
    worker.stop().await;

    // The consecutive failures wait `poll * 2^n`, so the waits grow up to the
    // cap instead of staying at one poll.
    let waits: Vec<Duration> = waiter.waits();
    assert!(
        waits.windows(2).all(|pair| pair[1] >= pair[0]),
        "the waits grow, not stay flat: {waits:?}"
    );
    assert!(
        waits.contains(&settings.max_backoff),
        "a wait reaches the cap: {waits:?}"
    );
}

#[tokio::test]
async fn a_second_start_of_a_running_run_starts_no_second_loop() {
    // The run counts its own loops, so a second `start` that spawned is seen
    // rather than merely waited for: `stop` awaits the loop it was given, and a
    // second spawn leaves the first running with nothing to stop it.
    let loops = Arc::new(AtomicUsize::new(0));
    let run = LeaderRun::new();

    let counted = Arc::clone(&loops);
    run.start(move |stop| async move {
        counted.fetch_add(1, Ordering::SeqCst);
        stop.cancelled().await;
    })
    .await;
    wait_until("the first loop ran", || async {
        loops.load(Ordering::SeqCst) >= 1
    })
    .await;

    let counted = Arc::clone(&loops);
    run.start(move |stop| async move {
        counted.fetch_add(1, Ordering::SeqCst);
        stop.cancelled().await;
    })
    .await;
    run.stop().await.expect("the run stops");

    assert_eq!(
        loops.load(Ordering::SeqCst),
        1,
        "a start while a loop is going is a no-op"
    );
}

#[tokio::test]
async fn a_run_starts_again_after_the_stop() {
    // A `CancellationToken` cannot be reset, so a run that kept its old token
    // would end the moment a re-elected leader started it a second time.
    let loops = Arc::new(AtomicUsize::new(0));
    let run = LeaderRun::new();
    for round in 1..=2 {
        let counted = Arc::clone(&loops);
        run.start(move |stop| async move {
            counted.fetch_add(1, Ordering::SeqCst);
            stop.cancelled().await;
        })
        .await;
        wait_until("this round's loop ran", || async {
            loops.load(Ordering::SeqCst) >= round
        })
        .await;
        run.stop().await.expect("the run stops");
    }
    assert_eq!(
        loops.load(Ordering::SeqCst),
        2,
        "each run after a stop loops"
    );
}

#[tokio::test]
async fn a_run_whose_loop_panicked_is_reported_when_it_is_stopped() {
    let run = LeaderRun::new();
    run.start(|stop| async move {
        stop.cancelled().await;
        panic!("the test's loop panicked on purpose");
    })
    .await;
    assert!(run.is_running(), "the run is going until it is stopped");

    let answer = run.stop().await;
    assert!(
        answer.is_err(),
        "the panic is reported rather than hidden: {answer:?}"
    );
    assert!(!run.is_running(), "a stopped run is not going");
}

#[tokio::test]
async fn winning_the_lock_after_a_warned_outage_ends_the_outage_once() {
    let db = TestDb::new().await.expect("a test database");
    let foreign = hold_processor_lock(&db, "foreign-holder").await;
    let counted = Arc::new(CountingLock::new(&db));
    let monotonic = Arc::new(ManualMonotonic::default());
    let step = Arc::new(StepWaiter::new());
    let processor = Arc::new(ScriptedProcessor::empty());
    let worker = Arc::new(
        worker(&db, shared_lock(&counted), fast())
            .with_processor(shared_processor(&processor))
            .with_monotonic(shared_monotonic(&monotonic))
            .with_waiter(shared_waiter(&step)),
    );
    let log = CapturedLog::install();
    Arc::clone(&worker).start().await;

    step.next_wait().await;
    monotonic.set(61.0);
    step.allow_one();
    step.next_wait().await;
    assert_eq!(
        log.lines_holding("not FlakeRadar holds the Report processor lock")
            .len(),
        1,
        "the outage is warned: {}",
        log.lines()
    );

    // The lock is free before the next attempt, so this worker wins it without
    // another look at the holder.
    release_processor_lock(foreign).await;
    step.allow_one();
    step.next_wait().await;
    assert!(worker.is_leader(), "the worker leads");
    assert_eq!(
        log.lines_holding("the Report processor lock outage ended")
            .len(),
        1,
        "the end of the outage is logged once: {}",
        log.lines()
    );
    worker.stop().await;
}
