//! How database statement spans reach the trace layer, and never stdout.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the layer under test sees the wrong spans"
)]

use std::sync::{Arc, Mutex, PoisonError};

use flakeradar::telemetry::layers::{stdout_filter, trace_filter};
use flakeradar::telemetry::spans::{self, TARGET};
use flakeradar::worker::ReportProcessor as _;
use flakeradar_core::model::ReportStatus;
use flakeradar_db::processing::{ProcessOutcome, ProcessingSettings};
use flakeradar_test_support::{TestDb, make_junit, make_project, make_report};
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider, SpanData, SpanExporter};
use sea_orm::{ConnectionTrait as _, DbBackend, Statement};
use tracing::Instrument as _;
use tracing::span::{Attributes, Id};
use tracing::{Metadata, Subscriber};
use tracing_subscriber::filter::filter_fn;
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

/// Keeps what the export layer hands to the wire.
#[derive(Debug, Clone, Default)]
struct Exported(Arc<Mutex<Vec<SpanData>>>);

impl SpanExporter for Exported {
    fn export(&self, batch: Vec<SpanData>) -> impl Future<Output = OTelSdkResult> + Send {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(batch);
        std::future::ready(Ok(()))
    }
}

/// Runs `work` under an always-on export layer and answers its spans.
async fn exported_spans_with<T>(work: impl Future<Output = T>) -> (Vec<SpanData>, T) {
    let exported = Exported::default();
    let provider = SdkTracerProvider::builder()
        .with_sampler(Sampler::AlwaysOn)
        .with_simple_exporter(exported.clone())
        .build();
    let layer = tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("test"))
        .with_filter(filter_fn(|metadata: &Metadata<'_>| {
            metadata.target() == TARGET
        }));
    let subscriber = Registry::default().with(layer);
    let guard = tracing::subscriber::set_default(subscriber);
    let outcome = work.await;
    drop(guard);
    let spans = exported
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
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
        flakeradar::worker::DatabaseProcessor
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
        report_span.links.links[0]
            .span_context
            .trace_id()
            .to_string(),
        "0af7651916cd43dd8448eb211c80319c"
    );
    let trace = report_span.span_context.trace_id().to_string();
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
                .any(|span| span.name == name && span.span_context.trace_id().to_string() == trace),
            "the {name} operation sits in the processing trace: {:?}",
            spans
                .iter()
                .map(|span| span.name.clone())
                .collect::<Vec<_>>()
        );
    }
    let outcome_field = report_span
        .attributes
        .iter()
        .find(|pair| pair.key.as_str() == "report.outcome")
        .expect("the outcome is recorded");
    assert!(
        matches!(&outcome_field.value, opentelemetry::Value::String(value) if value.as_str() == "processed"),
        "{:?}",
        outcome_field.value
    );
    assert_eq!(
        outcome.trace,
        Some(format!(
            "00-{trace}-{}-01",
            report_span.span_context.span_id()
        ))
    );

    let (spans, idle) = exported_spans_with(async {
        flakeradar::worker::DatabaseProcessor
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
        flakeradar::worker::DatabaseProcessor
            .process_next(db.connection().clone(), ProcessingSettings::default())
            .await
    })
    .await;
    assert!(answer.is_err(), "the commit failed");
    let report = spans
        .iter()
        .find(|span| span.name == spans::REPORT)
        .expect("the processing span was exported");
    let outcome = report
        .attributes
        .iter()
        .find(|pair| pair.key.as_str() == "report.outcome")
        .expect("the outcome is recorded");
    assert!(
        matches!(&outcome.value, opentelemetry::Value::String(value) if value.as_str() == "error"),
        "{:?}",
        outcome.value
    );
}
