//! The translation of checked records into finished spans and log records.
//!
//! The span builder of the SDK cannot set a span's id, so the dashboard's spans
//! are built as finished [`SpanData`] here. The server's clock places each event,
//! and the server's sampler decides from the trace id whether a span is kept, so
//! the browser cannot force a sample or move an event in time.

// Rust guideline compliant 2026-07-21

use std::borrow::Cow;
use std::time::{Duration, SystemTime};

use opentelemetry::trace::{
    SpanContext, SpanId, SpanKind, Status, TraceFlags, TraceId, TraceState,
};
use opentelemetry::{InstrumentationScope, KeyValue};
use opentelemetry_sdk::trace::{
    IdGenerator as _, RandomIdGenerator, SpanData, SpanEvents, SpanLinks,
};

use super::{BrowserError, ErrorKind, Record};
use crate::settings::telemetry::SamplerSetting;

/// The instrumentation scope of the dashboard's spans.
const SCOPE: &str = "flakeradar-dashboard";

/// The name of a page load span.
const PAGE_LOAD: &str = "page.load";

/// The most milliseconds one duration may span; larger values saturate here.
///
/// A finite but enormous duration must neither overflow a [`SystemTime`] nor
/// produce a span that starts before the epoch.
const MAX_DURATION_MS: f64 = 86_400_000.0;

/// The finished spans and the errors that `records` stand for, timed from `now`.
pub(super) fn translate(
    records: Vec<Record>,
    now: SystemTime,
    sampler: &SamplerSetting,
) -> (Vec<SpanData>, Vec<BrowserError>) {
    let ids = RandomIdGenerator::default();
    let mut spans = Vec::new();
    let mut errors = Vec::new();
    for record in records {
        match record {
            Record::PageLoad {
                age_ms,
                duration_ms,
                ttfb_ms,
                dom_ms,
                fcp_ms,
            } => {
                let trace_id = ids.new_trace_id();
                if !keeps(sampler, trace_id) {
                    continue;
                }
                let span_id = ids.new_span_id();
                let (start_time, end_time) = times(now, age_ms, duration_ms);
                let mut attributes = vec![
                    KeyValue::new("browser.ttfb_ms", ttfb_ms),
                    KeyValue::new("browser.dom_ms", dom_ms),
                ];
                if let Some(fcp_ms) = fcp_ms {
                    attributes.push(KeyValue::new("browser.fcp_ms", fcp_ms));
                }
                spans.push(span_data(
                    context(trace_id, span_id),
                    SpanKind::Internal,
                    Cow::Borrowed(PAGE_LOAD),
                    start_time,
                    end_time,
                    attributes,
                    Status::Ok,
                ));
            }
            Record::Api {
                age_ms,
                trace_id,
                span_id,
                method,
                route,
                status,
                duration_ms,
            } => {
                if !keeps(sampler, trace_id) {
                    continue;
                }
                let (start_time, end_time) = times(now, age_ms, duration_ms);
                let mut attributes = vec![
                    KeyValue::new("http.request.method", method.as_str().to_owned()),
                    KeyValue::new("http.route", route.0.clone()),
                ];
                let status = if let Some(code) = status {
                    attributes.push(KeyValue::new("http.response.status_code", i64::from(code)));
                    if code >= 400 {
                        attributes.push(KeyValue::new("error.type", code.to_string()));
                        Status::error("")
                    } else {
                        Status::Ok
                    }
                } else {
                    attributes.push(KeyValue::new("error.type", "network".to_owned()));
                    Status::error("")
                };
                spans.push(span_data(
                    context(trace_id, span_id),
                    SpanKind::Client,
                    Cow::Owned(format!("{method} {}", route.0)),
                    start_time,
                    end_time,
                    attributes,
                    status,
                ));
            }
            Record::Error {
                age_ms,
                kind,
                script,
                line,
                column,
            } => errors.push(BrowserError {
                at: event_time(now, age_ms),
                kind,
                script,
                line,
                column,
            }),
        }
    }
    (spans, errors)
}

/// The sampled context of one dashboard span.
fn context(trace_id: TraceId, span_id: SpanId) -> SpanContext {
    SpanContext::new(
        trace_id,
        span_id,
        TraceFlags::SAMPLED,
        false,
        TraceState::default(),
    )
}

/// A finished span with the dashboard's scope and no parent.
fn span_data(
    span_context: SpanContext,
    span_kind: SpanKind,
    name: Cow<'static, str>,
    start_time: SystemTime,
    end_time: SystemTime,
    attributes: Vec<KeyValue>,
    status: Status,
) -> SpanData {
    SpanData {
        span_context,
        parent_span_id: SpanId::INVALID,
        parent_span_is_remote: false,
        span_kind,
        name,
        start_time,
        end_time,
        attributes,
        dropped_attributes_count: 0,
        events: SpanEvents::default(),
        links: SpanLinks::default(),
        status,
        instrumentation_scope: InstrumentationScope::builder(SCOPE)
            .with_version(env!("CARGO_PKG_VERSION"))
            .build(),
    }
}

/// The start and end of a record that ended `age_ms` ago and lasted `duration_ms`.
fn times(now: SystemTime, age_ms: u64, duration_ms: f64) -> (SystemTime, SystemTime) {
    let end = event_time(now, age_ms);
    let start = end
        .checked_sub(span_duration(duration_ms))
        .filter(|instant| instant.duration_since(SystemTime::UNIX_EPOCH).is_ok())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    (start, end)
}

/// The instant `age_ms` before `now`, never before the Unix epoch.
fn event_time(now: SystemTime, age_ms: u64) -> SystemTime {
    now.checked_sub(Duration::from_millis(age_ms))
        .filter(|instant| instant.duration_since(SystemTime::UNIX_EPOCH).is_ok())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// A finite, non-negative duration in milliseconds, saturating at one day.
fn span_duration(ms: f64) -> Duration {
    let ms = if ms.is_finite() {
        ms.clamp(0.0, MAX_DURATION_MS)
    } else {
        0.0
    };
    Duration::try_from_secs_f64(ms / 1000.0).unwrap_or_default()
}

/// Whether `sampler` keeps the trace `trace_id`.
///
/// The browser's record is a root span, so every parent-based sampler uses its
/// root decision; both the server and the dashboard decide from the same id.
fn keeps(sampler: &SamplerSetting, trace_id: TraceId) -> bool {
    match *sampler {
        SamplerSetting::AlwaysOn | SamplerSetting::ParentAlwaysOn => true,
        SamplerSetting::AlwaysOff | SamplerSetting::ParentAlwaysOff => false,
        SamplerSetting::Ratio(ratio) | SamplerSetting::ParentRatio(ratio) => {
            ratio_keeps(ratio, trace_id)
        }
    }
}

/// The SDK's trace-id ratio decision, spelled the same way so both sides agree.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "ratio is in 0..1 and this repeats the SDK's trace-id ratio arithmetic"
)]
fn ratio_keeps(ratio: f64, trace_id: TraceId) -> bool {
    if ratio >= 1.0 {
        return true;
    }
    if ratio.is_nan() || ratio <= 0.0 {
        return false;
    }
    let upper = (ratio * ((1_u64 << 63) as f64)) as u64;
    let [
        _a,
        _b,
        _c,
        _d,
        _e,
        _f,
        _g,
        _h,
        b8,
        b9,
        b10,
        b11,
        b12,
        b13,
        b14,
        b15,
    ] = trace_id.to_bytes();
    let low = u64::from_be_bytes([b8, b9, b10, b11, b12, b13, b14, b15]);
    (low >> 1) < upper
}

impl ErrorKind {
    /// The kind named by the JavaScript error constructor `name`.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name {
            "Error" => Self::Error,
            "EvalError" => Self::Eval,
            "RangeError" => Self::Range,
            "ReferenceError" => Self::Reference,
            "SyntaxError" => Self::Syntax,
            "TypeError" => Self::Type,
            "URIError" => Self::Uri,
            "AggregateError" => Self::Aggregate,
            _ => Self::Other,
        }
    }

    /// The `error_type` the dashboard sends and the export names.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "Error",
            Self::Eval => "EvalError",
            Self::Range => "RangeError",
            Self::Reference => "ReferenceError",
            Self::Syntax => "SyntaxError",
            Self::Type => "TypeError",
            Self::Uri => "URIError",
            Self::Aggregate => "AggregateError",
            Self::Other => "other",
        }
    }
}
