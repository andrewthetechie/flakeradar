//! The checks on one batch from the dashboard.
//!
//! Every value is checked on its own record, and a record with one bad value is
//! dropped. A route or script the server does not know becomes `other`, so the
//! browser can never export a path of its own choosing.

// Rust guideline compliant 2026-07-21

use std::collections::HashSet;

use axum::http::Method;
use opentelemetry::trace::{SpanId, TraceId};
use serde_json::Value;

use super::{Batch, ErrorKind, Known, Record, Route, Script};

/// The most records one batch may carry.
const MAX_RECORDS: usize = 100;

/// The oldest a record may be, in milliseconds: one hour.
const MAX_AGE_MS: u64 = 60 * 60 * 1000;

/// The longest route or script text the checks compare.
const MAX_TEXT: usize = 512;

/// The records of `batch` that pass their checks.
pub(super) fn check(batch: Batch, known: &Known<'_>) -> Vec<Record> {
    if batch.v != 1 {
        return Vec::new();
    }
    let mut seen_spans = HashSet::new();
    batch
        .records
        .into_iter()
        .take(MAX_RECORDS)
        .filter_map(|value| {
            let record = parse_record(&value, known)?;
            if let Record::Api { span_id, .. } = &record
                && !seen_spans.insert(*span_id)
            {
                return None;
            }
            Some(record)
        })
        .collect()
}

/// One checked record, or `None` when it fails a check.
fn parse_record(record: &Value, known: &Known<'_>) -> Option<Record> {
    let age_ms = age(record)?;
    match record.get("type")?.as_str()? {
        "page_load" => page_load(record, age_ms),
        "api" => api(record, known, age_ms),
        "error" => error(record, known, age_ms),
        _ => None,
    }
}

/// The age of a record, which must be a whole number of at most one hour.
fn age(record: &Value) -> Option<u64> {
    record
        .get("age_ms")
        .and_then(Value::as_u64)
        .filter(|age| *age <= MAX_AGE_MS)
}

/// A finite, non-negative duration in milliseconds.
fn duration(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite() && *number >= 0.0)
}

/// A page load record.
fn page_load(record: &Value, age_ms: u64) -> Option<Record> {
    let fcp_ms = match record.get("fcp_ms") {
        None | Some(Value::Null) => None,
        Some(value) => Some(duration(Some(value))?),
    };
    Some(Record::PageLoad {
        age_ms,
        duration_ms: duration(record.get("duration_ms"))?,
        ttfb_ms: duration(record.get("ttfb_ms"))?,
        dom_ms: duration(record.get("dom_ms"))?,
        fcp_ms,
    })
}

/// An API call record.
fn api(record: &Value, known: &Known<'_>, age_ms: u64) -> Option<Record> {
    let trace_id = trace_id(record.get("trace_id")?.as_str()?)?;
    let span_id = span_id(record.get("span_id")?.as_str()?)?;
    let method = method(record.get("method")?.as_str()?)?;
    let route = route(record.get("route")?.as_str()?, known);
    let status = match record.get("status") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let status = u16::try_from(value.as_u64()?).ok()?;
            if !(100..=599).contains(&status) {
                return None;
            }
            Some(status)
        }
    };
    Some(Record::Api {
        age_ms,
        trace_id,
        span_id,
        method,
        route,
        status,
        duration_ms: duration(record.get("duration_ms"))?,
    })
}

/// An error record.
fn error(record: &Value, known: &Known<'_>, age_ms: u64) -> Option<Record> {
    let kind = ErrorKind::from_name(record.get("error_type")?.as_str()?);
    let script = script(record.get("script")?.as_str()?, known);
    let line = u32::try_from(record.get("line")?.as_u64()?).ok()?;
    let column = u32::try_from(record.get("column")?.as_u64()?).ok()?;
    Some(Record::Error {
        age_ms,
        kind,
        script,
        line,
        column,
    })
}

/// A standard HTTP method, in upper case.
fn method(text: &str) -> Option<Method> {
    match text {
        "GET" => Some(Method::GET),
        "POST" => Some(Method::POST),
        "PUT" => Some(Method::PUT),
        "PATCH" => Some(Method::PATCH),
        "DELETE" => Some(Method::DELETE),
        "HEAD" => Some(Method::HEAD),
        "OPTIONS" => Some(Method::OPTIONS),
        "CONNECT" => Some(Method::CONNECT),
        "TRACE" => Some(Method::TRACE),
        _ => None,
    }
}

/// A known route template, or `other`.
fn route(text: &str, known: &Known<'_>) -> Route {
    if text.len() <= MAX_TEXT && known.routes.iter().any(|route| route == text) {
        Route(text.to_owned())
    } else {
        Route("other".to_owned())
    }
}

/// A script the server serves, or `other`.
fn script(text: &str, known: &Known<'_>) -> Script {
    if text.len() <= MAX_TEXT && (known.scripts)(text) {
        Script(text.to_owned())
    } else {
        Script("other".to_owned())
    }
}

/// A 32-digit hexadecimal trace id that is not zero.
fn trace_id(text: &str) -> Option<TraceId> {
    let id = TraceId::from_hex(hex_text(text, 32)?).ok()?;
    (id != TraceId::INVALID).then_some(id)
}

/// A 16-digit hexadecimal span id that is not zero.
fn span_id(text: &str) -> Option<SpanId> {
    let id = SpanId::from_hex(hex_text(text, 16)?).ok()?;
    (id != SpanId::INVALID).then_some(id)
}

/// `text` when it is exactly `digits` hexadecimal digits.
fn hex_text(text: &str, digits: usize) -> Option<&str> {
    (text.len() == digits && text.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(text)
}
