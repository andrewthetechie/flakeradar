//! The `OTEL_*` settings, read into either "off" or a checked configuration.
//!
//! The OpenTelemetry SDK reads some of these variables itself and never sees a
//! value from the `.env` file, so the server reads them here and passes every
//! value to the SDK in code.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use url::Url;

use super::{Secret, SettingsError};
use crate::telemetry::browser;

/// What the process exports, and whether the dashboard reports.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TelemetrySettings {
    /// The export configuration, or `None` when nothing is exported.
    pub export: Option<Box<ExportSettings>>,
    /// Whether the dashboard sends its records. False without trace export.
    pub dashboard: bool,
    /// Problems to log once the log subscriber exists.
    pub warnings: Vec<TelemetryWarning>,
}

/// A configuration with at least one signal to export.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportSettings {
    /// Where traces go, or `None` when they are not exported.
    pub traces: Option<SignalSettings>,
    /// Where metrics go, or `None` when they are not exported.
    pub metrics: Option<SignalSettings>,
    /// Where logs go, or `None` when they are not exported.
    pub logs: Option<SignalSettings>,
    /// Resource attributes the operator added.
    pub resource: Vec<(String, String)>,
    /// The `service.name` of the server.
    pub service_name: String,
    /// Which traces are kept.
    pub sampler: SamplerSetting,
    /// The queue and batch limits of the span processor.
    pub span_batch: BatchSettings,
    /// The queue and batch limits of the log processor.
    pub log_batch: BatchSettings,
    /// How long between two metric exports.
    pub metric_interval: Duration,
    /// Whether a failed export is tried again. No variable sets it: a server
    /// retries, and a test turns it off.
    pub retry: bool,
}

/// Where and how one signal is sent.
///
/// `Debug` names the collector by its origin only: header values, the CA file and
/// anything else in the URL stay out of logs.
#[derive(Clone, PartialEq, Eq)]
pub struct SignalSettings {
    /// The full URL of the request, with the signal's path already appended.
    pub endpoint: Url,
    /// Headers sent with each request, such as a login header.
    pub headers: Vec<(String, Secret)>,
    /// How long one export may take.
    pub timeout: Duration,
    /// Whether the request body is compressed.
    pub gzip: bool,
    /// The PEM bytes of a private certificate authority to trust.
    pub ca_pem: Option<Vec<u8>>,
}

impl fmt::Debug for SignalSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("SignalSettings")
            .field("endpoint", &self.endpoint.origin().ascii_serialization())
            .field("headers", &headers)
            .field("timeout", &self.timeout)
            .field("gzip", &self.gzip)
            .field("private_ca", &self.ca_pem.is_some())
            .finish()
    }
}

/// The standard trace samplers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SamplerSetting {
    /// `always_on`.
    AlwaysOn,
    /// `always_off`.
    AlwaysOff,
    /// `traceidratio`, with the share of traces to keep.
    Ratio(f64),
    /// `parentbased_always_on`.
    ParentAlwaysOn,
    /// `parentbased_always_off`.
    ParentAlwaysOff,
    /// `parentbased_traceidratio`, with the share of traces to keep.
    ParentRatio(f64),
}

/// The limits of one batch processor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchSettings {
    /// How many records wait before new ones are dropped.
    pub max_queue: usize,
    /// How many records one request carries.
    pub max_batch: usize,
    /// How long a record waits for its batch to fill.
    pub delay: Duration,
}

/// A telemetry setting that is accepted but does less than it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelemetryWarning {
    /// A standard variable the server does not support, by name.
    Unsupported(String),
    /// The dashboard setting is on while traces are not exported.
    DashboardWithoutTraces,
}

/// Reads the telemetry settings from `values`.
///
/// No variable is read yet, so every input answers "off".
///
/// # Errors
///
/// Returns [`SettingsError`] naming the variable whose value cannot be used.
pub(super) fn read(values: &BTreeMap<String, String>) -> Result<TelemetrySettings, SettingsError> {
    Ok(TelemetrySettings {
        dashboard: browser::dashboard(values)?,
        ..TelemetrySettings::default()
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use url::Url;

    use super::SignalSettings;
    use crate::settings::Secret;

    #[test]
    fn debug_shows_no_header_value_path_password_or_certificate() {
        let signal = SignalSettings {
            endpoint: Url::parse("https://user:s3cret@collector:4318/tenant-7/v1/traces?k=q1")
                .expect("a URL"),
            headers: vec![("authorization".to_owned(), Secret::new("Bearer t0ken"))],
            timeout: Duration::from_secs(10),
            gzip: true,
            ca_pem: Some(b"PEMBYTES".to_vec()),
        };
        let text = format!("{signal:?}");
        for hidden in [
            "s3cret", "user", "tenant-7", "q1", "t0ken", "PEMBYTES", "80, 69",
        ] {
            assert!(!text.contains(hidden), "{hidden} in {text}");
        }
        assert!(text.contains("https://collector:4318"), "{text}");
        assert!(text.contains("authorization"), "{text}");
    }
}
