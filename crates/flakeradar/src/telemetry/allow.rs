//! The one list of what may leave the process. It has no I/O.
//!
//! An attribute, a log field, a metric label or a log message that is not listed
//! here is left out of the export, including those a library adds. A new field or
//! event stays private until someone lists it. The lists name no URL path or
//! query, header, body, username, token name, client IP, Test name, branch,
//! search text, SQL, error text or secret.

// Rust guideline compliant 2026-07-21

use opentelemetry::trace::{SpanId, Status};
use opentelemetry_sdk::trace::{SpanData, SpanEvents};

/// Which signal an attribute is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// A span's attributes.
    Trace,
    /// A log record's fields.
    Log,
}

/// The keys both spans and log records may carry, in byte order.
const SHARED: &[&str] = &[
    "caller.id",
    "caller.kind",
    "ci_run.id",
    "error.type",
    "http.request.method",
    "http.response.status_code",
    "http.route",
    "job.id",
    "mcp.tool.name",
    "project",
    "repo",
    "repo_id",
    "report.id",
    "report_id",
    "task",
    "test.id",
];

/// The keys only spans carry, in byte order.
const TRACE_ONLY: &[&str] = &[
    "browser.dom_ms",
    "browser.fcp_ms",
    "browser.ttfb_ms",
    "db.operation",
    "db.operation.name",
    "db.system",
    "db.system.name",
    "network.protocol.version",
    "peer.kind",
    "report.kind",
    "report.outcome",
    "report.queue_wait_seconds",
    "server.address",
    "server.port",
    "tracker.kind",
    "url.scheme",
    "url.template",
];

/// The keys only log records carry, in byte order: the fields of this server's
/// own events that hold a count, an id or a fixed word.
const LOG_ONLY: &[&str] = &[
    "action",
    "affected",
    "attempt",
    "attempts",
    "checked",
    "closed",
    "code.column.number",
    "code.file.path",
    "code.line.number",
    "dropped",
    "endpoint",
    "entity",
    "entity_id",
    "events",
    "left",
    "linked",
    "millis",
    "notifications",
    "operation",
    "queue",
    "refused",
    "repair",
    "seconds",
    "setting",
    "skipped_repos",
    "slot",
    "status",
    "stopped",
    "streak",
    "target",
    "variables",
];

/// The events whose message is exported, in byte order. Each message is a
/// constant; `tests/source_hygiene.rs` refuses one that formats a value.
const MESSAGE_EVENTS: &[&str] = &[
    "audit.read_count.failed",
    "audit.record_denied.failed",
    "auth.audit_refusal.failed",
    "auth.password_gate.failed",
    "auth.resolve.failed",
    "auth.route.failed",
    "db.issue_link.linked",
    "db.issue_link.unlinked",
    "db.processing.notifications_dropped",
    "digest.build.failed",
    "digest.claim.failed",
    "digest.delivery.failed",
    "digest.sent",
    "http.metrics.failed",
    "http.password.failed",
    "http.readiness.failed",
    "http.route.failed",
    "http.work.failed",
    "mcp.audit_refusal.failed",
    "oauth.metadata.refused",
    "oauth.metadata.transport_failed",
    "oidc.provider.refresh_failed",
    "reads.test.source_forge_unreadable",
    "retention.prune.deferred",
    "server.drain_timed_out",
    "server.exited",
    "server.listening",
    "server.no_local_admin",
    "server.no_users",
    "server.non_loopback_without_https",
    "server.pool_close_failed",
    "server.refusals_drain_timed_out",
    "server.refusals_flush_timed_out",
    "server.signal_failed",
    "server.stopped",
    "server.trusted_proxies_missing",
    "server.untrusted_forwarded_peer",
    "settings.removed",
    "settings.telemetry_dashboard_off",
    "settings.telemetry_unsupported",
    "telemetry.gauges.read_failed",
    "telemetry.gauges.read_recovered",
    "totp.secrets_unreadable",
    "tracker.batch.finished",
    "tracker.credentials_unreadable",
    "tracker.filing.already_linked",
    "tracker.filing.create_failed",
    "tracker.filing.create_without_number",
    "tracker.filing.filed",
    "tracker.filing.job_candidates_unreadable",
    "tracker.filing.job_executions_unreadable",
    "tracker.filing.key_failed",
    "tracker.filing.last_closed_unreadable",
    "tracker.filing.link_check_unreadable",
    "tracker.filing.pending_creates_unreadable",
    "tracker.filing.rate_limited",
    "tracker.filing.reopen_already_linked",
    "tracker.filing.reopen_comment_failed",
    "tracker.filing.reopen_failed",
    "tracker.filing.reopen_gone",
    "tracker.filing.reopen_row_gone",
    "tracker.filing.reopen_tracker_gone",
    "tracker.filing.reopen_unreachable",
    "tracker.filing.reopened",
    "tracker.filing.repo_skipped",
    "tracker.filing.row_gone",
    "tracker.filing.source_forges_unreadable",
    "tracker.filing.stopped",
    "tracker.filing.store_failed",
    "tracker.filing.test_candidates_unreadable",
    "tracker.filing.test_executions_unreadable",
    "tracker.filing.tracker_gone",
    "tracker.filing.unreachable",
    "tracker.forgejo.label_missing",
    "tracker.notes.candidates_unreadable",
    "tracker.notes.close_failed",
    "tracker.notes.close_rate_limited",
    "tracker.notes.close_repo_skipped",
    "tracker.notes.closed",
    "tracker.notes.comment_failed",
    "tracker.notes.key_clear_failed",
    "tracker.notes.key_failed",
    "tracker.notes.no_longer_noteable",
    "tracker.notes.noted",
    "tracker.notes.rate_limited",
    "tracker.notes.repo_skipped",
    "tracker.notes.row_gone",
    "tracker.notes.stamp_failed",
    "tracker.notes.stopped",
    "tracker.queue.dropped",
    "tracker.registry_requeued",
    "tracker.registry_unreadable",
    "tracker.sync.budget_spent",
    "tracker.sync.check_unwritable",
    "tracker.sync.close_already_gone",
    "tracker.sync.close_failed",
    "tracker.sync.closed",
    "tracker.sync.destination_unreadable",
    "tracker.sync.issue_closed",
    "tracker.sync.issue_declined",
    "tracker.sync.issue_gone",
    "tracker.sync.issue_moved_unreadable",
    "tracker.sync.rate_limited",
    "tracker.sync.repo_skipped",
    "tracker.sync.rotation_unreadable",
    "tracker.sync.stopped",
    "tracker.sync.unusable_body",
    "tracker.write_key.clear_failed",
    "webhook.delivery.failed",
    "webhook.delivery.rejected",
    "webhook.delivery.sent",
    "webhook.delivery.unreachable",
    "webhook.queue.dropped",
    "webhook.task.stopped",
    "worker.leader_task.enqueue_failed",
    "worker.leader_task.stop_failed",
    "worker.leadership.lock_lost",
    "worker.processor.dead",
    "worker.processor.deferred",
    "worker.processor.elected",
    "worker.processor.failed",
    "worker.processor.panicked",
    "worker.prune.failed",
];

/// Whether `list`, which is in byte order, holds `key`.
fn listed(list: &[&str], key: &str) -> bool {
    list.binary_search(&key).is_ok()
}

/// Whether a span or log record of `signal` may carry `key`.
#[must_use]
pub fn attribute(signal: Signal, key: &str) -> bool {
    listed(SHARED, key)
        || match signal {
            Signal::Trace => listed(TRACE_ONLY, key),
            Signal::Log => listed(LOG_ONLY, key),
        }
}

/// The labels the data points of `instrument` may carry. An instrument that is
/// not listed has none.
#[must_use]
pub fn metric_labels(instrument: &str) -> &'static [&'static str] {
    match instrument {
        "http.server.request.duration" => &[
            "error.type",
            "http.request.method",
            "http.response.status_code",
            "http.route",
            "url.scheme",
        ],
        "http.server.active_requests" => &["http.request.method"],
        "db.client.operation.duration" => &["db.operation.name", "db.system.name", "error.type"],
        "http.client.request.duration" => &[
            "error.type",
            "http.request.method",
            "http.response.status_code",
            "peer.kind",
            "server.address",
            "server.port",
            "url.scheme",
        ],
        "flakeradar.report.processing.duration" => &["report.kind", "report.outcome"],
        "flakeradar.report.queue.wait" => &["report.kind"],
        "flakeradar.queue.dropped" => &["queue"],
        "flakeradar.reports" => &["status"],
        "flakeradar.tests" | "flakeradar.jobs" => &["tier"],
        "flakeradar.tracker_failing" => &["tracker"],
        _ => &[],
    }
}

/// Whether the data points of `instrument` may carry the label `key`.
#[must_use]
pub fn metric_label(instrument: &str, key: &str) -> bool {
    metric_labels(instrument).contains(&key)
}

/// Whether the message of the event `event_name` is exported.
#[must_use]
pub fn exports_message(event_name: &str) -> bool {
    listed(MESSAGE_EVENTS, event_name)
}

/// `span` with everything the list does not name removed, or `None` when the
/// whole span stays: a database statement with no parent.
///
/// Unlisted attributes of the span and of its links go, every span event goes,
/// and an error status keeps no description.
#[must_use]
pub fn filter_span(mut span: SpanData) -> Option<SpanData> {
    if span.name.starts_with("sea_orm.") && span.parent_span_id == SpanId::INVALID {
        return None;
    }
    span.attributes
        .retain(|pair| attribute(Signal::Trace, pair.key.as_str()));
    for link in &mut span.links.links {
        link.attributes
            .retain(|pair| attribute(Signal::Trace, pair.key.as_str()));
    }
    span.events = SpanEvents::default();
    if matches!(span.status, Status::Error { .. }) {
        span.status = Status::error("");
    }
    Some(span)
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::time::SystemTime;

    use opentelemetry::trace::{
        Event, Link, SpanContext, SpanId, SpanKind, Status, TraceFlags, TraceId, TraceState,
    };
    use opentelemetry::{InstrumentationScope, KeyValue};
    use opentelemetry_sdk::trace::{SpanData, SpanEvents, SpanLinks};

    use super::{
        LOG_ONLY, MESSAGE_EVENTS, SHARED, Signal, TRACE_ONLY, attribute, exports_message,
        filter_span, metric_label,
    };

    /// Keys that carry what the list exists to keep in.
    const PRIVATE: &[&str] = &[
        "authorization",
        "body",
        "branch",
        "client_ip",
        "db.query.text",
        "db.statement",
        "error",
        "exception.message",
        "exception.stacktrace",
        "label",
        "message",
        "name",
        "path",
        "peer",
        "q",
        "token",
        "url",
        "url.full",
        "url.path",
        "url.query",
        "username",
    ];

    fn context() -> SpanContext {
        SpanContext::new(
            TraceId::from(1_u128),
            SpanId::from(1_u64),
            TraceFlags::SAMPLED,
            false,
            TraceState::default(),
        )
    }

    /// A finished span that carries `secret` everywhere a library could put it.
    fn span(secret: &'static str, status: Status) -> SpanData {
        let mut events = SpanEvents::default();
        events
            .events
            .push(Event::new(secret, SystemTime::UNIX_EPOCH, Vec::new(), 0));
        let mut links = SpanLinks::default();
        links.links.push(Link::new(
            context(),
            vec![
                KeyValue::new("url.full", secret),
                KeyValue::new("report.id", 7),
            ],
            0,
        ));
        SpanData {
            span_context: context(),
            parent_span_id: SpanId::from(2_u64),
            parent_span_is_remote: false,
            span_kind: SpanKind::Internal,
            name: Cow::Borrowed("sea_orm.query_one"),
            start_time: SystemTime::UNIX_EPOCH,
            end_time: SystemTime::UNIX_EPOCH,
            attributes: vec![
                KeyValue::new("db.statement", secret),
                KeyValue::new("exception.message", secret),
                KeyValue::new("db.system", "postgresql"),
            ],
            dropped_attributes_count: 0,
            events,
            links,
            status,
            instrumentation_scope: InstrumentationScope::default(),
        }
    }

    #[test]
    fn a_filtered_span_keeps_listed_attributes_and_nothing_private() {
        let filtered =
            filter_span(span("s3cret", Status::error("s3cret"))).expect("it has a parent");
        let text = format!("{filtered:?}");
        assert!(!text.contains("s3cret"), "{text}");
        assert_eq!(
            filtered.attributes,
            [KeyValue::new("db.system", "postgresql")]
        );
        assert_eq!(
            filtered.links.links[0].attributes,
            [KeyValue::new("report.id", 7)]
        );
        assert_eq!(filtered.status, Status::error(""));
        let kept = filter_span(span("x", Status::Ok)).expect("it has a parent");
        assert_eq!(kept.status, Status::Ok);
    }

    #[test]
    fn a_database_statement_with_no_parent_is_not_exported() {
        let mut orphan = span("x", Status::Ok);
        orphan.parent_span_id = SpanId::INVALID;
        assert_eq!(filter_span(orphan.clone()), None);
        orphan.name = Cow::Borrowed("report.process");
        assert!(filter_span(orphan).is_some());
    }

    #[test]
    fn no_private_key_is_listed_for_any_signal_or_metric() {
        for key in PRIVATE {
            assert!(!attribute(Signal::Trace, key), "{key}");
            assert!(!attribute(Signal::Log, key), "{key}");
            assert!(!metric_label("http.server.request.duration", key), "{key}");
        }
    }

    #[test]
    fn repo_and_ids_reach_spans_and_logs_but_never_a_metric_label() {
        for key in ["repo", "project", "caller.id", "report.id", "test.id"] {
            assert!(attribute(Signal::Trace, key), "{key}");
            assert!(attribute(Signal::Log, key), "{key}");
            for instrument in [
                "http.server.request.duration",
                "db.client.operation.duration",
                "http.client.request.duration",
                "flakeradar.report.processing.duration",
                "flakeradar.reports",
            ] {
                assert!(!metric_label(instrument, key), "{instrument} {key}");
            }
        }
        assert!(attribute(Signal::Trace, "url.template"));
        assert!(!attribute(Signal::Log, "url.template"));
        assert!(attribute(Signal::Log, "entity_id"));
        assert!(!attribute(Signal::Trace, "entity_id"));
    }

    #[test]
    fn each_instrument_has_only_its_own_labels() {
        assert!(metric_label("flakeradar.tests", "tier"));
        assert!(metric_label("flakeradar.jobs", "tier"));
        assert!(metric_label("flakeradar.reports", "status"));
        assert!(metric_label("flakeradar.tracker_failing", "tracker"));
        assert!(metric_label("flakeradar.queue.dropped", "queue"));
        assert!(metric_label("flakeradar.report.queue.wait", "report.kind"));
        assert!(metric_label(
            "http.server.active_requests",
            "http.request.method"
        ));
        assert!(!metric_label("http.server.active_requests", "http.route"));
        assert!(!metric_label("an.unknown.instrument", "tier"));
    }

    #[test]
    fn every_list_is_in_byte_order_so_the_search_finds_each_entry() {
        for list in [SHARED, TRACE_ONLY, LOG_ONLY, MESSAGE_EVENTS] {
            assert!(list.is_sorted(), "{list:?}");
        }
        assert!(exports_message("server.listening"));
        assert!(!exports_message("a.new.event"));
    }
}
