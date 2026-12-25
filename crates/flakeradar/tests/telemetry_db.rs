//! How database statement spans reach the trace layer, and never stdout.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the layer under test sees the wrong spans"
)]

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use flakeradar::telemetry::export::Telemetry;
use flakeradar::telemetry::layers::{stdout_filter, trace_filter};
use flakeradar::telemetry::spans;
use flakeradar::worker::{DatabaseProcessor, ReportProcessor as _};
use flakeradar_core::dto::{PipelineReportIn, pipeline_body};
use flakeradar_core::model::ReportStatus;
use flakeradar_db::processing::{ProcessOutcome, ProcessingSettings};
use flakeradar_test_support::{
    Collector, ReceivedSpan, TestDb, flushed, make_junit, make_project, make_report, telemetry,
    wait_until,
};
use sea_orm::{ConnectionTrait as _, DbBackend, Statement, TransactionTrait as _};
use tracing::Instrument as _;
use tracing::Subscriber;
use tracing::span::{Attributes, Id};
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use tracing_subscriber::{EnvFilter, Layer, Registry};

/// The names of the spans one layer saw open.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<&'static str>>>);

impl Seen {
    fn take(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl<S: Subscriber> Layer<S> for Seen {
    fn on_new_span(&self, attrs: &Attributes<'_>, _id: &Id, _ctx: Context<'_, S>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(attrs.metadata().name());
    }
}

/// Runs one query and answers what stdout and the trace layer saw.
async fn statement_under_span(
    db: &TestDb,
    inside_span: bool,
) -> (Vec<&'static str>, Vec<&'static str>) {
    let stdout = Seen::default();
    let trace_layer = Seen::default();
    let subscriber = Registry::default()
        .with(
            stdout
                .clone()
                .with_filter(stdout_filter(EnvFilter::new("info"))),
        )
        .with(trace_layer.clone().with_filter(trace_filter()));
    let dispatch = tracing::Dispatch::new(subscriber);
    let _guard = tracing::dispatcher::set_default(&dispatch);
    let query = async {
        db.connection()
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT 1 AS value".to_owned(),
            ))
            .await
            .expect("the query answers");
    };
    if inside_span {
        query
            .instrument(spans::server(&axum::http::Method::GET, None))
            .await;
    } else {
        query.await;
    }
    (stdout.take(), trace_layer.take())
}

#[tokio::test(flavor = "current_thread")]
async fn a_statement_span_is_traced_under_our_span_and_never_printed() {
    let db = TestDb::new().await.expect("a test database");
    let (stdout, traces) = statement_under_span(&db, true).await;
    assert!(
        traces.iter().any(|name| name.starts_with("sea_orm.")),
        "SeaORM's statement span is traced under the request: {traces:?}"
    );
    assert!(
        !stdout.iter().any(|name| name.starts_with("sea_orm.")),
        "no statement span reaches stdout: {stdout:?}"
    );

    let (stdout, traces) = statement_under_span(&db, false).await;
    assert!(
        !traces.iter().any(|name| name.starts_with("sea_orm.")),
        "a statement outside any of our spans is not traced: {traces:?}"
    );
    assert!(
        !stdout.iter().any(|name| name.starts_with("sea_orm.")),
        "a statement outside any of our spans stays off stdout: {stdout:?}"
    );
}

/// Runs `work` under the production telemetry stack and answers its spans.
async fn exported_spans_with<T>(work: impl Future<Output = T>) -> (Vec<ReceivedSpan>, T) {
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let outcome = work.await;
    flushed(&test);
    let spans = collector.spans();
    test.into_telemetry()
        .shutdown(Duration::from_millis(100))
        .await;
    (spans, outcome)
}

#[tokio::test(flavor = "current_thread")]
async fn a_claimed_report_opens_a_linked_trace_and_an_idle_poll_opens_none() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let report = make_report(&project, project.repo_id)
        .body(&make_junit(&[("t", "passed")]))
        .create(&db)
        .await;
    let upload = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
    let updated = db
        .connection()
        .execute_unprepared(&format!(
            "UPDATE reports SET trace_context = '{upload}' WHERE id = {}",
            report.id
        ))
        .await
        .expect("the trace context stores");
    assert_eq!(updated.rows_affected(), 1);

    let (spans, outcome) = exported_spans_with::<ProcessOutcome>(async {
        DatabaseProcessor::default()
            .process_next(db.connection().clone(), ProcessingSettings::default())
            .await
            .expect("the claim answers")
            .expect("one Report is pending")
    })
    .await;
    assert_eq!(outcome.status, ReportStatus::Processed);
    assert!(outcome.trace.is_some());
    let report_span = spans
        .iter()
        .find(|span| span.name == spans::REPORT)
        .expect("the processing span was exported");
    assert_eq!(
        report_span.links.first().map(|link| link.0.as_str()),
        Some("0af7651916cd43dd8448eb211c80319c")
    );
    let trace = report_span.trace_id.clone();
    for name in [
        "parse report",
        "store run",
        "store executions",
        "rescore",
        "finish report",
    ] {
        assert!(
            spans
                .iter()
                .any(|span| span.name == name && span.trace_id == trace),
            "the {name} operation sits in the processing trace: {:?}",
            spans
                .iter()
                .map(|span| span.name.clone())
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(
        report_span
            .attributes
            .get("report.outcome")
            .map(String::as_str),
        Some("processed")
    );
    assert_eq!(
        outcome.trace,
        Some(format!("00-{trace}-{}-01", report_span.span_id))
    );

    let (spans, idle) = exported_spans_with(async {
        DatabaseProcessor::default()
            .process_next(db.connection().clone(), ProcessingSettings::default())
            .await
            .expect("the claim answers")
    })
    .await;
    assert!(idle.is_none(), "the queue is empty");
    assert!(
        spans.is_empty(),
        "an idle poll opens no span: {:?}",
        spans.len()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_commit_failure_records_the_error_outcome_and_nothing_is_lost() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    make_report(&project, project.repo_id)
        .body(&make_junit(&[("t", "passed")]))
        .create(&db)
        .await;
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION refuse_report_commit() RETURNS trigger LANGUAGE plpgsql AS \
               $$ BEGIN RAISE EXCEPTION 'the Report commit is refused'; END $$;\
             CREATE CONSTRAINT TRIGGER refuse_report_commit AFTER INSERT OR UPDATE ON reports \
               DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
               EXECUTE FUNCTION refuse_report_commit();",
        )
        .await
        .expect("the deferred trigger is added");
    let (spans, answer) = exported_spans_with::<Result<Option<ProcessOutcome>, _>>(async {
        DatabaseProcessor::default()
            .process_next(db.connection().clone(), ProcessingSettings::default())
            .await
    })
    .await;
    assert!(answer.is_err(), "the commit failed");
    let report = spans
        .iter()
        .find(|span| span.name == spans::REPORT)
        .expect("the processing span was exported");
    assert_eq!(
        report.attributes.get("report.outcome").map(String::as_str),
        Some("error")
    );
}

/// A migrated database with one pending Report and a probe view over `repos`.
async fn scope_probe_db() -> TestDb {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/app")
        .project("backend")
        .create(&db)
        .await;
    make_report(&project, project.repo_id)
        .body(&make_junit(&[("t", "passed")]))
        .create(&db)
        .await;
    db.connection()
        .execute_unprepared(
            "CREATE TABLE scope_reads (n integer);
             INSERT INTO scope_reads VALUES (0);
             CREATE FUNCTION mark_scope_read() RETURNS boolean LANGUAGE plpgsql AS
               $$ BEGIN UPDATE scope_reads SET n = n + 1; RETURN true; END $$;
             ALTER TABLE repos RENAME TO repos_real;
             CREATE VIEW repos AS SELECT * FROM repos_real WHERE mark_scope_read();",
        )
        .await
        .expect("the scope probe installs");
    db
}

/// How many times `scope_probe_db`'s view has been scanned.
async fn scope_reads(db: &TestDb) -> i32 {
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT n FROM scope_reads".to_owned(),
        ))
        .await
        .expect("the counter reads")
        .expect("one row");
    row.try_get::<i32>("", "n").expect("a count")
}

#[tokio::test(flavor = "current_thread")]
async fn report_names_are_read_only_when_the_processing_span_is_enabled() {
    let db = scope_probe_db().await;
    let off = Telemetry::off().dispatch(EnvFilter::new("info"), std::io::sink);
    let guard = tracing::dispatcher::set_default(&off);
    let outcome = DatabaseProcessor::default()
        .process_next(db.connection().clone(), ProcessingSettings::default())
        .await
        .expect("the claim answers")
        .expect("one Report is pending");
    drop(guard);
    assert_eq!(
        outcome.status,
        ReportStatus::Processed,
        "processing works with export off"
    );
    assert!(outcome.repo.is_none(), "no names are kept with export off");
    let off_reads = scope_reads(&db).await;

    let db = scope_probe_db().await;
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let outcome = DatabaseProcessor::default()
        .process_next(db.connection().clone(), ProcessingSettings::default())
        .await
        .expect("the claim answers")
        .expect("one Report is pending");
    flushed(&test);
    assert_eq!(outcome.status, ReportStatus::Processed);
    assert_eq!(
        scope_reads(&db).await,
        off_reads + 1,
        "only the enabled processing span reads the Repo and Project names"
    );
    let report = collector
        .spans()
        .into_iter()
        .find(|span| span.name == spans::REPORT)
        .expect("the processing span was exported");
    assert_eq!(
        report.attributes.get("repo").map(String::as_str),
        Some("acme/app")
    );
    assert_eq!(
        report.attributes.get("project").map(String::as_str),
        Some("backend")
    );
    test.into_telemetry()
        .shutdown(Duration::from_millis(100))
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_pipeline_report_names_its_repo_without_a_project_on_the_processing_span() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/app")
        .project("backend")
        .create(&db)
        .await;
    let payload: PipelineReportIn = serde_json::from_value(serde_json::json!({
        "repo": "acme/app",
        "provider": "github",
        "pipeline": ".github/workflows/ci.yml",
        "commit_sha": "sha1",
        "branch": "main",
        "default_branch": "main",
        "ci_run_id": "1",
        "ci_run_attempt": 1,
        "jobs": [{"ci_job_id": "1", "name": "test", "status": "passed"}]
    }))
    .expect("the pipeline report fixture deserializes");
    make_report(&project, project.repo_id)
        .kind("pipeline")
        .body(&pipeline_body(&payload))
        .create(&db)
        .await;

    let (spans, outcome) = exported_spans_with::<ProcessOutcome>(async {
        DatabaseProcessor::default()
            .process_next(db.connection().clone(), ProcessingSettings::default())
            .await
            .expect("the claim answers")
            .expect("one Report is pending")
    })
    .await;
    assert_eq!(outcome.status, ReportStatus::Processed);
    assert_eq!(outcome.repo.as_deref(), Some("acme/app"));
    assert_eq!(outcome.project, None);
    let report = spans
        .iter()
        .find(|span| span.name == spans::REPORT)
        .expect("the processing span was exported");
    assert_eq!(
        report.attributes.get("repo").map(String::as_str),
        Some("acme/app")
    );
    assert!(!report.attributes.contains_key("project"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_repo_that_vanished_before_the_scope_read_keeps_the_report_processing() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/app")
        .project("backend")
        .create(&db)
        .await;
    let report = make_report(&project, project.repo_id)
        .body(&make_junit(&[("t", "passed")]))
        .create(&db)
        .await;
    db.connection()
        .execute_unprepared(&format!(
            "ALTER TABLE repos RENAME TO repos_real; \
             CREATE VIEW repos AS SELECT * FROM repos_real WHERE id <> {};",
            report.repo_id
        ))
        .await
        .expect("the probe view hides the repo");

    let (spans, outcome) = exported_spans_with::<ProcessOutcome>(async {
        DatabaseProcessor::default()
            .process_next(db.connection().clone(), ProcessingSettings::default())
            .await
            .expect("the claim answers")
            .expect("one Report is pending")
    })
    .await;
    assert_eq!(outcome.status, ReportStatus::Processed);
    assert_eq!(outcome.repo, None);
    assert_eq!(outcome.project, None);
    let report = spans
        .iter()
        .find(|span| span.name == spans::REPORT)
        .expect("the processing span was exported");
    assert!(!report.attributes.contains_key("repo"));
    assert!(!report.attributes.contains_key("project"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_scope_read_records_an_error_on_the_processing_span() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/app")
        .project("backend")
        .create(&db)
        .await;
    make_report(&project, project.repo_id)
        .body(&make_junit(&[("t", "passed")]))
        .create(&db)
        .await;
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION refuse_scope_read() RETURNS boolean LANGUAGE plpgsql AS \
               $$ BEGIN RAISE EXCEPTION 'the scope read is refused'; END $$; \
             ALTER TABLE repos RENAME TO repos_real; \
             CREATE VIEW repos AS SELECT * FROM repos_real WHERE refuse_scope_read();",
        )
        .await
        .expect("the failing view is installed");

    let (spans, answer) = exported_spans_with::<Result<Option<ProcessOutcome>, _>>(async {
        DatabaseProcessor::default()
            .process_next(db.connection().clone(), ProcessingSettings::default())
            .await
    })
    .await;
    assert!(
        matches!(answer, Err(flakeradar_db::DbError::Database(_))),
        "the scope read fails: {answer:?}"
    );
    let report = spans
        .iter()
        .find(|span| span.name == spans::REPORT)
        .expect("the processing span was exported");
    assert_eq!(
        report.attributes.get("report.outcome").map(String::as_str),
        Some("error")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancelled_processing_records_the_aborted_outcome() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    make_report(&project, project.repo_id)
        .body(&make_junit(&[("t", "passed")]))
        .create(&db)
        .await;
    let blocker = db
        .connection()
        .begin()
        .await
        .expect("a blocking transaction");
    blocker
        .execute_unprepared("LOCK TABLE repos IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the Repo table locks");
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let handle = tokio::spawn(
        DatabaseProcessor::default()
            .process_next(db.connection().clone(), ProcessingSettings::default()),
    );
    wait_until("the processing scope query waits on the lock", || async {
        let row = db
            .connection()
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT count(*)::bigint AS waiting FROM pg_locks \
                 WHERE NOT granted AND relation = 'repos'::regclass"
                    .to_owned(),
            ))
            .await
            .expect("pg_locks reads")
            .expect("one row");
        row.try_get::<i64>("", "waiting").expect("a count") >= 1
    })
    .await;
    handle.abort();
    let _ = handle.await;
    blocker.rollback().await.expect("the lock is released");
    flushed(&test);

    let report = collector
        .spans()
        .into_iter()
        .find(|span| span.name == spans::REPORT)
        .expect("the processing span was exported");
    assert_eq!(
        report.attributes.get("report.outcome").map(String::as_str),
        Some("aborted")
    );
    test.into_telemetry()
        .shutdown(Duration::from_millis(100))
        .await;
}
