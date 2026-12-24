//! Which spans and events each subscriber layer sees.
//!
//! Every layer has its own filter and the registry has none, so `RUST_LOG`
//! changes stdout and the exported logs and never removes a trace or a metric.

// Rust guideline compliant 2026-07-21

use tracing::{Level, Metadata, Subscriber};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::{FilterExt as _, dynamic_filter_fn, filter_fn};
use tracing_subscriber::layer::{Context, Filter};
use tracing_subscriber::registry::LookupSpan;

use super::spans::TARGET;

/// Whether `metadata` is the span `SeaORM` opens for one statement.
fn is_statement(metadata: &Metadata<'_>) -> bool {
    metadata.is_span()
        && *metadata.level() == Level::INFO
        && metadata.target().starts_with("sea_orm::")
}

/// Whether `metadata` is a span that is traced: one of this server's, or a
/// statement under one of them.
fn is_traced<S>(metadata: &Metadata<'_>, context: &Context<'_, S>) -> bool
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    if !metadata.is_span() {
        return false;
    }
    if metadata.target() == TARGET {
        return true;
    }
    is_statement(metadata)
        && context.lookup_current().is_some_and(|current| {
            current
                .scope()
                .any(|span| span.metadata().target() == TARGET)
        })
}

/// Stdout: what `filter` lets through, without the exported and statement spans.
pub fn stdout_filter<S>(filter: EnvFilter) -> impl Filter<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    filter.and(filter_fn(|metadata| {
        metadata.target() != TARGET && !is_statement(metadata)
    }))
}

/// Exported logs: this server's own events that `filter` lets through.
///
/// An event on [`TARGET`] is a measurement and never a log record.
pub fn log_filter<S>(filter: EnvFilter) -> impl Filter<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    filter.and(filter_fn(|metadata| {
        metadata.target().starts_with("flakeradar") && metadata.target() != TARGET
    }))
}

/// Exported traces.
#[must_use]
pub fn trace_filter<S>() -> impl Filter<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    dynamic_filter_fn(is_traced::<S>)
}

/// Metrics: the traced spans, and the events on [`TARGET`].
#[must_use]
pub fn metrics_filter<S>() -> impl Filter<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    dynamic_filter_fn(|metadata, context: &Context<'_, S>| {
        metadata.target() == TARGET || is_traced(metadata, context)
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing::{Event, Subscriber, span};
    use tracing_subscriber::layer::{Context, SubscriberExt as _};
    use tracing_subscriber::{EnvFilter, Layer, Registry};

    use super::{log_filter, metrics_filter, stdout_filter, trace_filter};
    use crate::telemetry::spans::TARGET;

    /// The names of the spans and events one layer saw.
    #[derive(Clone, Default)]
    struct Seen(Arc<Mutex<Vec<&'static str>>>);

    impl<S: Subscriber> Layer<S> for Seen {
        fn on_new_span(&self, attrs: &span::Attributes<'_>, _id: &span::Id, _ctx: Context<'_, S>) {
            self.0.lock().expect("seen").push(attrs.metadata().name());
        }

        fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
            self.0.lock().expect("seen").push(event.metadata().name());
        }
    }

    impl Seen {
        fn take(&self) -> Vec<&'static str> {
            std::mem::take(&mut self.0.lock().expect("seen"))
        }
    }

    /// The request log's span, an exported span, database spans inside and
    /// outside it, a library's span and two events.
    fn work() {
        let _request = tracing::info_span!(target: "flakeradar::middleware", "request").entered();
        drop(tracing::info_span!(target: "sea_orm::database::x", "sea_orm.orphan"));
        let _ours = tracing::info_span!(target: TARGET, "http.server").entered();
        let _operation = tracing::info_span!(target: TARGET, "list tests").entered();
        drop(tracing::info_span!(target: "sea_orm::database::x", "sea_orm.query_all"));
        drop(tracing::trace_span!(target: "sea_orm::database::x", "query_all_raw"));
        drop(tracing::info_span!(target: "rmcp::service", "serve_inner"));
        tracing::warn!(name: "own.event", target: "flakeradar::x", "own");
        tracing::warn!(name: "library.event", target: "sqlx::query", "theirs");
        tracing::info!(name: "measure.event", target: TARGET, "measured");
    }

    /// What `work` shows each layer under `rust_log`.
    fn seen(rust_log: &str) -> [Vec<&'static str>; 4] {
        let [stdout, logs, traces, metrics] = <[Seen; 4]>::default();
        let subscriber = Registry::default()
            .with(
                stdout
                    .clone()
                    .with_filter(stdout_filter(EnvFilter::new(rust_log))),
            )
            .with(
                logs.clone()
                    .with_filter(log_filter(EnvFilter::new(rust_log))),
            )
            .with(traces.clone().with_filter(trace_filter()))
            .with(metrics.clone().with_filter(metrics_filter()));
        tracing::subscriber::with_default(subscriber, work);
        [stdout.take(), logs.take(), traces.take(), metrics.take()]
    }

    #[test]
    fn each_layer_sees_only_its_own_spans_and_events() {
        let [stdout, logs, traces, metrics] = seen("trace");
        assert_eq!(
            stdout,
            [
                "request",
                "query_all_raw",
                "serve_inner",
                "own.event",
                "library.event"
            ]
        );
        assert!(logs.contains(&"own.event"), "{logs:?}");
        assert!(!logs.contains(&"library.event"), "{logs:?}");
        assert!(!logs.contains(&"measure.event"), "{logs:?}");
        assert_eq!(traces, ["http.server", "list tests", "sea_orm.query_all"]);
        assert_eq!(
            metrics,
            [
                "http.server",
                "list tests",
                "sea_orm.query_all",
                "measure.event"
            ]
        );
    }

    #[test]
    fn rust_log_never_removes_a_trace_or_a_measurement() {
        let [stdout, logs, traces, metrics] = seen("off");
        assert!(stdout.is_empty(), "{stdout:?}");
        assert!(logs.is_empty(), "{logs:?}");
        assert_eq!(traces.len(), 3, "{traces:?}");
        assert_eq!(metrics.len(), 4, "{metrics:?}");
    }
}
