//! The spans that are exported, and the fields each one carries.
//!
//! Every span here is on [`TARGET`], which stdout never prints. [`super::metrics`]
//! measures from these names and fields, so a call site only opens the span.
//!
//! A database operation is named with the attribute macro, here and in
//! `flakeradar-db`, with no argument captured and no `err`:
//!
//! ```ignore
//! #[tracing::instrument(target = "flakeradar_otel", name = "list tests", skip_all,
//!     fields(db.operation.name = "list tests"))]
//! ```

// Rust guideline compliant 2026-07-21

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::http::Method;
use flakeradar_core::auth::Caller;
use flakeradar_core::tracker::TrackerKind;
use opentelemetry::Context;
use opentelemetry::propagation::{Extractor, TextMapPropagator as _};
use opentelemetry::trace::{SpanContext, TraceContextExt as _};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use tracing::instrument::Instrumented;
use tracing::{Instrument as _, Span, field};
use tracing_opentelemetry::OpenTelemetrySpanExt as _;
use url::Url;

/// The target of every exported span: exported, never printed on stdout.
pub const TARGET: &str = "flakeradar_otel";

/// The span of one request.
pub const HTTP_SERVER: &str = "http.server";

/// The span of one outbound try.
pub const OUTBOUND: &str = "http.client";

/// The span of the processing of one Report.
pub const REPORT: &str = "report.process";

/// The span of one piece of background work.
pub const BACKGROUND: &str = "background";

/// The `traceparent` header's name.
const TRACEPARENT: &str = "traceparent";

/// Who an outbound call goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Peer {
    /// A Tracker of this kind.
    Tracker(TrackerKind),
    /// A webhook endpoint.
    Webhook,
    /// The identity provider.
    Oidc(OidcCall),
    /// An OAuth client metadata document.
    OauthMetadata,
}

impl Peer {
    /// The `peer.kind` attribute.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tracker(TrackerKind::GitHub) => "github",
            Self::Tracker(TrackerKind::GitLab) => "gitlab",
            Self::Tracker(TrackerKind::Forgejo) => "forgejo",
            Self::Tracker(TrackerKind::Plugin) => "plugin",
            Self::Webhook => "webhook",
            Self::Oidc(OidcCall::Discovery) => "oidc.discovery",
            Self::Oidc(OidcCall::Jwks) => "oidc.jwks",
            Self::Oidc(OidcCall::Token) => "oidc.token",
            Self::Oidc(OidcCall::UserInfo) => "oidc.userinfo",
            Self::OauthMetadata => "oauth.metadata",
        }
    }
}

/// Which request to the identity provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OidcCall {
    /// The discovery document.
    Discovery,
    /// The signing keys.
    Jwks,
    /// The token exchange.
    Token,
    /// The user information.
    UserInfo,
}

/// Which background work a span covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundTask {
    /// Retention.
    Prune,
    /// The check of linked issues.
    IssueSync,
    /// The weekly digest.
    Digest,
    /// Issue filing after processing.
    Filing,
    /// Webhook delivery after processing.
    Webhook,
}

impl BackgroundTask {
    /// The `task` attribute.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prune => "prune",
            Self::IssueSync => "issue_sync",
            Self::Digest => "digest",
            Self::Filing => "filing",
            Self::Webhook => "webhook",
        }
    }
}

/// A sampled span that a later trace can link to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceLink(SpanContext);

/// The methods a span names. Any other is a client's own text.
const METHODS: [Method; 9] = [
    Method::GET,
    Method::HEAD,
    Method::POST,
    Method::PUT,
    Method::DELETE,
    Method::CONNECT,
    Method::OPTIONS,
    Method::TRACE,
    Method::PATCH,
];

/// The span of one request. `route` is `None` for a path no route matched.
///
/// A method outside the standard ones is recorded as `_OTHER` and named `HTTP`,
/// so a client cannot put text of its own into an export.
///
/// The fields a handler fills later are declared here: the status, the MCP tool,
/// the Repo, the Project and the Caller.
#[must_use]
pub fn server(method: &Method, route: Option<&str>) -> Span {
    let (method, short) = if METHODS.contains(method) {
        (method.as_str(), method.as_str())
    } else {
        ("_OTHER", "HTTP")
    };
    let name = route.map_or_else(|| short.to_owned(), |route| format!("{short} {route}"));
    let span = tracing::info_span!(
        target: TARGET,
        HTTP_SERVER,
        otel.name = %name,
        otel.kind = "server",
        otel.status_code = field::Empty,
        http.request.method = method,
        http.route = field::Empty,
        // FlakeRadar listens on plain HTTP behind a TLS proxy and never trusts
        // a forwarded scheme header, so the direct request is always HTTP.
        url.scheme = "http",
        http.response.status_code = field::Empty,
        error.type = field::Empty,
        mcp.tool.name = field::Empty,
        repo = field::Empty,
        project = field::Empty,
        caller.kind = field::Empty,
        caller.id = field::Empty,
    );
    if let Some(route) = route {
        span.record("http.route", route);
    }
    span
}

/// The span of one outbound try.
///
/// Only the host and port of `url` are recorded, and nothing of it for an OAuth
/// metadata fetch. `template` is a fixed path pattern, never the path itself.
#[must_use]
pub fn outbound(method: &Method, peer: Peer, url: Option<&Url>, template: Option<&str>) -> Span {
    let span = tracing::info_span!(
        target: TARGET,
        OUTBOUND,
        otel.name = %method,
        otel.kind = "client",
        otel.status_code = field::Empty,
        http.request.method = %method,
        http.response.status_code = field::Empty,
        error.type = field::Empty,
        peer.kind = peer.as_str(),
        server.address = field::Empty,
        server.port = field::Empty,
        url.scheme = field::Empty,
        url.template = field::Empty,
    );
    if peer == Peer::OauthMetadata {
        return span;
    }
    if let Some(url) = url {
        span.record("url.scheme", url.scheme());
        if let Some(host) = url.host_str() {
            span.record("server.address", host);
        }
        if let Some(port) = url.port_or_known_default() {
            span.record("server.port", port);
        }
    }
    if let Some(template) = template {
        span.record("url.template", template);
    }
    span
}

/// Records the status a request was answered with. A server error marks the span.
pub fn finish_server(span: &Span, status: u16) {
    span.record("http.response.status_code", status);
    if status >= 500 {
        span.record("error.type", field::display(status));
        span.record("otel.status_code", "ERROR");
    }
}

/// Records how an outbound try ended. `None` is a transport failure.
pub fn finish_outbound(span: &Span, status: Option<u16>) {
    if let Some(status) = status {
        span.record("http.response.status_code", status);
        if status >= 400 {
            span.record("error.type", field::display(status));
            span.record("otel.status_code", "ERROR");
        }
    } else {
        fail_outbound(span, None, "transport");
    }
}

/// Records a client-side failure on an outbound span, with any status received.
pub fn fail_outbound(span: &Span, status: Option<u16>, error_type: &'static str) {
    if let Some(status) = status {
        span.record("http.response.status_code", status);
    }
    span.record("error.type", error_type);
    span.record("otel.status_code", "ERROR");
}

/// Finishes one outbound span, and records a transport failure if dropped first.
///
/// Dropping the request future, on a timeout or a stop, leaves the span without
/// an answer; the guard gives it `error.type = transport`.
#[derive(Debug)]
pub struct OutboundGuard {
    span: Span,
    finished: AtomicBool,
}

impl OutboundGuard {
    /// Guards `span` until it is finished.
    #[must_use]
    pub fn new(span: &Span) -> Self {
        Self {
            span: span.clone(),
            finished: AtomicBool::new(false),
        }
    }

    /// Records a completed answer or a transport failure.
    pub fn finish(&self, status: Option<u16>) {
        self.finished.store(true, Ordering::Release);
        finish_outbound(&self.span, status);
    }

    /// Records a client-side failure, with any status received.
    pub fn fail(&self, status: Option<u16>, error_type: &'static str) {
        self.finished.store(true, Ordering::Release);
        fail_outbound(&self.span, status, error_type);
    }
}

impl Drop for OutboundGuard {
    fn drop(&mut self) {
        if !self.finished.load(Ordering::Acquire) {
            finish_outbound(&self.span, None);
        }
    }
}

/// The span of the processing of Report `id`, a new trace linked to its upload.
///
/// `upload` is the `traceparent` stored with the Report. A handler records
/// `report.outcome` when the work ends.
#[must_use]
pub fn report(id: i32, kind: &str, queue_wait: Duration, upload: Option<&str>) -> Span {
    let span = tracing::info_span!(
        target: TARGET,
        parent: None,
        REPORT,
        report.id = id,
        report.kind = kind,
        report.queue_wait_seconds = queue_wait.as_secs_f64(),
        report.outcome = field::Empty,
        repo = field::Empty,
        project = field::Empty,
    );
    if let Some(link) = upload.and_then(link_of) {
        span.add_link(link.0);
    }
    span
}

/// The span of one piece of background work, linked to what caused it.
#[must_use]
pub fn background(task: BackgroundTask, linked: &[TraceLink]) -> Span {
    let span = tracing::info_span!(
        target: TARGET,
        parent: None,
        BACKGROUND,
        otel.name = task.as_str(),
        task = task.as_str(),
        repo = field::Empty,
        project = field::Empty,
        error.type = field::Empty,
    );
    for link in linked {
        span.add_link(link.0.clone());
    }
    span
}

/// Names `repo` and `project` on `span`. Call it only after the access check.
pub fn name_span(span: &Span, repo: &str, project: Option<&str>) {
    span.record("repo", repo);
    if let Some(project) = project {
        span.record("project", project);
    }
}

/// Names the Repo on the current span. Call it only after the access check.
///
/// The current span must be the request's, not a database operation's.
pub fn name_repo(repo: &str, project: Option<&str>) {
    name_span(&Span::current(), repo, project);
}

/// Names the Caller's kind and id on `span`, never its name.
pub fn name_caller(span: &Span, caller: &Caller) {
    span.record("caller.kind", caller.kind.as_str());
    if let Some(id) = caller.id {
        span.record("caller.id", id);
    }
}

/// The current span as a link target, when its trace is sampled.
#[must_use]
pub fn current_link() -> Option<TraceLink> {
    sampled(&Span::current().context()).map(TraceLink)
}

/// The current span as a `traceparent` value, when its trace is sampled.
#[must_use]
pub fn current_traceparent() -> Option<String> {
    traceparent_of(&Span::current())
}

/// `span` as a `traceparent` value, when its trace is sampled.
///
/// The span need not be entered: the export layer attaches the trace context
/// when it creates the span.
#[must_use]
pub fn traceparent_of(span: &Span) -> Option<String> {
    let context = sampled(&span.context())?;
    Some(format!(
        "00-{}-{}-01",
        context.trace_id(),
        context.span_id()
    ))
}

/// The link `traceparent` names, when it is a valid `traceparent` value.
#[must_use]
pub fn link(traceparent: &str) -> Option<TraceLink> {
    link_of(traceparent)
}

/// The span context of `context`, when it is valid and sampled.
fn sampled(context: &Context) -> Option<SpanContext> {
    let span = context.span().span_context().clone();
    (span.is_valid() && span.is_sampled()).then_some(span)
}

/// The lengths a `traceparent` can have: 55 bytes in version 00, and a little
/// more for a later version, which may append fields.
const TRACEPARENT_LENGTH: std::ops::RangeInclusive<usize> = 55..=64;

/// One `traceparent` value as the carrier the propagator reads.
struct Traceparent<'a>(&'a str);

impl Extractor for Traceparent<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        (key == TRACEPARENT).then_some(self.0)
    }

    fn keys(&self) -> Vec<&str> {
        vec![TRACEPARENT]
    }
}

/// The link a stored or received `traceparent` value names, when it is valid.
fn link_of(traceparent: &str) -> Option<TraceLink> {
    let context = TraceContextPropagator::new()
        .extract_with_context(&Context::new(), &Traceparent(traceparent));
    let span = context.span().span_context().clone();
    span.is_valid().then_some(TraceLink(span))
}

/// A request's span before the Caller is known.
///
/// The span is created outside authentication and not entered, so it can still
/// join the client's trace once the Caller is known.
#[derive(Debug, Clone)]
pub struct RequestTrace {
    span: Span,
    parent: Option<TraceLink>,
}

impl RequestTrace {
    /// Holds `span` and what the request's `traceparent` names.
    ///
    /// The header is untrusted and kept for the whole request, so only the
    /// parsed context is held, and a value of an impossible length is not read.
    #[must_use]
    pub fn new(span: Span, traceparent: Option<&str>) -> Self {
        let parent = traceparent
            .filter(|value| TRACEPARENT_LENGTH.contains(&value.len()))
            .and_then(link_of);
        Self { span, parent }
    }

    /// The request's span.
    #[must_use]
    pub fn span(&self) -> &Span {
        &self.span
    }

    /// Runs `next` in the span. A known `caller` joins the client's trace; an
    /// unknown one starts a new trace and the header is ignored.
    pub fn run<F: Future>(&self, caller: Option<&Caller>, next: F) -> Instrumented<F> {
        if let Some(caller) = caller {
            name_caller(&self.span, caller);
            if let Some(TraceLink(parent)) = self.parent.clone() {
                // It fails only when no exporter layer holds the span, and then
                // there is no trace to join.
                let _ = self
                    .span
                    .set_parent(Context::new().with_remote_span_context(parent));
            }
        }
        next.instrument(self.span.clone())
    }
}

#[cfg(test)]
mod tests {
    use opentelemetry::propagation::Extractor as _;

    use super::Traceparent;

    #[test]
    fn the_carrier_holds_the_one_header_it_was_given() {
        let carrier = Traceparent("value");
        assert_eq!(carrier.keys(), ["traceparent"]);
        assert_eq!(carrier.get("traceparent"), Some("value"));
        assert_eq!(carrier.get("tracestate"), None);
    }
}
