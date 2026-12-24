//! The exporter of the dashboard's records.
//!
//! The sink has its own batch processors and resource, so the dashboard's spans
//! and errors carry `service.name=flakeradar-dashboard`. Only what [`allow`]
//! names leaves it. Every enqueue is a non-blocking try-send, so a request never
//! waits for a collector.

// Rust guideline compliant 2026-07-21

use std::fmt;
use std::time::Duration;

use opentelemetry::logs::{AnyValue, LogRecord as _, Logger as _, LoggerProvider as _, Severity};
use opentelemetry_sdk::logs::{
    BatchConfigBuilder as LogBatchConfigBuilder, BatchLogProcessor, LogExporter as _, SdkLogger,
    SdkLoggerProvider,
};
use opentelemetry_sdk::trace::{
    BatchConfigBuilder as TraceBatchConfigBuilder, BatchSpanProcessor, SpanData, SpanExporter as _,
    SpanProcessor as _,
};

use super::{BrowserError, BrowserSink, SinkParts};
use crate::telemetry::allow::{self, Signal};
use crate::telemetry::export::ExportError;

/// The instrumentation scope of the dashboard's records.
const SCOPE: &str = "flakeradar-dashboard";

/// The event name of one dashboard error log record.
const ERROR_EVENT: &str = "browser.error";

/// The export side of the dashboard's errors.
#[derive(Debug)]
struct LogSink {
    provider: SdkLoggerProvider,
    logger: SdkLogger,
}

/// The sink over one dashboard's exporters.
pub(super) struct DashboardSink {
    spans: BatchSpanProcessor,
    logs: Option<LogSink>,
}

impl fmt::Debug for DashboardSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DashboardSink").finish_non_exhaustive()
    }
}

impl DashboardSink {
    /// Builds the processors of `parts`.
    pub(super) fn new(parts: SinkParts) -> Self {
        let SinkParts {
            mut spans,
            mut logs,
            resource,
            span_batch,
            log_batch,
        } = parts;
        spans.set_resource(&resource);
        let trace_config = TraceBatchConfigBuilder::default()
            .with_max_queue_size(span_batch.max_queue)
            .with_max_export_batch_size(span_batch.max_batch)
            .with_scheduled_delay(span_batch.delay)
            .build();
        let spans = BatchSpanProcessor::builder(spans)
            .with_batch_config(trace_config)
            .build();
        let logs = logs.take().map(|mut logs| {
            logs.set_resource(&resource);
            let log_config = LogBatchConfigBuilder::default()
                .with_max_queue_size(log_batch.max_queue)
                .with_max_export_batch_size(log_batch.max_batch)
                .with_scheduled_delay(log_batch.delay)
                .build();
            let processor = BatchLogProcessor::builder(logs)
                .with_batch_config(log_config)
                .build();
            let provider = SdkLoggerProvider::builder()
                .with_resource(resource)
                .with_log_processor(processor)
                .build();
            let logger = provider.logger(SCOPE);
            LogSink { provider, logger }
        });
        Self { spans, logs }
    }
}

impl BrowserSink for DashboardSink {
    fn send(&self, spans: Vec<SpanData>, errors: Vec<BrowserError>) {
        for span in spans {
            if let Some(listed) = allow::filter_span(span) {
                self.spans.on_end(listed);
            }
        }
        if let Some(logs) = &self.logs {
            for error in errors {
                let mut record = logs.logger.create_log_record();
                record.set_timestamp(error.at);
                record.set_severity_number(Severity::Error);
                record.set_severity_text("Error");
                record.set_target(SCOPE);
                record.set_event_name(ERROR_EVENT);
                add_logged(&mut record, "error.type", error.kind.as_str().to_owned());
                add_logged(&mut record, "code.file.path", error.script.0);
                add_logged(&mut record, "code.line.number", error.line);
                add_logged(&mut record, "code.column.number", error.column);
                logs.logger.emit(record);
            }
        }
    }

    fn flush(&self) -> Result<(), ExportError> {
        let mut failed = self
            .spans
            .force_flush()
            .map_err(|error| ExportError(error.to_string()));
        if let Some(logs) = &self.logs
            && let Err(error) = logs.provider.force_flush()
            && failed.is_ok()
        {
            failed = Err(ExportError(error.to_string()));
        }
        failed
    }

    fn shutdown(&self, limit: Duration) {
        std::thread::scope(|scope| {
            let spans = scope.spawn(|| {
                let _ = self.spans.shutdown_with_timeout(limit);
            });
            let logs = self.logs.as_ref().map(|logs| {
                scope.spawn(|| {
                    let _ = logs.provider.shutdown_with_timeout(limit);
                })
            });
            let _ = spans.join();
            if let Some(logs) = logs {
                let _ = logs.join();
            }
        });
    }
}

/// Adds `value` to `record` under `key` only when the allow-list names `key`.
fn add_logged(
    record: &mut opentelemetry_sdk::logs::SdkLogRecord,
    key: &'static str,
    value: impl Into<AnyValue>,
) {
    if allow::attribute(Signal::Log, key) {
        record.add_attribute(key, value.into());
    }
}
