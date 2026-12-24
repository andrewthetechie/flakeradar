//! The dashboard's records: their format, their checks and their translation.
//!
//! The format has no field for a URL, a search text or an error message, so the
//! dashboard cannot send one (ADR 0020). The checks and the translation have no
//! I/O.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::http::Method;
use opentelemetry::trace::{SpanId, TraceId};
use opentelemetry_otlp::{LogExporter, SpanExporter};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::trace::SpanData;
use serde::Deserialize;
use utoipa::ToSchema;

use super::export::ExportError;
use crate::settings::SettingsError;
use crate::settings::telemetry::{BatchSettings, SamplerSetting};

/// The intake's path, which the request trace leaves out.
pub const INTAKE_PATH: &str = "/api/telemetry/browser";

/// The body of `POST /api/telemetry/browser`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct Batch {
    /// The format's version, which is 1.
    pub v: u8,
    /// The records, each checked on its own so one bad record costs only itself.
    #[schema(value_type = Vec<Object>)]
    pub records: Vec<serde_json::Value>,
}

/// A route the server knows, or `other`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route(pub String);

/// A script file the server serves, or `other`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script(pub String);

/// A standard JavaScript error type, or [`ErrorKind::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// `Error`.
    Error,
    /// `EvalError`.
    Eval,
    /// `RangeError`.
    Range,
    /// `ReferenceError`.
    Reference,
    /// `SyntaxError`.
    Syntax,
    /// `TypeError`.
    Type,
    /// `URIError`.
    Uri,
    /// `AggregateError`.
    Aggregate,
    /// Anything else.
    Other,
}

/// One checked record. `age_ms` is how long before the request it happened.
#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    /// One page load, from the browser's navigation timings.
    PageLoad {
        /// How long ago the load ended.
        age_ms: u64,
        /// The whole load.
        duration_ms: f64,
        /// The time to the first byte.
        ttfb_ms: f64,
        /// The time until the document was ready.
        dom_ms: f64,
        /// First contentful paint, when the browser reports it.
        fcp_ms: Option<f64>,
    },
    /// One API call.
    Api {
        /// How long ago the call ended.
        age_ms: u64,
        /// The trace the browser started for the call.
        trace_id: TraceId,
        /// The call's span, which the server's span has as its parent.
        span_id: SpanId,
        /// The HTTP method.
        method: Method,
        /// The route template.
        route: Route,
        /// The answer's status; `None` for a network error.
        status: Option<u16>,
        /// How long the call took.
        duration_ms: f64,
    },
    /// One uncaught error or unhandled rejection.
    Error {
        /// How long ago it happened.
        age_ms: u64,
        /// The error's type.
        kind: ErrorKind,
        /// The script it was thrown in.
        script: Script,
        /// The line.
        line: u32,
        /// The column.
        column: u32,
    },
}

/// What a record's route and script are checked against.
pub struct Known<'a> {
    /// Every route template the server serves.
    pub routes: &'a [String],
    /// Whether the server serves a script file.
    pub scripts: &'a dyn Fn(&str) -> bool,
}

impl fmt::Debug for Known<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Known")
            .field("routes", &self.routes)
            .finish_non_exhaustive()
    }
}

/// One dashboard error, ready to become a log record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserError {
    /// When it happened, on the server's clock.
    pub at: SystemTime,
    /// The error's type.
    pub kind: ErrorKind,
    /// The script it was thrown in.
    pub script: Script,
    /// The line.
    pub line: u32,
    /// The column.
    pub column: u32,
}

/// The records of `batch` that pass their checks. None passes yet.
#[must_use]
pub fn check(_batch: Batch, _known: &Known<'_>) -> Vec<Record> {
    Vec::new()
}

/// The finished spans and the errors that `records` stand for, timed from `now`.
/// It translates nothing yet.
#[must_use]
pub fn translate(
    _records: Vec<Record>,
    _now: SystemTime,
    _sampler: &SamplerSetting,
) -> (Vec<SpanData>, Vec<BrowserError>) {
    (Vec::new(), Vec::new())
}

/// Where translated records go.
pub trait BrowserSink: Send + Sync + fmt::Debug {
    /// Queues `spans` and `errors` for export without blocking.
    fn send(&self, spans: Vec<SpanData>, errors: Vec<BrowserError>);

    /// Sends what is queued. It blocks.
    ///
    /// # Errors
    ///
    /// Returns [`ExportError`] when the collector did not take the records.
    fn flush(&self) -> Result<(), ExportError>;

    /// Sends what is queued and stops, within `limit`. It blocks.
    fn shutdown(&self, limit: Duration);
}

/// What the dashboard's records are exported with.
///
/// The exporters are built like the server's own. The resource names the service
/// `flakeradar-dashboard`, and the sink applies [`super::allow::filter_span`].
#[derive(Debug)]
pub struct SinkParts {
    /// Takes page loads and API calls.
    pub spans: SpanExporter,
    /// Takes errors; `None` when logs are not exported.
    pub logs: Option<LogExporter>,
    /// The dashboard's resource.
    pub resource: Resource,
    /// The limits of the span processor.
    pub span_batch: BatchSettings,
    /// The limits of the log processor.
    pub log_batch: BatchSettings,
}

/// Whether the operator turned the dashboard's telemetry on.
///
/// The variable is not read yet, so it is always off.
///
/// # Errors
///
/// Returns [`SettingsError`] for a value that is neither true nor false.
pub fn dashboard(_values: &BTreeMap<String, String>) -> Result<bool, SettingsError> {
    Ok(false)
}

/// The sink over `parts`, which is `None` when traces are not exported.
///
/// No sink is built yet, so every input answers `None`.
///
/// # Errors
///
/// Returns an error when a processor cannot be started.
pub fn sink(_parts: Option<SinkParts>) -> anyhow::Result<Option<Arc<dyn BrowserSink>>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::{Batch, Known, check, translate};
    use crate::settings::telemetry::SamplerSetting;

    /// Until the checks and the translation exist, nothing a browser sends may
    /// reach the export.
    #[test]
    fn no_record_passes_and_nothing_is_translated() {
        let routes = ["/api/tests".to_owned()];
        let known = Known {
            routes: &routes,
            scripts: &|_| true,
        };
        assert!(format!("{known:?}").contains("/api/tests"));
        let batch = Batch {
            v: 1,
            records: vec![serde_json::json!({"type": "error"})],
        };
        let records = check(batch, &known);
        assert!(records.is_empty(), "{records:?}");
        let (spans, errors) = translate(records, SystemTime::now(), &SamplerSetting::AlwaysOn);
        assert!(spans.is_empty(), "{spans:?}");
        assert!(errors.is_empty(), "{errors:?}");
    }
}
