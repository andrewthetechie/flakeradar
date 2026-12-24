//! The `OTEL_*` settings, read into either "off" or a checked configuration.
//!
//! The OpenTelemetry SDK reads some of these variables itself and never sees a
//! value from the `.env` file, so the server reads them here and passes every
//! value to the SDK in code.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use axum::http::{HeaderName, HeaderValue};
use url::Url;

use super::{Secret, SettingsError};
use crate::app::percent_decode;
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

/// The signals, as they are spelled inside a variable name.
const SIGNALS: [&str; 3] = ["TRACES", "METRICS", "LOGS"];

/// The variables read for all signals and, with a signal's name, for one.
const PER_SIGNAL: [&str; 6] = [
    "ENDPOINT",
    "PROTOCOL",
    "HEADERS",
    "TIMEOUT",
    "COMPRESSION",
    "CERTIFICATE",
];

/// The other variables that are read.
const OTHER_SUPPORTED: [&str; 15] = [
    "OTEL_SDK_DISABLED",
    "OTEL_TRACES_EXPORTER",
    "OTEL_METRICS_EXPORTER",
    "OTEL_LOGS_EXPORTER",
    "OTEL_TRACES_SAMPLER",
    "OTEL_TRACES_SAMPLER_ARG",
    "OTEL_SERVICE_NAME",
    "OTEL_RESOURCE_ATTRIBUTES",
    "OTEL_BSP_SCHEDULE_DELAY",
    "OTEL_BSP_MAX_QUEUE_SIZE",
    "OTEL_BSP_MAX_EXPORT_BATCH_SIZE",
    "OTEL_BLRP_SCHEDULE_DELAY",
    "OTEL_BLRP_MAX_QUEUE_SIZE",
    "OTEL_BLRP_MAX_EXPORT_BATCH_SIZE",
    "OTEL_METRIC_EXPORT_INTERVAL",
];

/// The `service.name` when none is set.
const DEFAULT_SERVICE_NAME: &str = "flakeradar";

/// How long one export may take when no variable says: the standard's default.
const DEFAULT_TIMEOUT_MILLIS: u32 = 10_000;

/// The most records a queue may be asked to hold.
///
/// The SDK allocates the whole queue at start, so a mistyped huge number would
/// end the process instead of being refused.
const MAX_QUEUE: usize = 65_536;

/// The shortest time between two metric exports, in milliseconds.
const MIN_METRIC_INTERVAL_MILLIS: u64 = 1_000;

/// The protocol that is spoken.
const PROTOCOL: &str = "http/protobuf";

/// The variables that are set, where an empty one counts as unset.
struct Otel<'a>(&'a BTreeMap<String, String>);

impl<'a> Otel<'a> {
    fn get(&self, name: &str) -> Option<&'a str> {
        self.0
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    }

    /// The variable of one signal, else the one for all of them, with its name.
    fn of(&self, signal: &str, suffix: &str) -> Option<(String, &'a str)> {
        let own = format!("OTEL_EXPORTER_OTLP_{signal}_{suffix}");
        if let Some(value) = self.get(&own) {
            return Some((own, value));
        }
        let all = format!("OTEL_EXPORTER_OTLP_{suffix}");
        self.get(&all).map(|value| (all, value))
    }

    /// A whole number from 1 to `max`, or `default` when unset.
    fn number<T>(&self, name: &str, default: T, max: T) -> Result<T, SettingsError>
    where
        T: std::str::FromStr + PartialOrd + From<u8> + Copy,
    {
        let Some(text) = self.get(name) else {
            return Ok(default);
        };
        text.parse::<T>()
            .ok()
            .filter(|value| *value >= T::from(1) && *value <= max)
            .ok_or_else(|| invalid(name, text, "a whole number above 0 within the limit"))
    }

    /// A duration given in milliseconds.
    fn millis(&self, name: &str, default: u32) -> Result<Duration, SettingsError> {
        self.number(name, default, u32::MAX)
            .map(|millis| Duration::from_millis(millis.into()))
    }
}

fn invalid(variable: &str, value: &str, expected: &'static str) -> SettingsError {
    SettingsError::InvalidValue {
        variable: variable.to_owned(),
        value: value.to_owned(),
        expected,
    }
}

/// A refusal that never repeats the value, which may hold a secret.
fn refused(variable: &str, detail: &'static str) -> SettingsError {
    SettingsError::Telemetry {
        variable: variable.to_owned(),
        detail,
    }
}

/// `name=value` pairs separated by commas, with percent-encoded values.
fn pairs(variable: &str, text: &str) -> Result<Vec<(String, String)>, SettingsError> {
    const DETAIL: &str =
        "expected name=value pairs separated by commas, with percent-encoded values";
    text.split(',')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair
                .split_once('=')
                .ok_or_else(|| refused(variable, DETAIL))?;
            let name = name.trim();
            let value = percent_decode(value.trim()).ok_or_else(|| refused(variable, DETAIL))?;
            if name.is_empty() {
                return Err(refused(variable, DETAIL));
            }
            Ok((name.to_owned(), value))
        })
        .collect()
}

/// The full URL one signal is sent to.
fn endpoint(otel: &Otel<'_>, signal: &str) -> Result<Option<Url>, SettingsError> {
    let Some((variable, text)) = otel.of(signal, "ENDPOINT") else {
        return Ok(None);
    };
    let mut url = Url::parse(text)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
        .ok_or_else(|| refused(&variable, "expected an http or https URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(refused(
            &variable,
            "a URL with a user or password is not accepted; send it with OTEL_EXPORTER_OTLP_HEADERS",
        ));
    }
    // The general endpoint is a base; one signal's own endpoint is used as it is.
    if variable == "OTEL_EXPORTER_OTLP_ENDPOINT" {
        let path = format!(
            "{}/v1/{}",
            url.path().trim_end_matches('/'),
            signal.to_ascii_lowercase()
        );
        url.set_path(&path);
    }
    Ok(Some(url))
}

/// Where one signal goes, or `None` when it is not exported.
fn signal(otel: &Otel<'_>, signal: &str) -> Result<Option<SignalSettings>, SettingsError> {
    let exporter = format!("OTEL_{signal}_EXPORTER");
    match otel.get(&exporter) {
        None | Some("otlp") => {}
        Some("none") => return Ok(None),
        Some(other) => return Err(invalid(&exporter, other, "otlp or none")),
    }
    let Some(endpoint) = endpoint(otel, signal)? else {
        return Ok(None);
    };
    if let Some((variable, protocol)) = otel.of(signal, "PROTOCOL")
        && protocol != PROTOCOL
    {
        return Err(invalid(&variable, protocol, PROTOCOL));
    }
    let mut headers = Vec::new();
    if let Some((variable, text)) = otel.of(signal, "HEADERS") {
        for (name, value) in pairs(&variable, text)? {
            if HeaderName::from_bytes(name.as_bytes()).is_err()
                || HeaderValue::from_str(&value).is_err()
            {
                return Err(refused(
                    &variable,
                    "a header name or value is not allowed in HTTP",
                ));
            }
            headers.push((name, Secret::new(value)));
        }
    }
    let timeout = match otel.of(signal, "TIMEOUT") {
        Some((variable, _)) => otel.millis(&variable, DEFAULT_TIMEOUT_MILLIS)?,
        None => Duration::from_millis(DEFAULT_TIMEOUT_MILLIS.into()),
    };
    let gzip = match otel.of(signal, "COMPRESSION") {
        None | Some((_, "none")) => false,
        Some((_, "gzip")) => true,
        Some((variable, other)) => return Err(invalid(&variable, other, "none or gzip")),
    };
    let ca_pem = match otel.of(signal, "CERTIFICATE") {
        None => None,
        Some((variable, path)) => Some(certificate(&variable, path)?),
    };
    Ok(Some(SignalSettings {
        endpoint,
        headers,
        timeout,
        gzip,
        ca_pem,
    }))
}

/// The bytes of a PEM file with at least one certificate.
fn certificate(variable: &str, path: &str) -> Result<Vec<u8>, SettingsError> {
    let pem = std::fs::read(path).map_err(|_error| refused(variable, "the file cannot be read"))?;
    if reqwest::Certificate::from_pem_bundle(&pem).is_ok_and(|found| !found.is_empty()) {
        Ok(pem)
    } else {
        Err(refused(variable, "the file holds no PEM certificate"))
    }
}

fn sampler(otel: &Otel<'_>) -> Result<SamplerSetting, SettingsError> {
    let ratio = || {
        let Some(text) = otel.get("OTEL_TRACES_SAMPLER_ARG") else {
            return Ok(1.0);
        };
        text.parse::<f64>()
            .ok()
            .filter(|ratio| (0.0..=1.0).contains(ratio))
            .ok_or_else(|| invalid("OTEL_TRACES_SAMPLER_ARG", text, "a number from 0 to 1"))
    };
    Ok(match otel.get("OTEL_TRACES_SAMPLER") {
        None | Some("parentbased_always_on") => SamplerSetting::ParentAlwaysOn,
        Some("parentbased_always_off") => SamplerSetting::ParentAlwaysOff,
        Some("parentbased_traceidratio") => SamplerSetting::ParentRatio(ratio()?),
        Some("always_on") => SamplerSetting::AlwaysOn,
        Some("always_off") => SamplerSetting::AlwaysOff,
        Some("traceidratio") => SamplerSetting::Ratio(ratio()?),
        Some(other) => {
            return Err(invalid(
                "OTEL_TRACES_SAMPLER",
                other,
                "always_on, always_off, traceidratio or one of them after parentbased_",
            ));
        }
    })
}

/// The limits of the processor whose variables start with `prefix`.
fn batch(otel: &Otel<'_>, prefix: &str, delay_millis: u32) -> Result<BatchSettings, SettingsError> {
    let max_queue = otel.number(&format!("{prefix}_MAX_QUEUE_SIZE"), 2048, MAX_QUEUE)?;
    let max_batch = otel.number(&format!("{prefix}_MAX_EXPORT_BATCH_SIZE"), 512, MAX_QUEUE)?;
    Ok(BatchSettings {
        max_queue,
        max_batch: max_batch.min(max_queue),
        delay: otel.millis(&format!("{prefix}_SCHEDULE_DELAY"), delay_millis)?,
    })
}

fn metric_interval(otel: &Otel<'_>) -> Result<Duration, SettingsError> {
    const NAME: &str = "OTEL_METRIC_EXPORT_INTERVAL";
    let interval = otel.millis(NAME, 60_000)?;
    if interval < Duration::from_millis(MIN_METRIC_INTERVAL_MILLIS) {
        let value = otel.get(NAME).unwrap_or_default();
        return Err(invalid(NAME, value, "at least 1000 milliseconds"));
    }
    Ok(interval)
}

/// The standard variables that are set and not read.
fn unsupported(otel: &Otel<'_>) -> Vec<TelemetryWarning> {
    let supported = |name: &str| {
        OTHER_SUPPORTED.contains(&name)
            || name
                .strip_prefix("OTEL_EXPORTER_OTLP_")
                .is_some_and(|rest| {
                    let rest = SIGNALS
                        .iter()
                        .find_map(|signal| rest.strip_prefix(signal)?.strip_prefix('_'))
                        .unwrap_or(rest);
                    PER_SIGNAL.contains(&rest)
                })
    };
    otel.0
        .keys()
        .filter(|name| name.starts_with("OTEL_") && otel.get(name).is_some() && !supported(name))
        .map(|name| TelemetryWarning::Unsupported(name.clone()))
        .collect()
}

/// What is exported, or `None` when nothing is.
fn export(otel: &Otel<'_>) -> Result<Option<Box<ExportSettings>>, SettingsError> {
    let disabled = otel.get("OTEL_SDK_DISABLED").map(str::to_ascii_lowercase);
    let configured = SIGNALS
        .iter()
        .any(|signal| otel.of(signal, "ENDPOINT").is_some());
    match disabled.as_deref() {
        Some("true") => return Ok(None),
        _ if !configured => return Ok(None),
        None | Some("false") => {}
        Some(other) => return Err(invalid("OTEL_SDK_DISABLED", other, "true or false")),
    }
    let [traces, metrics, logs] = [
        signal(otel, "TRACES")?,
        signal(otel, "METRICS")?,
        signal(otel, "LOGS")?,
    ];
    if traces.is_none() && metrics.is_none() && logs.is_none() {
        return Ok(None);
    }
    let resource = match otel.get("OTEL_RESOURCE_ATTRIBUTES") {
        Some(text) => pairs("OTEL_RESOURCE_ATTRIBUTES", text)?,
        None => Vec::new(),
    };
    let service_name = otel
        .get("OTEL_SERVICE_NAME")
        .or_else(|| {
            resource
                .iter()
                .find_map(|(key, value)| (key == "service.name").then_some(value.as_str()))
        })
        .unwrap_or(DEFAULT_SERVICE_NAME)
        .to_owned();
    Ok(Some(Box::new(ExportSettings {
        traces,
        metrics,
        logs,
        resource,
        service_name,
        sampler: sampler(otel)?,
        span_batch: batch(otel, "OTEL_BSP", 5_000)?,
        log_batch: batch(otel, "OTEL_BLRP", 1_000)?,
        metric_interval: metric_interval(otel)?,
        retry: true,
    })))
}

/// Turns the dashboard's telemetry off, with a warning, when no trace is exported.
fn dashboard_needs_traces(settings: &mut TelemetrySettings) {
    let traced = settings
        .export
        .as_ref()
        .is_some_and(|export| export.traces.is_some());
    if settings.dashboard && !traced {
        settings.dashboard = false;
        settings
            .warnings
            .push(TelemetryWarning::DashboardWithoutTraces);
    }
}

/// Reads the telemetry settings from `values`.
///
/// Export is off without an endpoint, and the other variables are then not
/// checked. An empty variable counts as unset.
///
/// # Errors
///
/// Returns [`SettingsError`] naming the variable whose value cannot be used.
pub(super) fn read(values: &BTreeMap<String, String>) -> Result<TelemetrySettings, SettingsError> {
    let otel = Otel(values);
    let export = export(&otel)?;
    let mut settings = TelemetrySettings {
        warnings: export
            .as_ref()
            .map_or_else(Vec::new, |_| unsupported(&otel)),
        dashboard: browser::dashboard(values)?,
        export,
    };
    dashboard_needs_traces(&mut settings);
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use url::Url;

    use super::{SignalSettings, TelemetrySettings, TelemetryWarning, dashboard_needs_traces};
    use crate::settings::Secret;

    #[test]
    fn the_dashboard_stays_on_when_traces_are_exported() {
        let endpoint = SignalSettings {
            endpoint: Url::parse("http://collector:4318/v1/traces").expect("a URL"),
            headers: Vec::new(),
            timeout: Duration::from_secs(10),
            gzip: false,
            ca_pem: None,
        };
        let values = [(
            "OTEL_EXPORTER_OTLP_ENDPOINT".to_owned(),
            "http://collector:4318".to_owned(),
        )];
        let mut settings = super::read(&values.into_iter().collect()).expect("valid settings");
        settings.dashboard = true;
        settings
            .export
            .as_mut()
            .expect("the endpoint configures an export")
            .traces = Some(endpoint);
        dashboard_needs_traces(&mut settings);
        assert!(settings.dashboard);
        assert!(settings.warnings.is_empty(), "{:?}", settings.warnings);
    }

    #[test]
    fn the_dashboard_is_off_with_a_warning_without_trace_export() {
        let mut settings = TelemetrySettings {
            dashboard: true,
            ..TelemetrySettings::default()
        };
        dashboard_needs_traces(&mut settings);
        assert!(!settings.dashboard);
        assert_eq!(
            settings.warnings,
            [TelemetryWarning::DashboardWithoutTraces]
        );
    }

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
