//! The exporters: how they start, what they subscribe to and how they stop.

// Rust guideline compliant 2026-07-21

use std::sync::Arc;
use std::time::Duration;

use opentelemetry::metrics::Meter;
use tracing::Dispatch;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::{Layer as _, Registry, fmt};

use super::browser::{self, BrowserSink};
use super::{TelemetryHandle, layers, metrics};
use crate::settings::telemetry::TelemetrySettings;

/// How long all signals together may take to send what is left at shutdown.
///
/// The process has already drained its requests by then, so this time is added
/// to the stop. Raising it risks the orchestrator's kill during shutdown.
pub const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);

/// Why records could not be sent.
#[derive(Debug, thiserror::Error)]
#[error("the telemetry export failed: {0}")]
pub struct ExportError(pub String);

/// The running exporters of one process.
#[derive(Debug, Default)]
pub struct Telemetry {
    handle: Arc<TelemetryHandle>,
}

impl Telemetry {
    /// Telemetry that exports nothing and holds no thread or connection.
    #[must_use]
    pub fn off() -> Self {
        Self::default()
    }

    /// Builds the exporters `settings` asks for.
    ///
    /// No exporter is built yet, so nothing is sent.
    ///
    /// # Errors
    ///
    /// Returns an error when an exporter cannot be built.
    pub fn start(settings: &TelemetrySettings) -> anyhow::Result<Self> {
        if settings.export.is_none() {
            return Ok(Self::off());
        }
        let handle = TelemetryHandle {
            browser: browser::sink(None)?,
            meter: None,
        };
        Ok(Self {
            handle: Arc::new(handle),
        })
    }

    /// The subscriber: stdout filtered by `filter`, plus the export layers.
    #[must_use]
    pub fn dispatch<W>(&self, filter: EnvFilter, writer: W) -> Dispatch
    where
        W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
    {
        let stdout = fmt::layer()
            .with_ansi(false)
            .with_writer(writer)
            .with_filter(layers::stdout_filter(filter));
        let measured = self
            .meter()
            .map(|meter| metrics::layer(meter).with_filter(layers::metrics_filter()));
        Dispatch::new(Registry::default().with(stdout).with(measured))
    }

    /// What request handlers may reach.
    #[must_use]
    pub fn handle(&self) -> Arc<TelemetryHandle> {
        Arc::clone(&self.handle)
    }

    /// The meter new instruments come from; `None` when metrics are off.
    #[must_use]
    pub fn meter(&self) -> Option<Meter> {
        self.handle.meter.clone()
    }

    /// Where checked dashboard records go; `None` when they are dropped.
    #[must_use]
    pub fn browser_sink(&self) -> Option<Arc<dyn BrowserSink>> {
        self.handle.browser.clone()
    }

    /// Sends what is queued. It blocks, so it must not run on an async worker.
    ///
    /// # Errors
    ///
    /// Returns [`ExportError`] when the collector did not take the records.
    pub fn flush(&self) -> Result<(), ExportError> {
        self.handle
            .browser
            .as_ref()
            .map_or(Ok(()), |sink| sink.flush())
    }

    /// Sends what is queued and stops the exporters, within `limit`.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "no exporter is built yet; stopping one of #433 is awaited"
    )]
    pub async fn shutdown(self, limit: Duration) {
        if let Some(sink) = &self.handle.browser {
            sink.shutdown(limit);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use opentelemetry::metrics::MeterProvider as _;
    use opentelemetry_sdk::metrics::SdkMeterProvider;
    use opentelemetry_sdk::trace::SpanData;
    use tracing_subscriber::EnvFilter;

    use super::{ExportError, SHUTDOWN_LIMIT, Telemetry};
    use crate::settings::telemetry::{
        BatchSettings, ExportSettings, SamplerSetting, TelemetrySettings,
    };
    use crate::telemetry::TelemetryHandle;
    use crate::telemetry::browser::{BrowserError, BrowserSink};

    /// A writer over a shared buffer.
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// What one line at each of two levels writes through `telemetry`.
    fn stdout_of(telemetry: &Telemetry) -> String {
        let sink = Sink::default();
        let writer = sink.clone();
        let dispatch = telemetry.dispatch(EnvFilter::new("info"), move || writer.clone());
        tracing::dispatcher::with_default(&dispatch, || {
            tracing::info!(name: "test.shown", "shown line");
            tracing::debug!(name: "test.hidden", "hidden line");
        });
        let bytes = sink.0.lock().expect("the sink").clone();
        String::from_utf8(bytes).expect("UTF-8")
    }

    fn assert_stdout_follows_the_filter(telemetry: &Telemetry) {
        let text = stdout_of(telemetry);
        assert!(text.contains("shown line"), "{text}");
        assert!(!text.contains("hidden line"), "{text}");
    }

    fn export_settings() -> TelemetrySettings {
        let batch = BatchSettings {
            max_queue: 8,
            max_batch: 4,
            delay: Duration::from_secs(1),
        };
        TelemetrySettings {
            export: Some(Box::new(ExportSettings {
                traces: None,
                metrics: None,
                logs: None,
                resource: Vec::new(),
                service_name: "flakeradar".to_owned(),
                sampler: SamplerSetting::ParentAlwaysOn,
                span_batch: batch,
                log_batch: batch,
                metric_interval: Duration::from_secs(60),
                retry: true,
            })),
            ..TelemetrySettings::default()
        }
    }

    #[tokio::test]
    async fn telemetry_with_nothing_built_only_writes_stdout_by_the_filter() {
        for settings in [TelemetrySettings::default(), export_settings()] {
            let telemetry = Telemetry::start(&settings).expect("it starts");
            assert_stdout_follows_the_filter(&telemetry);
            assert!(telemetry.meter().is_none());
            assert!(telemetry.browser_sink().is_none());
            assert!(telemetry.handle().meter.is_none());
            telemetry.flush().expect("nothing to send");
            telemetry.shutdown(SHUTDOWN_LIMIT).await;
        }
    }

    /// Counts the calls that reach the dashboard's sink.
    #[derive(Debug, Default)]
    struct Calls(Mutex<Vec<&'static str>>);

    impl BrowserSink for Calls {
        fn send(&self, _spans: Vec<SpanData>, _errors: Vec<BrowserError>) {}

        fn flush(&self) -> Result<(), ExportError> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push("flush");
            Err(ExportError("refused".to_owned()))
        }

        fn shutdown(&self, _limit: Duration) {
            self.0.lock().expect("the calls").push("shutdown");
        }
    }

    #[tokio::test]
    async fn flush_and_shutdown_reach_the_dashboards_sink_and_a_meter_keeps_stdout() {
        let calls = Arc::new(Calls::default());
        let provider = SdkMeterProvider::builder().build();
        let telemetry = Telemetry {
            handle: Arc::new(TelemetryHandle {
                browser: Some(Arc::clone(&calls) as Arc<dyn BrowserSink>),
                meter: Some(provider.meter("test")),
            }),
        };
        assert_stdout_follows_the_filter(&telemetry);
        let refused = telemetry.flush().expect_err("the sink refused");
        assert_eq!(refused.to_string(), "the telemetry export failed: refused");
        telemetry.shutdown(SHUTDOWN_LIMIT).await;
        assert_eq!(*calls.0.lock().expect("the calls"), ["flush", "shutdown"]);
    }
}
