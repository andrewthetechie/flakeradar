//! The contract of `telemetry::spans`: what each span records, and that the
//! export layer's sampler never hides a span from the other layers.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the rule under test is wrong"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::Method;
use flakeradar::telemetry::metrics::{DROPPED_EVENT, DroppedQueue, dropped};
use flakeradar::telemetry::spans::{self, BackgroundTask, OidcCall, Peer, RequestTrace, TARGET};
use flakeradar_core::auth::{AccessLevel, Caller, Scope};
use flakeradar_core::tracker::TrackerKind;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider, SpanData, SpanExporter};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{Layer, Registry};
use url::Url;

/// The fields of one closed span or one event.
type Fields = BTreeMap<String, String>;

/// Writes each value into a map by its field's name.
struct Into_<'a>(&'a mut Fields);

impl Visit for Into_<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let _ = self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        let _ = self.0.insert(field.name().to_owned(), value.to_owned());
    }
}

/// A layer that sees what the metrics layer will see: spans as they close.
#[derive(Clone, Default)]
struct Seen {
    spans: Arc<Mutex<Vec<(String, Fields)>>>,
    events: Arc<Mutex<Vec<(String, String, Fields)>>>,
}

impl Seen {
    fn span(&self, name: &str) -> Fields {
        let spans = self.spans.lock().expect("the spans");
        let mut found = spans.iter().filter(|(found, _)| found == name);
        let span = found.next().expect("the span closed").1.clone();
        assert!(found.next().is_none(), "one {name} span");
        span
    }
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Seen {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut fields = Fields::new();
        attrs.record(&mut Into_(&mut fields));
        ctx.span(id)
            .expect("a new span")
            .extensions_mut()
            .insert(fields);
    }

    fn on_record(&self, span: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let open = ctx.span(span).expect("an open span");
        let mut extensions = open.extensions_mut();
        values.record(&mut Into_(
            extensions.get_mut::<Fields>().expect("its fields"),
        ));
    }

    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields::new();
        event.record(&mut Into_(&mut fields));
        self.events.lock().expect("the events").push((
            event.metadata().name().to_owned(),
            event.metadata().target().to_owned(),
            fields,
        ));
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        let span = ctx.span(&id).expect("a closing span");
        let fields = span
            .extensions()
            .get::<Fields>()
            .cloned()
            .unwrap_or_default();
        self.spans
            .lock()
            .expect("the spans")
            .push((span.name().to_owned(), fields));
    }
}

/// Keeps what an export layer hands to the wire.
#[derive(Debug, Clone, Default)]
struct Exported(Arc<Mutex<Vec<SpanData>>>);

impl SpanExporter for Exported {
    fn export(&self, batch: Vec<SpanData>) -> impl Future<Output = OTelSdkResult> + Send {
        self.0.lock().expect("the batch").extend(batch);
        std::future::ready(Ok(()))
    }
}

/// Runs `work` under an export layer with `sampler` beside a [`Seen`] layer.
fn traced(sampler: Sampler, work: impl FnOnce()) -> (Seen, Vec<SpanData>) {
    let exported = Exported::default();
    let provider = SdkTracerProvider::builder()
        .with_sampler(sampler)
        .with_simple_exporter(exported.clone())
        .build();
    let seen = Seen::default();
    let export = tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("test"))
        .with_filter(filter_fn(|metadata| metadata.target() == TARGET));
    let subscriber = Registry::default().with(export).with(seen.clone());
    tracing::subscriber::with_default(subscriber, work);
    let spans = exported.0.lock().expect("the batch").clone();
    (seen, spans)
}

/// PR 3's metrics measure from spans, so a sampler that keeps nothing must not
/// disable a span for the layers beside the export layer.
#[test]
fn a_sampler_that_drops_every_trace_hides_no_span_from_other_layers() {
    for (sampler, kept) in [(Sampler::AlwaysOn, 1), (Sampler::AlwaysOff, 0)] {
        let (seen, exported) = traced(sampler, || {
            let span = spans::server(&Method::GET, Some("/api/tests"));
            span.in_scope(|| {
                assert_eq!(spans::current_link().is_some(), kept == 1);
                assert_eq!(spans::current_traceparent().is_some(), kept == 1);
            });
            span.record("http.response.status_code", 200_u16);
        });
        assert_eq!(exported.len(), kept);
        let fields = seen.span(spans::HTTP_SERVER);
        assert_eq!(fields["http.route"], "/api/tests");
        assert_eq!(fields["http.response.status_code"], "200");
    }
}

#[test]
fn a_request_span_names_the_repo_and_the_caller_but_never_the_callers_name() {
    let caller = Caller::user(7, "a-username", AccessLevel::Read, Scope::All);
    let (seen, exported) = traced(Sampler::AlwaysOn, || {
        let span = spans::server(&Method::PATCH, None);
        span.in_scope(|| {
            spans::name_repo("acme/app", Some("backend"));
            spans::name_caller(&tracing::Span::current(), &caller);
        });
    });
    let fields = seen.span(spans::HTTP_SERVER);
    assert_eq!(fields["repo"], "acme/app");
    assert_eq!(fields["project"], "backend");
    assert_eq!(fields["caller.kind"], "user");
    assert_eq!(fields["caller.id"], "7");
    assert_eq!(fields["url.scheme"], "http");
    assert!(!fields.contains_key("http.route"));
    assert!(!format!("{fields:?}{exported:?}").contains("a-username"));
    assert_eq!(exported[0].name, "PATCH");
}

#[test]
fn an_outbound_span_keeps_the_host_and_template_and_never_the_path() {
    let url = Url::parse("https://git.example.com/acme/secret-repo?q=1").expect("a URL");
    let (seen, _) = traced(Sampler::AlwaysOn, || {
        let span = spans::outbound(
            &Method::GET,
            Peer::Tracker(TrackerKind::Forgejo),
            Some(&url),
            Some("/repos/{}/{}"),
        );
        spans::finish_outbound(&span, Some(503));
    });
    let fields = seen.span(spans::OUTBOUND);
    assert_eq!(fields["server.address"], "git.example.com");
    assert_eq!(fields["server.port"], "443");
    assert_eq!(fields["url.scheme"], "https");
    assert_eq!(fields["url.template"], "/repos/{}/{}");
    assert_eq!(fields["peer.kind"], "forgejo");
    assert_eq!(fields["error.type"], "503");
    assert!(!format!("{fields:?}").contains("secret-repo"));
}

#[test]
fn a_client_error_marks_only_the_client_side() {
    let (seen, _) = traced(Sampler::AlwaysOn, || {
        let server = spans::server(&Method::GET, Some("/api/tests"));
        spans::finish_server(&server, 404);
        drop(server);
        let url = Url::parse("https://git.example.com/api").expect("a URL");
        let client = spans::outbound(&Method::GET, Peer::Webhook, Some(&url), None);
        spans::finish_outbound(&client, Some(404));
        drop(client);
        let failed = spans::server(&Method::GET, Some("/api/tests"));
        spans::finish_server(&failed, 503);
        drop(failed);
    });
    let servers: Vec<_> = seen
        .spans
        .lock()
        .expect("the spans")
        .iter()
        .filter(|(name, _)| name == spans::HTTP_SERVER)
        .map(|(_, fields)| fields.clone())
        .collect();
    let not_found = servers
        .iter()
        .find(|fields| fields.get("http.response.status_code").map(String::as_str) == Some("404"))
        .expect("the 404 server span");
    assert!(!not_found.contains_key("error.type"), "{not_found:?}");
    assert!(!not_found.contains_key("otel.status_code"), "{not_found:?}");
    let unavailable = servers
        .iter()
        .find(|fields| fields.get("http.response.status_code").map(String::as_str) == Some("503"))
        .expect("the 503 server span");
    assert_eq!(unavailable["error.type"], "503");
    let fields = seen.span(spans::OUTBOUND);
    assert_eq!(fields["http.response.status_code"], "404");
    assert_eq!(fields["error.type"], "404");
    assert_eq!(fields["otel.status_code"], "ERROR");
    assert_eq!(fields["url.scheme"], "https");
}

#[test]
fn a_metadata_fetch_records_no_destination_and_a_transport_failure_its_type() {
    let url = Url::parse("https://client.example.com/metadata").expect("a URL");
    let (seen, _) = traced(Sampler::AlwaysOn, || {
        let span = spans::outbound(&Method::GET, Peer::OauthMetadata, Some(&url), Some("/x"));
        spans::finish_outbound(&span, None);
    });
    let fields = seen.span(spans::OUTBOUND);
    assert!(!fields.contains_key("server.address"), "{fields:?}");
    assert!(!fields.contains_key("url.template"), "{fields:?}");
    assert_eq!(fields["error.type"], "transport");
}

#[test]
fn a_successful_try_and_a_peer_with_no_url_record_no_error() {
    let (seen, _) = traced(Sampler::AlwaysOn, || {
        let span = spans::outbound(&Method::POST, Peer::Webhook, None, None);
        spans::finish_outbound(&span, Some(204));
    });
    let fields = seen.span(spans::OUTBOUND);
    assert!(!fields.contains_key("error.type"), "{fields:?}");
    assert!(!fields.contains_key("server.address"), "{fields:?}");
}

#[test]
fn every_peer_and_task_has_its_own_word() {
    let peers = [
        Peer::Tracker(TrackerKind::GitHub),
        Peer::Tracker(TrackerKind::GitLab),
        Peer::Tracker(TrackerKind::Forgejo),
        Peer::Tracker(TrackerKind::Plugin),
        Peer::Webhook,
        Peer::Oidc(OidcCall::Discovery),
        Peer::Oidc(OidcCall::Jwks),
        Peer::Oidc(OidcCall::Token),
        Peer::Oidc(OidcCall::UserInfo),
        Peer::OauthMetadata,
    ];
    let words: std::collections::BTreeSet<_> = peers.iter().map(|peer| peer.as_str()).collect();
    assert_eq!(words.len(), peers.len());
    let tasks = [
        BackgroundTask::Prune,
        BackgroundTask::IssueSync,
        BackgroundTask::Digest,
        BackgroundTask::Filing,
        BackgroundTask::Webhook,
    ];
    let words: std::collections::BTreeSet<_> = tasks.iter().map(|task| task.as_str()).collect();
    assert_eq!(words.len(), tasks.len());
}

/// The trace id and the linked trace ids of the exported span named `name`.
fn traces(exported: &[SpanData], name: &str) -> (String, Vec<String>) {
    let span = exported
        .iter()
        .find(|span| span.name == name)
        .expect("the span was exported");
    let links = span
        .links
        .links
        .iter()
        .map(|link| link.span_context.trace_id().to_string())
        .collect();
    (span.span_context.trace_id().to_string(), links)
}

#[test]
fn report_and_background_spans_start_their_own_trace_and_link_to_the_cause() {
    let (seen, exported) = traced(Sampler::AlwaysOn, || {
        let upload = spans::server(&Method::POST, Some("/api/ingest"));
        upload.in_scope(|| {
            let stored = spans::current_traceparent().expect("sampled");
            let link = spans::current_link().expect("sampled");
            drop(spans::report(
                3,
                "junit",
                Duration::from_secs(2),
                Some(&stored),
            ));
            drop(spans::background(BackgroundTask::Filing, &[link]));
        });
    });
    let (upload, _) = traces(&exported, "POST /api/ingest");
    for name in [spans::REPORT, "filing"] {
        let (own, links) = traces(&exported, name);
        assert_ne!(own, upload, "{name}");
        assert_eq!(links, std::slice::from_ref(&upload), "{name}");
    }
    let fields = seen.span(spans::REPORT);
    assert_eq!(fields["report.id"], "3");
    assert_eq!(fields["report.queue_wait_seconds"], "2.0");
}

#[test]
fn a_report_with_no_usable_upload_context_has_no_link() {
    for upload in [None, Some("not-a-traceparent")] {
        let (_, exported) = traced(Sampler::AlwaysOn, || {
            drop(spans::report(3, "junit", Duration::ZERO, upload));
        });
        assert!(traces(&exported, spans::REPORT).1.is_empty(), "{upload:?}");
    }
}

/// The request span of one call that sent `traceparent`, run for `caller`.
async fn request(caller: Option<&Caller>) -> SpanData {
    request_sending(
        caller,
        "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
    )
    .await
}

async fn request_sending(caller: Option<&Caller>, traceparent: &str) -> SpanData {
    let exported = Exported::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exported.clone())
        .build();
    let export = tracing_opentelemetry::layer().with_tracer(provider.tracer("test"));
    let _guard = tracing::subscriber::set_default(Registry::default().with(export));
    let trace = RequestTrace::new(spans::server(&Method::GET, None), Some(traceparent));
    trace.run(caller, async {}).await;
    drop(trace);
    let span = exported.0.lock().expect("the batch").first().cloned();
    span.expect("the request span")
}

#[tokio::test]
async fn only_a_known_caller_joins_the_clients_trace() {
    let caller = Caller::user(1, "u", AccessLevel::Read, Scope::All);
    let sent = "0af7651916cd43dd8448eb211c80319c";
    let joined = request(Some(&caller)).await;
    assert_eq!(joined.span_context.trace_id().to_string(), sent);
    assert!(joined.parent_span_is_remote);
    let fresh = request(None).await;
    assert_ne!(fresh.span_context.trace_id().to_string(), sent);
}

#[tokio::test]
async fn a_later_version_joins_and_a_value_too_long_to_be_one_is_not_read() {
    let caller = Caller::user(1, "u", AccessLevel::Read, Scope::All);
    let sent = "0af7651916cd43dd8448eb211c80319c";
    let later = format!("01-{sent}-b7ad6b7169203331-01-more");
    let joined = request_sending(Some(&caller), &later).await;
    assert_eq!(joined.span_context.trace_id().to_string(), sent);
    let long = format!("{later}{}", "x".repeat(100));
    let fresh = request_sending(Some(&caller), &long).await;
    assert_ne!(fresh.span_context.trace_id().to_string(), sent);
}

#[test]
fn a_dropped_item_is_an_event_on_the_export_target() {
    let seen = Seen::default();
    let subscriber = Registry::default().with(seen.clone());
    tracing::subscriber::with_default(subscriber, || {
        dropped(DroppedQueue::Filing);
        dropped(DroppedQueue::Webhook);
    });
    let events = seen.events.lock().expect("the events");
    let queues: Vec<_> = events
        .iter()
        .map(|(name, target, fields)| {
            assert_eq!(name, DROPPED_EVENT);
            assert_eq!(target, TARGET);
            fields["queue"].clone()
        })
        .collect();
    assert_eq!(queues, ["filing", "webhook"]);
}

/// Telemetry off is the default, so every call site runs with nothing listening.
#[test]
fn with_nothing_listening_no_span_or_link_is_made_and_every_call_is_harmless() {
    let url = Url::parse("https://git.example.com/").expect("a URL");
    let upload = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
    let outbound = spans::outbound(&Method::GET, Peer::Webhook, Some(&url), None);
    let report = spans::report(1, "junit", Duration::from_secs(1), Some(upload));
    let background = spans::background(BackgroundTask::Digest, &[]);
    for span in [&outbound, &report, &background] {
        assert!(span.is_disabled());
    }
    spans::finish_outbound(&outbound, None);
    background.in_scope(|| {
        assert!(spans::current_link().is_none());
        assert!(spans::current_traceparent().is_none());
    });
    dropped(DroppedQueue::Filing);
}

#[test]
fn a_destination_with_no_host_or_port_records_neither() {
    let url = Url::parse("unix:/run/collector.sock").expect("a URL");
    let (seen, _) = traced(Sampler::AlwaysOn, || {
        drop(spans::outbound(
            &Method::POST,
            Peer::Webhook,
            Some(&url),
            None,
        ));
    });
    let fields = seen.span(spans::OUTBOUND);
    assert!(!fields.contains_key("server.address"), "{fields:?}");
    assert!(!fields.contains_key("server.port"), "{fields:?}");
    assert!(!fields.contains_key("url.template"), "{fields:?}");
}

#[test]
fn an_unsampled_trace_gives_no_link_and_no_context_to_store() {
    let (_, exported) = traced(Sampler::AlwaysOff, || {
        spans::server(&Method::GET, None).in_scope(|| {
            assert!(spans::current_link().is_none());
            assert!(spans::current_traceparent().is_none());
        });
    });
    assert!(exported.is_empty(), "{exported:?}");
}

#[test]
fn a_caller_without_an_id_is_named_by_its_kind_alone() {
    let mut caller = Caller::user(1, "u", AccessLevel::Read, Scope::All);
    caller.id = None;
    let (seen, _) = traced(Sampler::AlwaysOn, || {
        let trace = RequestTrace::new(spans::server(&Method::GET, None), None);
        spans::name_caller(trace.span(), &caller);
    });
    let fields = seen.span(spans::HTTP_SERVER);
    assert!(fields.contains_key("caller.kind"), "{fields:?}");
    assert!(!fields.contains_key("caller.id"), "{fields:?}");
}
