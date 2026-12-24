//! Durations and counts, measured from the spans of [`super::spans`].
//!
//! A `tracing` layer sees every span whether or not its trace is sampled, so no
//! duration depends on the sampler and no call site records one.

// Rust guideline compliant 2026-07-21

use opentelemetry::metrics::Meter;
use tracing::Subscriber;
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Identity;
use tracing_subscriber::registry::LookupSpan;

use super::spans::TARGET;

/// The name of the event [`dropped`] writes.
pub const DROPPED_EVENT: &str = "telemetry.queue.dropped";

/// The layer that records durations and requests in progress on `meter`.
///
/// It records nothing yet.
#[must_use]
pub fn layer<S>(_meter: Meter) -> impl Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    Identity::new()
}

/// A queue in memory that drops work when it is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DroppedQueue {
    /// Issue filing.
    Filing,
    /// Webhook delivery.
    Webhook,
}

impl DroppedQueue {
    /// The metric label's value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Filing => "filing",
            Self::Webhook => "webhook",
        }
    }
}

/// Reports that `queue` dropped one item of work.
///
/// The event is on [`TARGET`], so stdout does not print it and the layer counts it.
pub fn dropped(queue: DroppedQueue) {
    tracing::info!(
        name: DROPPED_EVENT,
        target: TARGET,
        queue = queue.as_str(),
        "a queue dropped work"
    );
}
