//! The checks, the translation and the settings of the dashboard's records.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use axum::http::Method;
use opentelemetry::KeyValue;
use opentelemetry::trace::{SpanId, TraceId};
use serde_json::{Value, json};

use super::{Batch, ErrorKind, Known, Record, Route, Script, check, dashboard, translate};
use crate::settings::SettingsError;
use crate::settings::telemetry::SamplerSetting;
use crate::telemetry::allow::{self, Signal};

const TRACE: &str = "0123456789abcdef0123456789abcdef";
const SPAN: &str = "0123456789abcdef";
const SPAN_2: &str = "fedcba9876543210";
const NOW: Duration = Duration::from_secs(1_700_000_000);

fn known_routes() -> Vec<String> {
    vec!["/api/tests".to_owned(), "/api/tests/{test_id}".to_owned()]
}

fn known_script(script: &str) -> bool {
    script == "/assets/index-abc.js"
}

/// A batch from JSON values.
fn batch(records: Vec<Value>) -> Batch {
    Batch { v: 1, records }
}

fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + NOW
}

#[test]
fn a_batch_of_the_wrong_version_or_over_the_cap_is_dropped() {
    let routes = known_routes();
    let scripts = known_script;
    let known = Known {
        routes: &routes,
        scripts: &scripts,
    };
    assert_eq!(
        check(
            Batch {
                v: 2,
                records: vec![]
            },
            &known
        )
        .len(),
        0
    );
    let records: Vec<Value> = std::iter::repeat_with(
        || json!({"type":"page_load","age_ms":0,"duration_ms":1,"ttfb_ms":1,"dom_ms":1}),
    )
    .take(101)
    .collect();
    assert_eq!(check(batch(records), &known).len(), 100);
}

#[test]
fn a_bad_record_is_dropped_and_the_good_ones_stay() {
    let routes = known_routes();
    let scripts = known_script;
    let known = Known {
        routes: &routes,
        scripts: &scripts,
    };
    let records = vec![
        json!({"type":"page_load","age_ms":0,"duration_ms":10,"ttfb_ms":2,"dom_ms":5,"fcp_ms":3}),
        json!({"type":"page_load","age_ms":3_600_001,"duration_ms":10,"ttfb_ms":2,"dom_ms":5}),
        json!({"type":"page_load","age_ms":0,"duration_ms":-1,"ttfb_ms":2,"dom_ms":5}),
        json!({"type":"page_load","age_ms":0,"duration_ms":1,"ttfb_ms":2,"dom_ms":5,"fcp_ms":-2}),
        json!({"type":"page_load","age_ms":0,"duration_ms":1,"ttfb_ms":2,"dom_ms":5,"fcp_ms":null}),
        json!({"type":"unknown","age_ms":0}),
    ];
    let records = check(batch(records), &known);
    assert_eq!(
        records,
        [
            Record::PageLoad {
                age_ms: 0,
                duration_ms: 10.0,
                ttfb_ms: 2.0,
                dom_ms: 5.0,
                fcp_ms: Some(3.0),
            },
            Record::PageLoad {
                age_ms: 0,
                duration_ms: 1.0,
                ttfb_ms: 2.0,
                dom_ms: 5.0,
                fcp_ms: None,
            },
        ]
    );
}

#[test]
fn an_unknown_route_script_or_error_type_becomes_other() {
    let routes = known_routes();
    let scripts = known_script;
    let known = Known {
        routes: &routes,
        scripts: &scripts,
    };
    let records = vec![
        json!({"type":"api","age_ms":5,"trace_id":TRACE,"span_id":SPAN,"method":"GET","route":"/api/secret","status":200,"duration_ms":2}),
        json!({"type":"api","age_ms":5,"trace_id":TRACE,"span_id":SPAN_2,"method":"POST","route":"/api/tests/{test_id}","status":null,"duration_ms":2}),
        json!({"type":"error","age_ms":5,"error_type":"CustomError","script":"/assets/secret.js","line":4,"column":9}),
        json!({"type":"error","age_ms":5,"error_type":"TypeError","script":"/assets/index-abc.js","line":4,"column":9}),
    ];
    let records = check(batch(records), &known);
    assert_eq!(
        records,
        [
            Record::Api {
                age_ms: 5,
                trace_id: TraceId::from_hex(TRACE).expect("trace"),
                span_id: SpanId::from_hex(SPAN).expect("span"),
                method: Method::GET,
                route: Route("other".to_owned()),
                status: Some(200),
                duration_ms: 2.0,
            },
            Record::Api {
                age_ms: 5,
                trace_id: TraceId::from_hex(TRACE).expect("trace"),
                span_id: SpanId::from_hex(SPAN_2).expect("span"),
                method: Method::POST,
                route: Route("/api/tests/{test_id}".to_owned()),
                status: None,
                duration_ms: 2.0,
            },
            Record::Error {
                age_ms: 5,
                kind: ErrorKind::Other,
                script: Script("other".to_owned()),
                line: 4,
                column: 9,
            },
            Record::Error {
                age_ms: 5,
                kind: ErrorKind::Type,
                script: Script("/assets/index-abc.js".to_owned()),
                line: 4,
                column: 9,
            },
        ]
    );
}

#[test]
fn a_record_that_repeats_a_span_id_in_its_batch_is_dropped() {
    let routes = known_routes();
    let scripts = known_script;
    let known = Known {
        routes: &routes,
        scripts: &scripts,
    };
    let record = |trace_id: &str, span_id: &str| {
        json!({
            "type":"api","age_ms":1,"trace_id":trace_id,"span_id":span_id,
            "method":"GET","route":"/api/tests","status":200,"duration_ms":1
        })
    };
    let records = vec![
        record(TRACE, SPAN),
        record(TRACE, SPAN),
        record("ffffffffffffffffffffffffffffffff", SPAN),
        record(TRACE, SPAN_2),
    ];
    let parsed = check(batch(records), &known);
    assert_eq!(
        parsed,
        [
            Record::Api {
                age_ms: 1,
                trace_id: TraceId::from_hex(TRACE).expect("trace"),
                span_id: SpanId::from_hex(SPAN).expect("span"),
                method: Method::GET,
                route: Route("/api/tests".to_owned()),
                status: Some(200),
                duration_ms: 1.0,
            },
            Record::Api {
                age_ms: 1,
                trace_id: TraceId::from_hex(TRACE).expect("trace"),
                span_id: SpanId::from_hex(SPAN_2).expect("span"),
                method: Method::GET,
                route: Route("/api/tests".to_owned()),
                status: Some(200),
                duration_ms: 1.0,
            },
        ]
    );
}

#[test]
fn bad_api_ids_method_status_and_lines_are_dropped() {
    let routes = known_routes();
    let scripts = known_script;
    let known = Known {
        routes: &routes,
        scripts: &scripts,
    };
    let mut records = Vec::new();
    for (trace_id, span_id, method, status) in [
        ("", SPAN, "GET", json!(200)),
        (TRACE, "0000000000000000", "GET", json!(200)),
        (TRACE, SPAN, "get", json!(200)),
        (TRACE, SPAN, "GET", json!(99)),
        (TRACE, SPAN, "GET", json!(600)),
        (TRACE, SPAN, "GET", json!("200")),
        ("00000000000000000000000000000000", SPAN, "GET", json!(200)),
        ("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz", SPAN, "GET", json!(200)),
    ] {
        records.push(json!({
            "type":"api", "age_ms":1, "trace_id":trace_id, "span_id":span_id,
            "method":method, "route":"/api/tests", "status":status, "duration_ms":1
        }));
    }
    records.push(json!({
        "type":"error", "age_ms":1, "error_type":"Error",
        "script":"/assets/index-abc.js", "line":4_294_967_296_u64, "column":1
    }));
    records.push(json!({
        "type":"error", "age_ms":1, "error_type":"Error",
        "script":"/assets/index-abc.js", "line":1, "column":1
    }));
    let records = check(batch(records), &known);
    assert_eq!(
        records,
        [Record::Error {
            age_ms: 1,
            kind: ErrorKind::Error,
            script: Script("/assets/index-abc.js".to_owned()),
            line: 1,
            column: 1,
        }]
    );
}

#[test]
fn every_standard_method_parses_and_long_or_missing_values_are_handled() {
    let routes = known_routes();
    let scripts = known_script;
    let known = Known {
        routes: &routes,
        scripts: &scripts,
    };
    let methods = [
        "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "CONNECT", "TRACE",
    ];
    let records: Vec<Value> = methods
        .iter()
        .enumerate()
        .map(|(index, method)| {
            json!({
                "type":"api","age_ms":1,"trace_id":TRACE,
                "span_id":format!("{:016x}", index + 1),
                "method":method,"route":"/api/tests","duration_ms":1
            })
        })
        .collect();
    let parsed = check(batch(records), &known);
    assert_eq!(parsed.len(), methods.len());
    for (record, method) in parsed.iter().zip(methods) {
        assert!(
            matches!(record, Record::Api { method: found, status: None, .. } if found.as_str() == method)
        );
    }
    let long = "x".repeat(513);
    let long_records = vec![
        json!({"type":"api","age_ms":1,"trace_id":TRACE,"span_id":SPAN,"method":"GET","route":long,"status":200,"duration_ms":1}),
        json!({"type":"error","age_ms":1,"error_type":"Error","script":long,"line":1,"column":1}),
        json!({"type":"page_load","age_ms":1,"ttfb_ms":1,"dom_ms":1}),
    ];
    let long_parsed = check(batch(long_records), &known);
    assert_eq!(long_parsed.len(), 2);
    assert!(matches!(&long_parsed[0], Record::Api { route, .. } if route.0 == "other"));
    assert!(matches!(&long_parsed[1], Record::Error { script, .. } if script.0 == "other"));
}

#[test]
fn every_standard_error_kind_round_trips_and_unknown_names_are_other() {
    for (name, kind) in [
        ("Error", ErrorKind::Error),
        ("EvalError", ErrorKind::Eval),
        ("RangeError", ErrorKind::Range),
        ("ReferenceError", ErrorKind::Reference),
        ("SyntaxError", ErrorKind::Syntax),
        ("TypeError", ErrorKind::Type),
        ("URIError", ErrorKind::Uri),
        ("AggregateError", ErrorKind::Aggregate),
        ("SomethingElse", ErrorKind::Other),
    ] {
        assert_eq!(ErrorKind::from_name(name), kind);
        if kind == ErrorKind::Other {
            assert_eq!(kind.as_str(), "other");
        } else {
            assert_eq!(kind.as_str(), name);
        }
    }
}

#[test]
fn a_page_load_becomes_a_span_with_its_timings_and_the_server_clock() {
    let records = vec![
        Record::PageLoad {
            age_ms: 1_200,
            duration_ms: 830.0,
            ttfb_ms: 40.0,
            dom_ms: 500.0,
            fcp_ms: Some(420.0),
        },
        Record::PageLoad {
            age_ms: 0,
            duration_ms: 1.0,
            ttfb_ms: 1.0,
            dom_ms: 1.0,
            fcp_ms: None,
        },
    ];
    let (spans, errors) = translate(records, now(), &SamplerSetting::AlwaysOn);
    assert_eq!(errors.len(), 0);
    assert_eq!(spans.len(), 2);
    let first = &spans[0];
    assert_eq!(first.name, "page.load");
    assert_eq!(first.span_kind, opentelemetry::trace::SpanKind::Internal);
    assert_eq!(first.start_time, now() - Duration::from_millis(2_030));
    assert_eq!(first.end_time, now() - Duration::from_millis(1_200));
    assert_eq!(
        first.attributes,
        [
            KeyValue::new("browser.ttfb_ms", 40.0),
            KeyValue::new("browser.dom_ms", 500.0),
            KeyValue::new("browser.fcp_ms", 420.0),
        ]
    );
    assert!(
        !spans[1]
            .attributes
            .iter()
            .any(|kv| kv.key.as_str() == "browser.fcp_ms")
    );
    assert!(first.span_context.trace_id() != TraceId::INVALID);
    assert!(first.span_context.span_id() != SpanId::INVALID);
    assert_eq!(first.instrumentation_scope.name(), "flakeradar-dashboard");
}

#[test]
fn an_api_call_becomes_a_client_span_from_the_browser_ids() {
    let trace_id = TraceId::from_hex(TRACE).expect("trace");
    let span_id = SpanId::from_hex(SPAN).expect("span");
    let records = vec![
        Record::Api {
            age_ms: 90,
            trace_id,
            span_id,
            method: Method::GET,
            route: Route("/api/tests/{test_id}".to_owned()),
            status: Some(200),
            duration_ms: 31.0,
        },
        Record::Api {
            age_ms: 90,
            trace_id,
            span_id,
            method: Method::POST,
            route: Route("/api/tests".to_owned()),
            status: Some(503),
            duration_ms: 31.0,
        },
        Record::Api {
            age_ms: 90,
            trace_id,
            span_id,
            method: Method::GET,
            route: Route("other".to_owned()),
            status: None,
            duration_ms: 31.0,
        },
    ];
    let (spans, _) = translate(records, now(), &SamplerSetting::AlwaysOn);
    assert_eq!(spans.len(), 3);
    let first = &spans[0];
    assert_eq!(first.name, "GET /api/tests/{test_id}");
    assert_eq!(first.span_context.trace_id(), trace_id);
    assert_eq!(first.span_context.span_id(), span_id);
    assert_eq!(first.parent_span_id, SpanId::INVALID);
    assert_eq!(first.span_kind, opentelemetry::trace::SpanKind::Client);
    assert_eq!(first.start_time, now() - Duration::from_millis(121));
    assert_eq!(first.end_time, now() - Duration::from_millis(90));
    assert_eq!(
        first.attributes,
        [
            KeyValue::new("http.request.method", "GET".to_owned()),
            KeyValue::new("http.route", "/api/tests/{test_id}".to_owned()),
            KeyValue::new("http.response.status_code", 200_i64),
        ]
    );
    assert_eq!(spans[1].status, opentelemetry::trace::Status::error(""));
    assert_eq!(spans[1].name, "POST /api/tests");
    assert_eq!(
        spans[2].attributes.get(2),
        Some(&KeyValue::new("error.type", "network".to_owned()))
    );
    assert_eq!(spans[2].status, opentelemetry::trace::Status::error(""));
}

#[test]
fn an_error_becomes_a_log_record_at_its_server_time() {
    let records = vec![Record::Error {
        age_ms: 5,
        kind: ErrorKind::Type,
        script: Script("/assets/index-abc.js".to_owned()),
        line: 1,
        column: 20,
    }];
    let (spans, errors) = translate(records, now(), &SamplerSetting::AlwaysOn);
    assert_eq!(spans.len(), 0);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].at, now() - Duration::from_millis(5));
    assert_eq!(errors[0].kind, ErrorKind::Type);
    assert_eq!(errors[0].script.0, "/assets/index-abc.js");
    assert_eq!(errors[0].line, 1);
    assert_eq!(errors[0].column, 20);
}

#[test]
fn the_sampler_drops_spans_by_trace_id_and_keeps_errors() {
    let api_with = |trace_id: TraceId| Record::Api {
        age_ms: 1,
        trace_id,
        span_id: SpanId::from_hex(SPAN).expect("span"),
        method: Method::GET,
        route: Route("/api/tests".to_owned()),
        status: Some(200),
        duration_ms: 1.0,
    };
    let error = Record::Error {
        age_ms: 1,
        kind: ErrorKind::Error,
        script: Script("other".to_owned()),
        line: 1,
        column: 1,
    };
    let dropped = TraceId::from_hex("0000000000000000ffffffffffffffff").expect("trace");
    for (sampler, kept) in [
        (SamplerSetting::AlwaysOn, true),
        (SamplerSetting::AlwaysOff, false),
        (SamplerSetting::ParentAlwaysOn, true),
        (SamplerSetting::ParentAlwaysOff, false),
    ] {
        let (spans, errors) = translate(vec![api_with(dropped), error.clone()], now(), &sampler);
        assert_eq!(spans.len(), usize::from(kept), "{sampler:?}");
        assert_eq!(errors.len(), 1, "{sampler:?}");
    }
    let page = Record::PageLoad {
        age_ms: 0,
        duration_ms: 1.0,
        ttfb_ms: 1.0,
        dom_ms: 1.0,
        fcp_ms: None,
    };
    let page_dropped = translate(vec![page], now(), &SamplerSetting::AlwaysOff);
    assert_eq!(page_dropped.0.len(), 0);
    let at_epoch = translate(
        vec![Record::PageLoad {
            age_ms: 0,
            duration_ms: 1e12,
            ttfb_ms: 0.0,
            dom_ms: 0.0,
            fcp_ms: None,
        }],
        SystemTime::UNIX_EPOCH,
        &SamplerSetting::AlwaysOn,
    );
    assert_eq!(at_epoch.0[0].start_time, SystemTime::UNIX_EPOCH);
    assert_eq!(at_epoch.0[0].end_time, SystemTime::UNIX_EPOCH);
    let ratio_dropped = translate(
        vec![api_with(dropped), error.clone()],
        now(),
        &SamplerSetting::Ratio(0.5),
    );
    assert_eq!(ratio_dropped.0.len(), 0);
    let kept_id = TraceId::from_hex("00000000000000000000000000000001").expect("trace");
    let kept = translate(
        vec![api_with(kept_id), error],
        now(),
        &SamplerSetting::ParentRatio(0.5),
    );
    assert_eq!(kept.0.len(), 1);
    assert_eq!(kept.1.len(), 1);
    for sampler in [SamplerSetting::Ratio(0.0), SamplerSetting::Ratio(f64::NAN)] {
        let zero = translate(vec![api_with(kept_id)], now(), &sampler);
        assert!(zero.0.is_empty(), "{sampler:?}");
    }
    let saturated = translate(
        vec![Record::PageLoad {
            age_ms: u64::MAX,
            duration_ms: f64::NAN,
            ttfb_ms: 0.0,
            dom_ms: 0.0,
            fcp_ms: None,
        }],
        now(),
        &SamplerSetting::Ratio(1.0),
    );
    assert_eq!(saturated.0.len(), 1);
    assert_eq!(saturated.0[0].start_time, SystemTime::UNIX_EPOCH);
}

#[test]
fn the_dashboard_setting_reads_each_boolean_spelling_and_refuses_the_rest() {
    let mut values = BTreeMap::new();
    assert_eq!(dashboard(&values).ok(), Some(false));
    for text in ["1", "true", "TRUE", "yes", "On", "t", "y"] {
        values.insert("FLAKERADAR_OTEL_DASHBOARD".to_owned(), text.to_owned());
        assert_eq!(dashboard(&values).ok(), Some(true), "{text}");
    }
    for text in ["0", "false", "No", "OFF", "f", "n"] {
        values.insert("FLAKERADAR_OTEL_DASHBOARD".to_owned(), text.to_owned());
        assert_eq!(dashboard(&values).ok(), Some(false), "{text}");
    }
    for text in ["", "perhaps", " true "] {
        values.insert("FLAKERADAR_OTEL_DASHBOARD".to_owned(), text.to_owned());
        let error = dashboard(&values).expect_err("refused");
        assert!(matches!(error, SettingsError::InvalidValue { .. }));
        assert!(
            error.to_string().contains("FLAKERADAR_OTEL_DASHBOARD"),
            "{error}"
        );
    }
}

#[test]
fn the_browser_fields_are_named_by_the_allow_list_and_private_fields_are_not() {
    for key in ["browser.ttfb_ms", "browser.dom_ms", "browser.fcp_ms"] {
        assert!(allow::attribute(Signal::Trace, key), "{key}");
        assert!(!allow::attribute(Signal::Log, key), "{key}");
    }
    for key in ["code.file.path", "code.line.number", "code.column.number"] {
        assert!(allow::attribute(Signal::Log, key), "{key}");
        assert!(!allow::attribute(Signal::Trace, key), "{key}");
    }
    for key in ["message", "error", "url", "path", "script"] {
        assert!(!allow::attribute(Signal::Trace, key), "{key}");
        assert!(!allow::attribute(Signal::Log, key), "{key}");
    }
}

#[test]
fn debug_output_of_the_known_values_shows_the_routes_and_no_more() {
    let routes = ["/api/tests".to_owned()];
    let known = Known {
        routes: &routes,
        scripts: &known_script,
    };
    assert_eq!(
        format!("{known:?}"),
        r#"Known { routes: ["/api/tests"], .. }"#
    );
}
