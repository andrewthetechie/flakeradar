//! A server's telemetry pointed at a [`Collector`], for one test's thread.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::missing_panics_doc,
    reason = "a double fails loudly when it is asked for something it cannot answer"
)]

use std::sync::{Arc, Mutex, PoisonError};

use flakeradar::settings::Settings;
use flakeradar::telemetry::export::Telemetry;
use tracing_subscriber::EnvFilter;

use crate::collector::Collector;
use crate::doubles::SharedWriter;

/// Running telemetry whose subscriber is the current thread's.
///
/// Work on other threads is not seen, so a test runs on a current-thread
/// runtime. No process-wide subscriber is installed.
#[derive(Debug)]
pub struct TestTelemetry {
    telemetry: Telemetry,
    settings: Settings,
    stdout: Arc<Mutex<Vec<u8>>>,
    _guard: tracing::subscriber::DefaultGuard,
}

impl TestTelemetry {
    /// The running export, for the app under test.
    #[must_use]
    pub fn telemetry(&self) -> &Telemetry {
        &self.telemetry
    }

    /// The settings it started with.
    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The running export, for `shutdown` or a server, ending the capture.
    #[must_use]
    pub fn into_telemetry(self) -> Telemetry {
        self.telemetry
    }

    /// What stdout would have shown so far.
    #[must_use]
    pub fn stdout(&self) -> String {
        let bytes = self.stdout.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Starts telemetry that exports to `collector`, with `pairs` as settings.
///
/// `RUST_LOG` among the pairs filters stdout; it is `info` otherwise. A failed
/// export is not tried again, so a test of a broken collector ends quickly.
#[must_use]
pub fn telemetry(collector: &Collector, pairs: &[(&str, &str)]) -> TestTelemetry {
    let url = collector.url();
    let mut values = vec![("OTEL_EXPORTER_OTLP_ENDPOINT", url.as_str())];
    values.extend_from_slice(pairs);
    let mut settings = crate::app::settings(&values);
    if let Some(export) = settings.telemetry.export.as_mut() {
        export.retry = false;
    }
    let telemetry = Telemetry::start(&settings.telemetry).expect("telemetry starts");
    let rust_log = pairs
        .iter()
        .find_map(|(key, value)| (*key == "RUST_LOG").then_some(*value))
        .unwrap_or("info");
    let stdout = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&stdout);
    let dispatch = telemetry.dispatch(EnvFilter::new(rust_log), move || {
        SharedWriter(Arc::clone(&sink))
    });
    let guard = tracing::dispatcher::set_default(&dispatch);
    TestTelemetry {
        telemetry,
        settings,
        stdout,
        _guard: guard,
    }
}

/// Sends everything queued and returns once the collector has answered.
///
/// It blocks the calling thread, which the collector does not need. Do not use
/// it with [`crate::Behavior::Hang`]: each signal would wait for its time-out.
pub fn flushed(test: &TestTelemetry) {
    std::thread::scope(|scope| {
        scope
            .spawn(|| test.telemetry.flush())
            .join()
            .expect("the flush does not panic")
    })
    .expect("the collector takes the records");
}
