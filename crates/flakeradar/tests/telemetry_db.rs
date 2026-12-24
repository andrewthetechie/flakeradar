//! How database statement spans reach the trace layer, and never stdout.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the layer under test sees the wrong spans"
)]

use std::sync::{Arc, Mutex, PoisonError};

use flakeradar::telemetry::layers::{stdout_filter, trace_filter};
use flakeradar::telemetry::spans;
use flakeradar_test_support::TestDb;
use sea_orm::{ConnectionTrait as _, DbBackend, Statement};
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
async fn statement_under_span(db: &TestDb, traced: bool) -> (Vec<&'static str>, Vec<&'static str>) {
    let stdout = Seen::default();
    let traces = Seen::default();
    let subscriber = Registry::default()
        .with(
            stdout
                .clone()
                .with_filter(stdout_filter(EnvFilter::new("info"))),
        )
        .with(traces.clone().with_filter(trace_filter()));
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
    if traced {
        query
            .instrument(spans::server(&axum::http::Method::GET, None))
            .await;
    } else {
        query.await;
    }
    (stdout.take(), traces.take())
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
