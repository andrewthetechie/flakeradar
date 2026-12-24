//! Log output, and the export of traces, metrics and logs over OTLP.
//!
//! [`init_tracing`] installs the process-wide stdout subscriber, and [`layers`]
//! says which layer sees what. The rest of the
//! server writes `tracing` spans and events: [`spans`] names the spans that are
//! exported, [`allow`] decides what of them may leave the process, [`export`]
//! sends it, and [`metrics`] and [`gauges`] are the measurements.

// Rust guideline compliant 2026-07-21

use std::sync::Arc;

use opentelemetry::metrics::Meter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use tracing_subscriber::{EnvFilter, Layer as _, Registry, fmt};

pub mod allow;
pub mod browser;
pub mod export;
pub mod gauges;
pub mod layers;
mod logs;
pub mod metrics;
pub mod spans;

/// Installs the process-wide log subscriber.
///
/// `RUST_LOG` wins when it is set, so an operator can raise or lower the level
/// without a rebuild. A subscriber that is already installed is left in place,
/// which keeps a second call harmless.
// Process-wide state a test cannot install twice or observe from another thread.
#[cfg_attr(coverage_nightly, coverage(off))]
pub fn init_tracing() {
    let stdout = fmt::layer().with_filter(layers::stdout_filter(env_filter()));
    let _ = Registry::default().with(stdout).try_init();
}

/// The filter `RUST_LOG` asks for, or `info`.
#[must_use]
pub fn env_filter() -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))
}

/// What request handlers reach of the running export.
#[derive(Debug, Clone, Default)]
pub struct TelemetryHandle {
    /// Where checked dashboard records go; `None` when they are dropped.
    pub browser: Option<Arc<dyn browser::BrowserSink>>,
    /// The meter new instruments come from; `None` when metrics are off.
    pub meter: Option<Meter>,
}
