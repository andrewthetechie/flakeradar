//! The background and outbound traces of a running task.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a double or a tracker does not behave"
)]

use std::sync::Arc;
use std::time::Duration;

use chrono::DateTime;
use flakeradar::digest::DigestWorker;
use flakeradar::oauth::metadata::{HttpTransport, Transport as _};
use flakeradar::oidc::{CallbackInput, ExpectedLogin, OidcClient};
use flakeradar::settings::Secret;
use flakeradar::tracker_worker::TrackerWorker;
use flakeradar::trackers::Tracker as _;
use flakeradar::trackers::forgejo::ForgejoTracker;
use flakeradar::trackers::github::GithubTracker;
use flakeradar::trackers::gitlab::GitLabTracker;
use flakeradar::trackers::http::Http;
use flakeradar::trackers::plugin::PluginTracker;
use flakeradar::webhooks::WebhookWorker;
use flakeradar::worker::LeaderTask;
use flakeradar_core::digest::DigestSchedule;
use flakeradar_core::model::{EntityKind, ReportStatus, Tier};
use flakeradar_core::notify::{TierChange, WebhookFormat};
use flakeradar_core::tracker::TrackerKind;
use flakeradar_core::types::Score;
use flakeradar_db::processing::ProcessOutcome;
use flakeradar_db::reads::ReadSettings;
use flakeradar_db::trackers::TrackerRow;
use flakeradar_test_support::{
    Collector, FixedClock, MOCK_CLIENT_ID, MOCK_CLIENT_SECRET, MockProvider, ReceivedSpan,
    ScriptedMonotonic, TEST_KEY, TestDb, flushed, make_project, make_test_case, make_tracker,
    settings, stamp, stamp_link, telemetry, until_finished, wait_until,
};
use url::Url;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "secret-token-marker-123";
const SYNC_TOKEN: &str = "m4rk-sync-token";
const FILING_TOKEN: &str = "m4rk-filing-token";

/// Runs `work` under the production telemetry stack and answers its spans.
async fn spans_of<T>(work: impl Future<Output = T>) -> (Vec<ReceivedSpan>, T) {
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let value = work.await;
    flushed(&test);
    let spans = collector.spans();
    test.into_telemetry()
        .shutdown(Duration::from_millis(100))
        .await;
    (spans, value)
}

fn row(kind: TrackerKind, address: &str) -> TrackerRow {
    TrackerRow {
        id: 1,
        name: "Tracker".to_owned(),
        kind,
        address: address.trim_end_matches('/').to_owned(),
        issue_label: "flakeradar".to_owned(),
        declined_label: "wontfix".to_owned(),
        default_destination: None,
        enabled: true,
        is_default: true,
        last_success_at: None,
        last_error_at: None,
        last_error: None,
    }
}

/// One outbound span of `spans` whose peer is `kind`.
fn outbound<'a>(spans: &'a [ReceivedSpan], kind: &str) -> &'a ReceivedSpan {
    spans
        .iter()
        .find(|span| {
            attribute(span, "peer.kind") == Some(kind)
                && attribute(span, "http.request.method").is_some()
        })
        .expect("the outbound span was exported")
}

/// Reads a text attribute from a span the fake collector received.
fn attribute<'a>(span: &'a ReceivedSpan, key: &str) -> Option<&'a str> {
    span.attributes.get(key).map(String::as_str)
}

/// Reads a text attribute from a span the fake collector received.
fn received<'a>(span: &'a ReceivedSpan, key: &str) -> Option<&'a str> {
    attribute(span, key)
}

fn assert_no_traceparent(requests: &[wiremock::Request]) {
    for request in requests {
        assert!(
            request.headers.get("traceparent").is_none(),
            "FlakeRadar never sends traceparent outbound"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
#[expect(
    clippy::too_many_lines,
    reason = "four Tracker kinds in one server with one shared assertion"
)]
async fn every_tracker_kind_records_method_status_host_and_a_fixed_template() {
    let github_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"login": "octocat", "id": 1})),
        )
        .mount(&github_server)
        .await;
    let github = GithubTracker::new(
        row(TrackerKind::GitHub, &github_server.uri()),
        Secret::new(TOKEN),
        Http::new().expect("http"),
    )
    .expect("GitHub builds");

    let gitlab_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"username": "root", "id": 1})),
        )
        .mount(&gitlab_server)
        .await;
    let gitlab = GitLabTracker::new(
        row(TrackerKind::GitLab, &gitlab_server.uri()),
        Secret::new(TOKEN),
        Http::new().expect("http"),
    )
    .expect("GitLab builds");

    let forgejo_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/issues/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&forgejo_server)
        .await;
    let forgejo = ForgejoTracker::new(
        row(TrackerKind::Forgejo, &forgejo_server.uri()),
        Secret::new(TOKEN),
        Http::new().expect("http"),
    )
    .expect("Forgejo builds");

    let plugin_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/describe"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "name": "Bridge",
            "contract_version": "1.0",
            "max_state_batch": 10,
            "max_body_chars": 100,
        })))
        .mount(&plugin_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/describe"))
        .and(header(
            "authorization",
            "Bearer flakeradar-check-invalid-token",
        ))
        .respond_with(
            ResponseTemplate::new(401).set_body_raw(
                serde_json::json!({
                    "type": "about:blank",
                    "title": "Unauthorized",
                    "status": 401,
                })
                .to_string(),
                "application/problem+json",
            ),
        )
        .mount(&plugin_server)
        .await;
    let plugin = PluginTracker::new(
        row(TrackerKind::Plugin, &plugin_server.uri()),
        Secret::new(TOKEN),
        Http::new().expect("http"),
    );

    let cases: [(&str, &str, &dyn flakeradar::trackers::Tracker, &MockServer); 4] = [
        ("github", "/user", &github, &github_server),
        ("gitlab", "/api/v4/user", &gitlab, &gitlab_server),
        (
            "forgejo",
            "/api/v1/repos/issues/search",
            &forgejo,
            &forgejo_server,
        ),
        ("plugin", "/v1/describe", &plugin, &plugin_server),
    ];
    for (kind, template, tracker, server) in cases {
        let (spans, answer) = spans_of(tracker.check_connection()).await;
        answer.expect("the connection check answers");
        let span = outbound(&spans, kind);
        assert_eq!(attribute(span, "http.request.method"), Some("GET"));
        assert_eq!(attribute(span, "http.response.status_code"), Some("200"));
        assert_eq!(attribute(span, "server.address"), Some("127.0.0.1"));
        assert_eq!(attribute(span, "url.template"), Some(template));
        let text = format!("{spans:?}");
        assert!(
            !text.contains(TOKEN),
            "the credential left the process: {text}"
        );
        assert!(
            !text.contains("acme"),
            "no Repo or path value is in the span: {text}"
        );
        let requests = server.received_requests().await.expect("a record");
        assert_no_traceparent(&requests);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn oidc_calls_record_their_peer_kind_and_host_but_no_path() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.username_in_id_token = false;
    });
    let pairs = [
        ("FLAKERADAR_PUBLIC_URL", "http://localhost:8000"),
        ("FLAKERADAR_OIDC_ISSUER", provider.issuer()),
        ("FLAKERADAR_OIDC_CLIENT_ID", MOCK_CLIENT_ID),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", MOCK_CLIENT_SECRET),
    ];
    let settings = settings(&pairs);
    let client = OidcClient::new(
        settings.oidc.clone().expect("the provider is configured"),
        &settings.public_url,
    )
    .expect("the provider client builds");
    let now = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
    let (spans, identity) = Box::pin(spans_of(async {
        let start = client.start().await.expect("the login starts");
        let code = provider.authorize(&start.authorize_url);
        client
            .finish(
                CallbackInput {
                    code: &code,
                    issuer: None,
                },
                ExpectedLogin {
                    nonce: &start.nonce,
                    pkce_verifier: &start.pkce_verifier,
                },
                now,
            )
            .await
            .expect("the login finishes")
    }))
    .await;
    assert_eq!(identity.subject, "subject-1");
    let host = Url::parse(provider.base())
        .expect("the provider URL")
        .host_str()
        .map(str::to_owned);
    for (kind, method) in [
        ("oidc.discovery", "GET"),
        ("oidc.jwks", "GET"),
        ("oidc.token", "POST"),
        ("oidc.userinfo", "GET"),
    ] {
        let span = outbound(&spans, kind);
        assert_eq!(
            attribute(span, "http.request.method"),
            Some(method),
            "{kind}"
        );
        assert_eq!(attribute(span, "server.address"), host.as_deref(), "{kind}");
        assert_eq!(attribute(span, "url.template"), None, "{kind}");
        assert!(
            !span.attributes.contains_key("url.path"),
            "{kind} carries no path"
        );
    }
    assert!(
        !provider.saw_traceparent(),
        "FlakeRadar never sends traceparent to the identity provider"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_metadata_fetch_records_no_destination_and_no_path() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&stub)
        .await;
    let address = *stub.address();
    let url = Url::parse(&format!(
        "http://pinned.invalid:{}/client/document.json?secret=1",
        address.port()
    ))
    .expect("a URL");
    let (spans, answer) = spans_of(async { HttpTransport.get(&url, address).await }).await;
    assert_eq!(answer.expect("the document answers").status, 200);
    let span = outbound(&spans, "oauth.metadata");
    assert_eq!(attribute(span, "http.request.method"), Some("GET"));
    assert_eq!(attribute(span, "http.response.status_code"), Some("200"));
    assert_eq!(attribute(span, "server.address"), None);
    assert_eq!(attribute(span, "url.template"), None);
    let requests = stub.received_requests().await.expect("a record");
    assert_no_traceparent(&requests);
}

fn change() -> TierChange {
    TierChange {
        kind: EntityKind::Test,
        id: 1,
        repo: "acme/app".to_owned(),
        project: Some("backend".to_owned()),
        name: "test_total".to_owned(),
        flakiness_score: Score::new(0.42).expect("a score"),
        tier: Tier::Flaky,
        proven_flake_count: 2,
        classname: None,
        pipeline: None,
        failure_category: None,
        broken: false,
    }
}

fn outcome(trace: Option<&str>) -> ProcessOutcome {
    ProcessOutcome {
        report_id: 1,
        status: ReportStatus::Processed,
        run_id: Some(1),
        counts: None,
        touched_test_ids: Vec::new(),
        error: None,
        touched_job_ids: Vec::new(),
        tier_changes: vec![change()],
        retry_count: 0,
        trace: trace.map(str::to_owned),
        repo: None,
        project: None,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_webhook_delivery_links_to_the_processing_trace() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let worker = Arc::new(
        WebhookWorker::new(
            vec![format!("{}/hook/secret-path", server.uri())],
            WebhookFormat::Json,
            "",
        )
        .expect("the client builds"),
    );
    let link = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
    let (spans, ()) = spans_of(async {
        LeaderTask::start(worker.as_ref()).await;
        LeaderTask::enqueue(worker.as_ref(), &outcome(Some(link))).expect("enqueue");
        until_finished(worker.queue(), 1).await;
        LeaderTask::stop(worker.as_ref()).await.expect("stops");
    })
    .await;
    let background = spans
        .iter()
        .find(|span| span.name == "webhook")
        .expect("the delivery span was exported");
    assert_eq!(
        background.links.first().map(|link| link.0.as_str()),
        Some("0af7651916cd43dd8448eb211c80319c")
    );
    assert_eq!(received(background, "repo"), Some("acme/app"));
    assert_eq!(received(background, "project"), Some("backend"));
    let outbound = outbound(&spans, "webhook");
    assert_eq!(attribute(outbound, "server.address"), Some("127.0.0.1"));
    assert_eq!(attribute(outbound, "url.template"), None);
    assert_eq!(outbound.trace_id, background.trace_id);
    let text = format!("{spans:?}");
    assert!(!text.contains("secret-path"), "the hook path left: {text}");
    let requests = server.received_requests().await.expect("a record");
    assert_no_traceparent(&requests);
}

#[tokio::test(flavor = "current_thread")]
async fn a_prune_run_opens_one_background_trace() {
    use flakeradar::worker::{LockSession, ReportProcessor, ReportWorker, WorkerSettings};
    use flakeradar_db::processing::ProcessingSettings;
    use flakeradar_test_support::{CountingLock, CountingPruner, ScriptedProcessor};

    let db = TestDb::new().await.expect("a test database");
    let pruner = Arc::new(CountingPruner::new(true));
    let processor: Arc<dyn ReportProcessor> = Arc::new(ScriptedProcessor::empty());
    let lock: Arc<dyn LockSession> = Arc::new(CountingLock::new(&db));
    let worker = Arc::new(
        ReportWorker::new(
            db.connection().clone(),
            lock,
            ProcessingSettings::default(),
            WorkerSettings {
                poll: Duration::from_millis(1),
                standby: Duration::from_millis(1),
                prune_interval: Duration::from_secs(3600),
                max_backoff: Duration::from_secs(30),
            },
        )
        .with_processor(processor)
        .with_pruner(Arc::clone(&pruner) as Arc<dyn flakeradar::worker::Pruner>),
    );
    let (spans, ()) = spans_of(async {
        Arc::clone(&worker).start().await;
        wait_until("the first prune ran", || async { pruner.runs() >= 1 }).await;
        worker.stop().await;
    })
    .await;
    let prune_spans: Vec<_> = spans.iter().filter(|span| span.name == "prune").collect();
    assert_eq!(prune_spans.len(), 1, "one prune is one trace");
    assert_eq!(attribute(prune_spans[0], "task"), Some("prune"));
    assert_eq!(attribute(prune_spans[0], "error.type"), Some("database"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_truncated_metadata_body_records_a_transport_failure() {
    use flakeradar::oauth::metadata::MetadataError;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port");
    let address = listener.local_addr().expect("the address");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("a connection");
        let _ = stream.read(&mut [0; 1024]).await;
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\nab")
            .await;
        let _ = stream.shutdown().await;
    });
    let url = Url::parse(&format!(
        "http://pinned.invalid:{}/document",
        address.port()
    ))
    .expect("a URL");
    let collector = Collector::start();
    let test = telemetry(&collector, &[("RUST_LOG", "debug")]);
    let answer = HttpTransport.get(&url, address).await;
    flushed(&test);
    let spans = collector.spans();
    let logs = collector.logs();
    test.into_telemetry()
        .shutdown(Duration::from_millis(100))
        .await;
    server.await.expect("the server ends");
    assert!(
        matches!(answer, Err(MetadataError::Unreachable)),
        "{answer:?}"
    );
    let span = outbound(&spans, "oauth.metadata");
    assert_eq!(attribute(span, "error.type"), Some("transport"));
    let log = logs
        .iter()
        .find(|log| log.event_name == "oauth.metadata.transport_failed")
        .expect("the transport failure is exported as a log event");
    assert_eq!(log.severity, "DEBUG");
    assert_eq!(log.body, "fetching a client metadata document failed");
    assert!(log.attributes.is_empty(), "{:?}", log.attributes);
    assert!(!format!("{log:?}").contains("pinned.invalid"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_digest_run_opens_one_background_trace() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().repo("acme/app").create(&db).await;
    let since = DateTime::parse_from_rfc3339("2026-11-08T09:00:00+00:00").expect("an instant");
    make_test_case(&project)
        .name("test_login")
        .flaky_since(Some(since))
        .create(&db)
        .await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let reads = ReadSettings {
        clock: Arc::new(FixedClock::new(
            DateTime::parse_from_rfc3339("2026-11-09T09:30:00+00:00").expect("an instant"),
        )),
        ..ReadSettings::default()
    };
    let schedule: DigestSchedule = "mon@09".parse().expect("a schedule");
    let worker = DigestWorker::new(
        db.connection().clone(),
        schedule,
        WebhookFormat::Json,
        vec![format!("{}/hook", server.uri())],
        reads,
    )
    .expect("the client builds");
    let (spans, ()) = spans_of(async {
        LeaderTask::start(&worker).await;
        wait_until("the first check ran", || async { worker.checks() >= 1 }).await;
        LeaderTask::stop(&worker).await.expect("the task stops");
    })
    .await;
    let digests: Vec<_> = spans.iter().filter(|span| span.name == "digest").collect();
    assert_eq!(digests.len(), 1, "one digest is one trace");
    assert_eq!(attribute(digests[0], "task"), Some("digest"));
    assert_eq!(attribute(digests[0], "error.type"), Some("500"));
}

#[tokio::test(flavor = "current_thread")]
async fn an_issue_sync_pass_opens_one_background_trace() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    make_tracker()
        .address(&server.uri())
        .credential(SYNC_TOKEN)
        .create(&db)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues/12"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"state": "open"})),
        )
        .mount(&server)
        .await;
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("m4rk-sync-test")
        .flakiness_score(0.5)
        .confirmed_flake_count(1)
        .create(&db)
        .await;
    stamp_link(&db, EntityKind::Test, test.id, stamp().number(12)).await;

    let collector = Collector::start();
    let telemetry = telemetry(
        &collector,
        &[
            ("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY),
            ("FLAKERADAR_SYNC_BUDGET_SECONDS", "0.001"),
        ],
    );
    // The scripted clock makes the first pass finish immediately and the second
    // pass start without waiting out an interval; the reading after it sleeps
    // until cancellation.
    let monotonic = Arc::new(ScriptedMonotonic::new([0.0, 0.0, 2.0, 2.0, 2.0]));
    let worker = TrackerWorker::new(
        db.connection().clone(),
        Arc::new(telemetry.settings().clone()),
        Http::new().expect("the HTTP client builds"),
        Duration::from_secs(1),
    )
    .with_monotonic(monotonic);
    LeaderTask::start(&worker).await;
    wait_until("two sync passes ran", || async {
        server
            .received_requests()
            .await
            .map_or(0, |requests| requests.len())
            >= 2
    })
    .await;
    LeaderTask::stop(&worker).await.expect("the task stops");
    flushed(&telemetry);

    let spans = collector.spans();
    let syncs: Vec<&ReceivedSpan> = spans
        .iter()
        .filter(|span| span.name == "issue_sync")
        .collect();
    assert_eq!(syncs.len(), 2, "one trace per sync pass");
    assert_ne!(syncs[0].trace_id, syncs[1].trace_id);
    for pass in &syncs {
        assert_eq!(received(pass, "task"), Some("issue_sync"));
        assert!(
            spans.iter().any(|span| {
                span.trace_id == pass.trace_id
                    && received(span, "peer.kind") == Some("github")
                    && received(span, "http.request.method") == Some("GET")
            }),
            "the pass's GitHub request is in its trace"
        );
    }
    assert!(!collector.contains(SYNC_TOKEN), "the Tracker token left");
    assert!(!collector.contains("m4rk-sync-test"), "the Test name left");
}

#[tokio::test(flavor = "current_thread")]
async fn a_filing_trace_links_to_processing_and_hides_private_values() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    make_tracker()
        .address(&server.uri())
        .credential(FILING_TOKEN)
        .create(&db)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({"number": 7})))
        .mount(&server)
        .await;
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("m4rk-filing-test")
        .flakiness_score(0.5)
        .confirmed_flake_count(2)
        .create(&db)
        .await;

    let collector = Collector::start();
    let telemetry = telemetry(
        &collector,
        &[
            ("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY),
            ("FLAKERADAR_ISSUE_MIN_SCORE", "0.3"),
        ],
    );
    let worker = TrackerWorker::new(
        db.connection().clone(),
        Arc::new(telemetry.settings().clone()),
        Http::new().expect("the HTTP client builds"),
        Duration::from_secs(3600),
    );
    let upload_trace = "0af7651916cd43dd8448eb211c80319c";
    let outcome = ProcessOutcome {
        report_id: 1,
        status: ReportStatus::Processed,
        run_id: Some(1),
        counts: None,
        touched_test_ids: vec![test.id],
        error: None,
        touched_job_ids: Vec::new(),
        tier_changes: Vec::new(),
        retry_count: 0,
        trace: Some(format!("00-{upload_trace}-b7ad6b7169203331-01")),
        repo: Some("acme/app".to_owned()),
        project: Some("backend".to_owned()),
    };
    LeaderTask::start(&worker).await;
    LeaderTask::enqueue(&worker, &outcome).expect("the outcome is queued");
    until_finished(worker.queue(), 1).await;
    LeaderTask::stop(&worker).await.expect("the task stops");
    flushed(&telemetry);

    let spans = collector.spans();
    let filing = spans
        .iter()
        .find(|span| span.name == "filing")
        .expect("the filing trace was exported");
    assert_eq!(received(filing, "task"), Some("filing"));
    assert_eq!(received(filing, "repo"), Some("acme/app"));
    assert_eq!(received(filing, "project"), Some("backend"));
    assert_eq!(
        filing.links.first().map(|link| link.0.as_str()),
        Some(upload_trace),
        "the filing links to the processing trace"
    );
    let outbound = spans
        .iter()
        .find(|span| {
            span.trace_id == filing.trace_id
                && received(span, "peer.kind") == Some("github")
                && received(span, "http.request.method") == Some("POST")
        })
        .expect("the filing POST is in the filing trace");
    assert_eq!(
        received(outbound, "url.template"),
        Some("/repos/{owner}/{repo}/issues")
    );
    assert!(!collector.contains(FILING_TOKEN), "the Tracker token left");
    assert!(
        !collector.contains("m4rk-filing-test"),
        "the Test name left"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn no_tracker_ready_opens_no_filing_trace() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("m4rk-no-tracker")
        .flakiness_score(0.5)
        .confirmed_flake_count(1)
        .create(&db)
        .await;
    let collector = Collector::start();
    let telemetry = telemetry(
        &collector,
        &[
            ("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY),
            ("FLAKERADAR_ISSUE_MIN_SCORE", "0.3"),
        ],
    );
    let worker = TrackerWorker::new(
        db.connection().clone(),
        Arc::new(telemetry.settings().clone()),
        Http::new().expect("the HTTP client builds"),
        Duration::from_secs(3600),
    );
    let outcome = ProcessOutcome {
        report_id: 1,
        status: ReportStatus::Processed,
        run_id: Some(1),
        counts: None,
        touched_test_ids: vec![test.id],
        error: None,
        touched_job_ids: Vec::new(),
        tier_changes: Vec::new(),
        retry_count: 0,
        trace: None,
        repo: Some("acme/app".to_owned()),
        project: Some("default".to_owned()),
    };
    LeaderTask::start(&worker).await;
    LeaderTask::enqueue(&worker, &outcome).expect("the outcome is queued");
    until_finished(worker.queue(), 1).await;
    LeaderTask::stop(&worker).await.expect("the task stops");
    flushed(&telemetry);
    assert!(
        !collector.spans().iter().any(|span| span.name == "filing"),
        "a processed Report without a ready Tracker opens no filing trace"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_webhook_retry_records_one_span_per_attempt_and_the_error_code() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook/m4rk-hook-secret"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/hook/m4rk-hook-secret"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let worker = Arc::new(
        WebhookWorker::with_retry_delays(
            vec![format!("{}/hook/m4rk-hook-secret", server.uri())],
            WebhookFormat::Json,
            "",
            [0.0, 0.0],
        )
        .expect("the client builds"),
    );
    let link = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let (spans, ()) = spans_of(async {
        LeaderTask::start(worker.as_ref()).await;
        LeaderTask::enqueue(worker.as_ref(), &outcome(Some(link))).expect("enqueue");
        until_finished(worker.queue(), 1).await;
        LeaderTask::stop(worker.as_ref()).await.expect("stops");
    })
    .await;
    let background = spans
        .iter()
        .find(|span| span.name == "webhook")
        .expect("the delivery span was exported");
    assert_eq!(attribute(background, "task"), Some("webhook"));
    let attempts: Vec<&ReceivedSpan> = spans
        .iter()
        .filter(|span| {
            attribute(span, "peer.kind") == Some("webhook")
                && attribute(span, "http.request.method") == Some("POST")
        })
        .collect();
    assert_eq!(attempts.len(), 2, "one span per attempt");
    let failed = attempts
        .iter()
        .find(|span| attribute(span, "http.response.status_code") == Some("503"))
        .expect("the failed attempt");
    assert_eq!(attribute(failed, "error.type"), Some("503"));
    let sent = attempts
        .iter()
        .find(|span| attribute(span, "http.response.status_code") == Some("200"))
        .expect("the successful attempt");
    assert_eq!(attribute(sent, "error.type"), None);
    for attempt in &attempts {
        assert_eq!(attempt.trace_id, background.trace_id);
        assert_eq!(attribute(attempt, "server.address"), Some("127.0.0.1"));
    }
    let text = format!("{spans:?}");
    assert!(!text.contains("m4rk-hook-secret"), "{text}");
    let requests = server.received_requests().await.expect("a record");
    assert_no_traceparent(&requests);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_tracker_call_records_its_status_or_transport_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(ResponseTemplate::new(500).set_body_json(serde_json::json!({
            "message": "m4rk-tracker-body"
        })))
        .mount(&server)
        .await;
    let github = GithubTracker::new(
        row(TrackerKind::GitHub, &server.uri()),
        Secret::new(TOKEN),
        Http::new().expect("http"),
    )
    .expect("GitHub builds");
    let (spans, answer) = spans_of(github.check_connection()).await;
    assert!(answer.is_err(), "the 500 fails the check");
    let failed = outbound(&spans, "github");
    assert_eq!(attribute(failed, "http.response.status_code"), Some("500"));
    assert_eq!(attribute(failed, "error.type"), Some("500"));
    assert!(!format!("{spans:?}").contains("m4rk-tracker-body"));
    let requests = server.received_requests().await.expect("a record");
    assert_no_traceparent(&requests);

    let unreachable = GithubTracker::new(
        row(TrackerKind::GitHub, "http://127.0.0.1:1"),
        Secret::new(TOKEN),
        Http::new().expect("http"),
    )
    .expect("GitHub builds");
    let (spans, answer) = spans_of(unreachable.check_connection()).await;
    assert!(answer.is_err(), "the refused connection fails the check");
    let failed = outbound(&spans, "github");
    assert_eq!(attribute(failed, "http.response.status_code"), None);
    assert_eq!(attribute(failed, "error.type"), Some("transport"));
    assert!(!format!("{spans:?}").contains(TOKEN));
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_webhook_records_the_status_on_its_root_span() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let worker = Arc::new(
        WebhookWorker::with_retry_delays(
            vec![format!("{}/hook", server.uri())],
            WebhookFormat::Json,
            "",
            [0.0, 0.0],
        )
        .expect("the client builds"),
    );
    let (spans, ()) = spans_of(async {
        LeaderTask::start(worker.as_ref()).await;
        LeaderTask::enqueue(worker.as_ref(), &outcome(None)).expect("enqueue");
        until_finished(worker.queue(), 1).await;
        LeaderTask::stop(worker.as_ref()).await.expect("stops");
    })
    .await;
    let background = spans
        .iter()
        .find(|span| span.name == "webhook")
        .expect("the delivery span was exported");
    assert_eq!(attribute(background, "error.type"), Some("404"));
    let outbound = outbound(&spans, "webhook");
    assert_eq!(attribute(outbound, "error.type"), Some("404"));
}
