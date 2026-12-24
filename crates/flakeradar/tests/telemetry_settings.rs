//! The `OTEL_*` settings: what each variable does and what is refused.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when the rule under test is wrong"
)]

use std::collections::BTreeMap;
use std::time::Duration;

use flakeradar::settings::telemetry::{
    ExportSettings, SamplerSetting, TelemetrySettings, TelemetryWarning,
};
use flakeradar::settings::{Settings, SettingsError};

const BASE: (&str, &str) = ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://collector:4318");

fn read(pairs: &[(&str, &str)]) -> Result<TelemetrySettings, SettingsError> {
    let values: BTreeMap<String, String> = pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    Settings::from_map(&values).map(|settings| settings.telemetry)
}

/// The export of `pairs` on top of the general endpoint.
fn export(pairs: &[(&str, &str)]) -> ExportSettings {
    let mut all = vec![BASE];
    all.extend_from_slice(pairs);
    *read(&all)
        .expect("valid settings")
        .export
        .expect("export is on")
}

/// The refusal of `pairs` on top of the general endpoint, as text.
fn refusal(pairs: &[(&str, &str)]) -> String {
    let mut all = vec![BASE];
    all.extend_from_slice(pairs);
    match read(&all) {
        Err(error) => error.to_string(),
        Ok(settings) => panic!("accepted {pairs:?}: {settings:?}"),
    }
}

#[test]
fn nothing_is_exported_without_an_endpoint_or_when_disabled() {
    let off = [
        vec![],
        // Not checked while export is off.
        vec![("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc")],
        vec![("OTEL_EXPORTER_OTLP_ENDPOINT", "  ")],
        vec![BASE, ("OTEL_SDK_DISABLED", "TRUE")],
        vec![
            BASE,
            ("OTEL_TRACES_EXPORTER", "none"),
            ("OTEL_METRICS_EXPORTER", "none"),
            ("OTEL_LOGS_EXPORTER", "none"),
        ],
    ];
    for pairs in off {
        let settings = read(&pairs).expect("valid settings");
        assert_eq!(settings, TelemetrySettings::default(), "{pairs:?}");
    }
}

#[test]
fn the_defaults_are_the_standard_ones() {
    let export = export(&[]);
    let traces = export.traces.expect("traces");
    assert_eq!(traces.endpoint.as_str(), "http://collector:4318/v1/traces");
    assert_eq!(
        export.metrics.expect("metrics").endpoint.as_str(),
        "http://collector:4318/v1/metrics"
    );
    assert_eq!(
        export.logs.expect("logs").endpoint.as_str(),
        "http://collector:4318/v1/logs"
    );
    assert_eq!(traces.timeout, Duration::from_secs(10));
    assert!(!traces.gzip);
    assert_eq!(traces.headers, Vec::new());
    assert!(traces.ca_pem.is_none());
    assert_eq!(export.service_name, "flakeradar");
    assert_eq!(export.sampler, SamplerSetting::ParentAlwaysOn);
    assert_eq!(export.metric_interval, Duration::from_secs(60));
    assert_eq!(export.span_batch.max_queue, 2048);
    assert_eq!(export.span_batch.max_batch, 512);
    assert_eq!(export.span_batch.delay, Duration::from_secs(5));
    assert_eq!(export.log_batch.delay, Duration::from_secs(1));
    assert!(export.retry);
}

#[test]
fn one_signal_takes_its_own_variables_over_the_general_ones() {
    let export = export(&[
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://collector:4318/base/"),
        (
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            "https://traces:1/as/is",
        ),
        ("OTEL_EXPORTER_OTLP_HEADERS", "a=general,b=general"),
        ("OTEL_EXPORTER_OTLP_TRACES_HEADERS", "c=own%3D%20x"),
        ("OTEL_EXPORTER_OTLP_TIMEOUT", "1500"),
        ("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT", "2500"),
        ("OTEL_EXPORTER_OTLP_COMPRESSION", "gzip"),
        ("OTEL_EXPORTER_OTLP_LOGS_COMPRESSION", "none"),
        ("OTEL_LOGS_EXPORTER", "otlp"),
        ("OTEL_METRICS_EXPORTER", "none"),
    ]);
    assert!(export.metrics.is_none());
    let traces = export.traces.expect("traces");
    let logs = export.logs.expect("logs");
    assert_eq!(traces.endpoint.as_str(), "https://traces:1/as/is");
    assert_eq!(logs.endpoint.as_str(), "http://collector:4318/base/v1/logs");
    let headers: Vec<(&str, &str)> = traces
        .headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.expose()))
        .collect();
    assert_eq!(headers, [("c", "own= x")]);
    assert_eq!(logs.headers.len(), 2);
    assert_eq!(traces.timeout, Duration::from_millis(2500));
    assert_eq!(logs.timeout, Duration::from_millis(1500));
    assert!(traces.gzip);
    assert!(!logs.gzip);
}

#[test]
fn a_signal_endpoint_alone_exports_only_that_signal() {
    let settings = read(&[("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", "http://logs/v1/logs")])
        .expect("valid settings");
    let export = settings.export.expect("export is on");
    assert!(export.traces.is_none() && export.metrics.is_none());
    assert!(export.logs.is_some());
}

#[test]
fn each_sampler_and_limit_is_read() {
    for (name, argument, expected) in [
        ("always_on", "", SamplerSetting::AlwaysOn),
        ("always_off", "", SamplerSetting::AlwaysOff),
        ("traceidratio", "0.25", SamplerSetting::Ratio(0.25)),
        ("traceidratio", "", SamplerSetting::Ratio(1.0)),
        ("parentbased_always_on", "", SamplerSetting::ParentAlwaysOn),
        (
            "parentbased_always_off",
            "",
            SamplerSetting::ParentAlwaysOff,
        ),
        (
            "parentbased_traceidratio",
            "0",
            SamplerSetting::ParentRatio(0.0),
        ),
    ] {
        let export = export(&[
            ("OTEL_TRACES_SAMPLER", name),
            ("OTEL_TRACES_SAMPLER_ARG", argument),
        ]);
        assert_eq!(export.sampler, expected, "{name} {argument}");
    }
    let export = export(&[
        ("OTEL_BSP_MAX_QUEUE_SIZE", "4"),
        ("OTEL_BSP_SCHEDULE_DELAY", "7"),
        ("OTEL_BLRP_MAX_QUEUE_SIZE", "100"),
        ("OTEL_BLRP_MAX_EXPORT_BATCH_SIZE", "10"),
        ("OTEL_BLRP_SCHEDULE_DELAY", "9"),
        ("OTEL_METRIC_EXPORT_INTERVAL", "11000"),
    ]);
    assert_eq!(
        (export.span_batch.max_queue, export.span_batch.max_batch),
        (4, 4)
    );
    assert_eq!(export.span_batch.delay, Duration::from_millis(7));
    assert_eq!(
        (export.log_batch.max_queue, export.log_batch.max_batch),
        (100, 10)
    );
    assert_eq!(export.log_batch.delay, Duration::from_millis(9));
    assert_eq!(export.metric_interval, Duration::from_secs(11));
}

#[test]
fn the_service_name_comes_from_its_variable_before_the_resource_attributes() {
    let attributes = (
        "OTEL_RESOURCE_ATTRIBUTES",
        "service.name=from-attributes, team=a%2Cb",
    );
    assert_eq!(export(&[attributes]).service_name, "from-attributes");
    let named = export(&[attributes, ("OTEL_SERVICE_NAME", "from-name")]);
    assert_eq!(named.service_name, "from-name");
    assert_eq!(named.resource[1], ("team".to_owned(), "a,b".to_owned()));
}

#[test]
fn a_wrong_value_is_refused_by_the_name_of_its_variable() {
    let certificate = std::env::temp_dir().join(format!("otel-not-a-pem-{}", std::process::id()));
    std::fs::write(&certificate, "not a certificate").expect("the file is written");
    let certificate = certificate.to_str().expect("UTF-8");
    for (name, value) in [
        ("OTEL_SDK_DISABLED", "yes"),
        ("OTEL_TRACES_EXPORTER", "console"),
        ("OTEL_METRICS_EXPORTER", "prometheus"),
        ("OTEL_LOGS_EXPORTER", "OTLP "),
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
        ("OTEL_EXPORTER_OTLP_LOGS_PROTOCOL", "http/json"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "collector:4318"),
        ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "unix:///tmp/c"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "no-equals-sign"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "=value"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "a=%FF"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "bad name=x"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "a=x%0Ay"),
        ("OTEL_EXPORTER_OTLP_TIMEOUT", "10s"),
        ("OTEL_EXPORTER_OTLP_TIMEOUT", "0"),
        ("OTEL_EXPORTER_OTLP_COMPRESSION", "zstd"),
        ("OTEL_EXPORTER_OTLP_CERTIFICATE", "/no/such/file"),
        ("OTEL_EXPORTER_OTLP_CERTIFICATE", certificate),
        ("OTEL_TRACES_SAMPLER", "jaeger_remote"),
        ("OTEL_RESOURCE_ATTRIBUTES", "team"),
        ("OTEL_BSP_MAX_QUEUE_SIZE", "99999999999"),
        ("OTEL_BSP_MAX_EXPORT_BATCH_SIZE", "-1"),
        ("OTEL_BSP_SCHEDULE_DELAY", "0"),
        ("OTEL_BLRP_MAX_QUEUE_SIZE", "many"),
        ("OTEL_METRIC_EXPORT_INTERVAL", "1.5"),
        ("OTEL_METRIC_EXPORT_INTERVAL", "999"),
        ("OTEL_BSP_MAX_QUEUE_SIZE", "65537"),
        ("OTEL_BLRP_MAX_EXPORT_BATCH_SIZE", "65537"),
    ] {
        let text = refusal(&[(name, value)]);
        assert!(text.contains(name), "{name}={value}: {text}");
    }
    for argument in ["2", "-0.1", "NaN", "half"] {
        let text = refusal(&[
            ("OTEL_TRACES_SAMPLER", "traceidratio"),
            ("OTEL_TRACES_SAMPLER_ARG", argument),
        ]);
        assert!(text.contains("OTEL_TRACES_SAMPLER_ARG"), "{text}");
    }
}

#[test]
fn no_refusal_or_debug_text_shows_a_header_value_or_a_url_password() {
    for pairs in [
        [("OTEL_EXPORTER_OTLP_HEADERS", "authorization t0p-secret")],
        [("OTEL_EXPORTER_OTLP_HEADERS", "bad name=t0p-secret")],
        [("OTEL_EXPORTER_OTLP_HEADERS", "a=t0p-secret%0A")],
        [("OTEL_EXPORTER_OTLP_ENDPOINT", "http://u:t0p-secret@c")],
        [("OTEL_EXPORTER_OTLP_ENDPOINT", "t0p-secret")],
    ] {
        let text = refusal(&pairs);
        assert!(!text.contains("t0p-secret"), "{text}");
    }
    let export = export(&[("OTEL_EXPORTER_OTLP_HEADERS", "authorization=t0p-secret")]);
    assert!(!format!("{export:?}").contains("t0p-secret"));
}

#[test]
fn a_standard_variable_that_is_not_supported_is_named_in_a_warning() {
    let settings = read(&[
        BASE,
        ("OTEL_PROPAGATORS", "b3"),
        ("OTEL_BSP_EXPORT_TIMEOUT", "1"),
        ("OTEL_EXPORTER_OTLP_TRACES_INSECURE", "true"),
        ("OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE", "delta"),
        ("OTEL_EMPTY_IS_UNSET", ""),
        ("OTEL_EXPORTER_OTLP_TRACES_HEADERS", "a=b"),
    ])
    .expect("valid settings");
    let named = [
        "OTEL_BSP_EXPORT_TIMEOUT",
        "OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE",
        "OTEL_EXPORTER_OTLP_TRACES_INSECURE",
        "OTEL_PROPAGATORS",
    ]
    .map(|name| TelemetryWarning::Unsupported(name.to_owned()));
    assert_eq!(settings.warnings, named);
}

#[test]
fn a_password_alone_in_an_endpoint_is_refused() {
    let detail = refusal(&[(
        "OTEL_EXPORTER_OTLP_ENDPOINT",
        "http://:secret@collector:4318",
    )]);
    assert!(detail.contains("user or password"), "{detail}");
    assert!(!detail.contains("secret"), "{detail}");
}

#[test]
fn the_one_supported_protocol_may_be_named() {
    let export = export(&[("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf")]);
    assert!(export.traces.is_some() && export.metrics.is_some() && export.logs.is_some());
}

#[test]
fn an_endpoint_with_every_signal_turned_off_exports_nothing() {
    let settings = read(&[
        BASE,
        ("OTEL_TRACES_EXPORTER", "none"),
        ("OTEL_METRICS_EXPORTER", "none"),
        ("OTEL_LOGS_EXPORTER", "none"),
    ])
    .expect("valid settings");
    assert!(settings.export.is_none());
}
