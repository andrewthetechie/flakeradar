//! The layer that turns this server's events into exported log records.
//!
//! It copies only what [`allow`] names. The trace and span ids come from the
//! context of the span that is current when the event is written.

// Rust guideline compliant 2026-07-21

use std::fmt;
use std::time::SystemTime;

use opentelemetry::logs::{AnyValue, LogRecord as _, Logger as _, Severity};
use opentelemetry_sdk::logs::{SdkLogRecord, SdkLogger};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

use super::allow::{self, Signal};

/// Sends the events it is shown to `logger`.
#[derive(Debug)]
pub(super) struct LogRecords {
    logger: SdkLogger,
}

impl LogRecords {
    pub(super) fn new(logger: SdkLogger) -> Self {
        Self { logger }
    }
}

impl<S: Subscriber> Layer<S> for LogRecords {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        let metadata = event.metadata();
        let (number, text) = match *metadata.level() {
            Level::ERROR => (Severity::Error, "ERROR"),
            Level::WARN => (Severity::Warn, "WARN"),
            Level::INFO => (Severity::Info, "INFO"),
            Level::DEBUG => (Severity::Debug, "DEBUG"),
            Level::TRACE => (Severity::Trace, "TRACE"),
        };
        let mut record = self.logger.create_log_record();
        record.set_timestamp(SystemTime::now());
        record.set_severity_number(number);
        record.set_severity_text(text);
        record.set_target(metadata.target());
        record.set_event_name(metadata.name());
        event.record(&mut Listed {
            record: &mut record,
            message: allow::exports_message(metadata.name()),
        });
        self.logger.emit(record);
    }
}

/// Copies an event's listed fields to its record.
struct Listed<'a> {
    record: &'a mut SdkLogRecord,
    /// Whether this event's message is exported.
    message: bool,
}

impl Listed<'_> {
    fn add(&mut self, field: &Field, value: impl FnOnce() -> AnyValue) {
        if field.name() == "message" {
            if self.message {
                self.record.set_body(value());
            }
        } else if allow::attribute(Signal::Log, field.name()) {
            self.record.add_attribute(field.name(), value());
        }
    }
}

impl Visit for Listed<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.add(field, || value.to_owned().into());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.add(field, || value.into());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.add(field, || value.into());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.add(field, || {
            i64::try_from(value).map_or_else(|_| value.to_string().into(), Into::into)
        });
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.add(field, || value.into());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.add(field, || format!("{value:?}").into());
    }
}
