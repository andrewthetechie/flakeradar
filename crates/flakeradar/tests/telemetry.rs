//! What a server exports, checked from outside it.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the rule under test is wrong"
)]

use std::sync::Arc;
use std::time::Duration;

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use flakeradar::app::{AppState, build_app};
use flakeradar::server::Server;
use flakeradar::settings::telemetry::TelemetryWarning;
use flakeradar::telemetry::export::{SHUTDOWN_LIMIT, Telemetry};
use flakeradar::telemetry::spans::{self, TARGET};
use flakeradar::worker::{DatabaseProcessor, ReportProcessor as _};
use flakeradar_core::auth::AccessLevel;
use flakeradar_db::processing::ProcessingSettings;
use flakeradar_test_support::{
    Behavior, Collector, MCP_PASSWORD, MCP_PUBLIC_URL, MCP_VERIFIER, MOCK_CLIENT_ID,
    MOCK_CLIENT_SECRET, MemoryAssets, MockProvider, ReceivedSpan, Reply, TestDb, TestTelemetry,
    flushed, get, make_junit, make_project, make_report, make_test_case, make_tracker, mcp_call,
    mcp_sign_in, post, request_with_headers, send, settings, sign_in, telemetry, wait_until,
    within,
};
use opentelemetry::KeyValue;
use sea_orm::{ConnectionTrait as _, DbBackend, Statement, Value};
use serde_json::json;
use totp_rs::{Builder, Secret};
use tracing::Instrument as _;
use tracing_subscriber::EnvFilter;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// 32 bytes of `A` in base64, so the server can seal a TOTP secret.
const ENCRYPTION_KEY: &str = "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=";

#[tokio::test]
async fn a_server_given_telemetry_serves_and_stops() {
    let db = TestDb::new().await.expect("a test database");
    let settings = settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_PORT", "0"),
    ]);
    let server = Server::start_with_telemetry(settings, Telemetry::off())
        .await
        .expect("the server starts");
    server
        .serve(async {})
        .await
        .expect("it stops at the shutdown signal");
}

#[tokio::test]
async fn a_start_names_each_telemetry_setting_that_does_less_than_it_says() {
    let db = TestDb::new().await.expect("a test database");
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let mut settings = settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_PORT", "0"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", &collector.url()),
        ("OTEL_PROPAGATORS", "b3"),
    ]);
    // No variable turns the dashboard on yet.
    settings
        .telemetry
        .warnings
        .push(TelemetryWarning::DashboardWithoutTraces);
    let server = Server::start_with_telemetry(settings, Telemetry::off())
        .await
        .expect("the server starts");
    server.serve(async {}).await.expect("it stops");

    let stdout = test.stdout();
    assert!(stdout.contains("OTEL_PROPAGATORS"), "{stdout}");
    assert!(
        stdout.contains("dashboard telemetry needs trace export"),
        "{stdout}"
    );
}

/// One exported span, one log record and one measurement.
fn work(test: &TestTelemetry) {
    let span = tracing::info_span!(target: TARGET, "http.server", repo = "acme/kept", path = "x");
    span.in_scope(|| {
        tracing::warn!(
            name: "http.route.failed",
            target: "flakeradar::routes",
            error = "private",
            "the request failed"
        );
    });
    drop(span);
    if let Some(meter) = test.telemetry().meter() {
        let labels = [
            KeyValue::new("queue", "filing"),
            KeyValue::new("repo", "acme/label"),
        ];
        meter
            .u64_counter("flakeradar.queue.dropped")
            .build()
            .add(1, &labels);
        meter.u64_counter("an.unlisted").build().add(1, &labels);
    }
}

#[tokio::test]
async fn each_signal_reaches_the_collector_with_the_resource() {
    let collector = Collector::start();
    let test = telemetry(
        &collector,
        &[
            (
                "OTEL_RESOURCE_ATTRIBUTES",
                "deployment.environment=a%20b,service.version=forged",
            ),
            ("OTEL_SERVICE_NAME", "radar"),
        ],
    );
    work(&test);
    flushed(&test);

    let spans = collector.spans();
    let span = spans.first().expect("a span");
    assert_eq!(span.name, "http.server");
    assert_eq!(
        span.attributes.get("repo").map(String::as_str),
        Some("acme/kept")
    );
    assert_eq!(span.attributes.get("path"), None);
    let logs = collector.logs();
    let log = logs.first().expect("a log record");
    assert_eq!(log.event_name, "http.route.failed");
    assert_eq!(log.body, "the request failed");
    assert_eq!(log.severity, "WARN");
    assert_eq!(
        (&log.trace_id, &log.span_id),
        (&span.trace_id, &span.span_id)
    );
    assert!(!collector.contains("private"));
    let points = collector.metrics();
    let point = points
        .iter()
        .find(|point| point.name == "flakeradar.queue.dropped")
        .expect("a measurement");
    assert_eq!(
        point.attributes.keys().collect::<Vec<_>>(),
        ["queue"],
        "a Repo is never a metric label"
    );
    assert!(!collector.contains("acme/label"));
    for resource in [&span.resource, &log.resource, &point.resource] {
        assert_eq!(resource["service.name"], "radar");
        assert_eq!(resource["service.version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(resource["deployment.environment"], "a b");
        assert_eq!(
            resource["service.instance.id"],
            span.resource["service.instance.id"]
        );
        assert_eq!(resource["service.instance.id"].len(), 32);
    }
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn shutdown_sends_what_is_queued_and_off_opens_no_connection() {
    let collector = Collector::start();
    let test = telemetry(&collector, &[("OTEL_BSP_SCHEDULE_DELAY", "3600000")]);
    work(&test);
    assert!(collector.spans().is_empty());
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
    assert_eq!(collector.spans().len(), 1);

    let silent = Collector::start();
    for pairs in [
        [
            ("OTEL_SDK_DISABLED", "true"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
        ],
        [
            ("OTEL_SDK_DISABLED", "false"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", ""),
        ],
    ] {
        let test = telemetry(&silent, &pairs);
        work(&test);
        flushed(&test);
        test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
    }
    assert_eq!(silent.connections(), 0);
}

/// The app over `db`, exporting through `test`.
fn traced_app(db: &TestDb, test: &TestTelemetry, pairs: &[(&str, &str)]) -> Router {
    let state = AppState::new(db.connection().clone(), Arc::new(settings(pairs)))
        .expect("the app state builds")
        .with_telemetry(test.telemetry().handle());
    build_app(state)
}

/// The exported request spans, oldest first.
fn requests(collector: &Collector) -> Vec<ReceivedSpan> {
    collector
        .spans()
        .into_iter()
        .filter(|span| span.attributes.contains_key("http.request.method"))
        .collect()
}

fn attribute<'a>(span: &'a ReceivedSpan, key: &str) -> Option<&'a str> {
    span.attributes.get(key).map(String::as_str)
}

/// The text field `name` of a JSON answer.
fn text_field(reply: &Reply, name: &str) -> String {
    reply
        .json()
        .get(name)
        .and_then(serde_json::Value::as_str)
        .expect("a text field")
        .to_owned()
}

/// Turns 2FA on behind `cookie` and logs in once with a code and once with a
/// recovery code. Answers every secret the flows used or were given.
async fn use_second_factor(app: &Router, cookie: &str) -> Vec<String> {
    let headers = [
        ("content-type", "application/json"),
        ("origin", MCP_PUBLIC_URL),
        ("cookie", cookie),
    ];
    let password = json!({"current_password": MCP_PASSWORD}).to_string();
    let started = post(app, "/api/account/totp/start", &headers, password).await;
    let secret = text_field(&started, "secret");
    let generator = Builder::new()
        .with_secret(Secret::try_from_base32(&secret).expect("base32"))
        .build()
        .expect("a generator");
    // A code works once, so the login takes the next step's code.
    let now = u64::try_from(chrono::Utc::now().timestamp()).expect("after 1970");
    let (confirming, logging_in) = (
        generator.generate(now).to_string(),
        generator.generate(now + 30).to_string(),
    );
    let confirm = json!({"code": confirming}).to_string();
    let confirmed = post(app, "/api/account/totp/confirm", &headers, confirm).await;
    let recovery: Vec<String> = confirmed
        .json()
        .get("recovery_codes")
        .and_then(|codes| serde_json::from_value(codes.clone()).ok())
        .expect("the recovery codes");
    let first_recovery = recovery.first().expect("a recovery code");

    let mut secrets = vec![secret, confirming, logging_in.clone()];
    let second_steps = [("code", &logging_in), ("recovery_code", first_recovery)];
    for (field, value) in second_steps {
        let login = json!({"username": "m4rk-username", "password": MCP_PASSWORD}).to_string();
        let first = post(app, "/api/auth/login", &headers[..2], login).await;
        let ticket = text_field(&first, "ticket");
        let body: serde_json::Map<String, serde_json::Value> = [
            ("ticket".to_owned(), json!(ticket)),
            (field.to_owned(), json!(value)),
        ]
        .into_iter()
        .collect();
        let second = post(
            app,
            "/api/auth/login/totp",
            &headers[..2],
            json!(body).to_string(),
        )
        .await;
        assert_eq!(second.status, StatusCode::OK, "{}", second.text());
        let session = second.header("set-cookie").expect("a session cookie");
        let session = session.split(['=', ';']).nth(1).expect("its value");
        secrets.extend([ticket, session.to_owned()]);
    }
    secrets.extend(recovery);
    secrets
}

#[tokio::test]
async fn a_request_is_one_span_named_by_method_and_route() {
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Write, None);
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let app = traced_app(&db, &test, &[]);
    let token = [("x-api-key", caller.token.as_str())];

    request_with_headers(&app, Method::GET, "/api/tests?q=s3arch", &token).await;
    get(&app, "/api/tests").await;
    request_with_headers(&app, Method::GET, "/api/no/such-p4th", &token).await;
    let odd = Method::from_bytes(b"M4RKER").expect("a method");
    request_with_headers(&app, odd, "/api/tests", &token).await;
    flushed(&test);

    let spans = requests(&collector);
    let names: Vec<&str> = spans.iter().map(|span| span.name.as_str()).collect();
    assert_eq!(
        names,
        ["GET /api/tests", "GET /api/tests", "GET", "HTTP /api/tests"]
    );
    assert_eq!(attribute(&spans[0], "http.route"), Some("/api/tests"));
    assert_eq!(attribute(&spans[0], "http.request.method"), Some("GET"));
    assert_eq!(
        attribute(&spans[0], "http.response.status_code"),
        Some("200")
    );
    assert_eq!(attribute(&spans[0], "caller.kind"), Some("api_token"));
    assert!(attribute(&spans[0], "caller.id").is_some());
    assert_eq!(
        attribute(&spans[1], "http.response.status_code"),
        Some("401")
    );
    assert_eq!(attribute(&spans[1], "caller.kind"), None);
    assert_eq!(attribute(&spans[2], "http.route"), None);
    assert_eq!(attribute(&spans[3], "http.request.method"), Some("_OTHER"));
    for hidden in ["s3arch", "p4th", "M4RKER", &caller.token] {
        assert!(!collector.contains(hidden), "{hidden} left the process");
    }
}

#[tokio::test]
async fn probes_scrapes_the_intake_and_files_get_no_span() {
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Write, None);
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let state = AppState::new(db.connection().clone(), Arc::new(settings(&[])))
        .expect("the app state builds")
        .with_assets(Arc::new(MemoryAssets::new(&[
            ("index.html", b"<html>", "a"),
            ("assets/app.js", b"js", "b"),
            ("favicon.ico", b"i", "c"),
        ])))
        .with_telemetry(test.telemetry().handle());
    let app = build_app(state);
    let token = [("x-api-key", caller.token.as_str())];
    for path in [
        "/api/health",
        "/api/health/ready",
        "/api/health/",
        "/metrics",
        "/",
        "/login",
        "/assets/app.js",
        "/favicon.ico",
        "/docs/redoc.standalone.js",
    ] {
        request_with_headers(&app, Method::GET, path, &token).await;
    }
    post(&app, "/api/telemetry/browser", &token, "{}").await;
    flushed(&test);
    assert!(requests(&collector).is_empty(), "none of these is traced");

    // Sign-in answers without a Caller and is still a request worth seeing.
    get(&app, "/api/auth/state").await;
    flushed(&test);
    assert_eq!(requests(&collector)[0].name, "GET /api/auth/state");
}

const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const UNSAMPLED_PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00";
const PARENT_TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

#[tokio::test]
async fn only_a_known_caller_joins_the_trace_it_sends() {
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Write, None);
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let app = traced_app(&db, &test, &[]);
    let headers = [
        ("x-api-key", caller.token.as_str()),
        ("traceparent", UNSAMPLED_PARENT),
        ("baggage", "k=b4ggage"),
    ];
    request_with_headers(&app, Method::GET, "/api/tests", &headers).await;
    let anonymous = [("traceparent", PARENT)];
    request_with_headers(&app, Method::GET, "/api/tests", &anonymous).await;
    request_with_headers(&app, Method::GET, "/api/auth/state", &anonymous).await;
    flushed(&test);

    let spans = requests(&collector);
    // The client's flag said not sampled: the server's own sampler decided.
    assert_eq!(spans[0].trace_id, PARENT_TRACE);
    assert_eq!(spans[0].parent_span_id, "00f067aa0ba902b7");
    for unknown in &spans[1..] {
        assert_ne!(unknown.trace_id, PARENT_TRACE);
        assert_eq!(unknown.parent_span_id, "");
    }
    assert!(!collector.contains("b4ggage"));
}

#[tokio::test]
async fn a_sampled_flag_does_not_force_an_export() {
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Write, None);
    for sampler in ["always_off", "parentbased_always_off"] {
        let collector = Collector::start();
        let test = telemetry(&collector, &[("OTEL_TRACES_SAMPLER", sampler)]);
        let app = traced_app(&db, &test, &[]);
        let headers = [
            ("x-api-key", caller.token.as_str()),
            ("traceparent", PARENT),
        ];
        request_with_headers(&app, Method::GET, "/api/tests", &headers).await;
        flushed(&test);
        assert!(requests(&collector).is_empty(), "{sampler}");
    }
}

const REPORT: &str = r#"<testsuite name="m4rk-suite"><testcase classname="m4rk-class" name="m4rk-test"><failure message="m4rk-message">m4rk-details</failure></testcase></testsuite>"#;

#[tokio::test]
async fn a_repo_is_named_only_for_a_request_that_passed_the_access_check() {
    let db = TestDb::new().await.expect("a test database");
    let limited = sign_in(&db, AccessLevel::Write, Some(&["acme/mine"]));
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let app = traced_app(&db, &test, &[]);
    let token = [("x-api-key", limited.token.as_str())];

    let refused = post(
        &app,
        "/api/ingest?repo=acme/theirs&commit_sha=abc",
        &token,
        REPORT,
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    for path in [
        "/api/tests?repo=acme/theirs",
        "/api/jobs?repo=acme/theirs",
        "/api/quarantine?repo=acme/theirs",
    ] {
        request_with_headers(&app, Method::GET, path, &token).await;
    }
    flushed(&test);
    assert!(!collector.contains("acme/theirs"));

    let accepted = post(
        &app,
        "/api/ingest?repo=Acme/Mine&project=web&commit_sha=abc",
        &token,
        REPORT,
    )
    .await;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.text());
    flushed(&test);
    let upload = requests(&collector).pop().expect("the upload's span");
    assert_eq!(attribute(&upload, "repo"), Some("acme/mine"));
    assert_eq!(attribute(&upload, "project"), Some("web"));
}

#[tokio::test]
async fn an_mcp_call_is_one_span_with_the_tool_and_the_caller() {
    let db = TestDb::new().await.expect("a test database");
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let pairs = [("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL)];
    let app = traced_app(&db, &test, &pairs);
    let project = make_project().repo("acme/seen").create(&db).await;
    let case = make_test_case(&project).create(&db).await;
    let client = mcp_sign_in(&app, &db, "ada", AccessLevel::Write, &[]).await;

    let arguments = json!({"name": "get_test", "arguments": {"test_id": case.id}});
    mcp_call(
        &app,
        &client.access_token,
        "tools/call",
        Some("get_test"),
        arguments,
    )
    .await;
    let arguments = json!({"name": "m4rk-tool", "arguments": {}});
    mcp_call(
        &app,
        &client.access_token,
        "tools/call",
        Some("m4rk-tool"),
        arguments,
    )
    .await;
    flushed(&test);

    let calls: Vec<ReceivedSpan> = requests(&collector)
        .into_iter()
        .filter(|span| attribute(span, "http.route") == Some("/mcp/"))
        .collect();
    assert_eq!(calls.len(), 2, "one span for each request");
    assert_eq!(calls[0].name, "POST /mcp/");
    assert_eq!(attribute(&calls[0], "mcp.tool.name"), Some("get_test"));
    assert_eq!(attribute(&calls[0], "repo"), Some("acme/seen"));
    assert_eq!(attribute(&calls[0], "caller.kind"), Some("user"));
    assert_eq!(
        attribute(&calls[0], "http.response.status_code"),
        Some("200")
    );
    assert_eq!(attribute(&calls[1], "mcp.tool.name"), None);
    assert!(!collector.contains("m4rk-tool"));
}

#[tokio::test]
async fn the_redirect_to_the_mcp_path_names_the_caller_and_joins_its_trace() {
    let db = TestDb::new().await.expect("a test database");
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let pairs = [("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL)];
    let app = traced_app(&db, &test, &pairs);
    let client = mcp_sign_in(&app, &db, "ada", AccessLevel::Read, &[]).await;
    let bearer = format!("Bearer {}", client.access_token);
    let sent = "0af7651916cd43dd8448eb211c80319c";
    let traceparent = format!("00-{sent}-b7ad6b7169203331-01");

    let headers = [
        ("authorization", bearer.as_str()),
        ("traceparent", traceparent.as_str()),
    ];
    let reply = post(&app, "/mcp", &headers, "{}".to_owned()).await;
    assert_eq!(reply.status, StatusCode::TEMPORARY_REDIRECT);
    flushed(&test);

    let spans = requests(&collector);
    let redirect = spans
        .iter()
        .find(|span| attribute(span, "http.route") == Some("/mcp"))
        .expect("the redirect's span");
    assert_eq!(attribute(redirect, "caller.kind"), Some("user"));
    assert_eq!(redirect.trace_id, sent);
}

/// An upload of one Test on one commit, which passes or fails.
async fn upload(client: &reqwest::Client, base: &str, token: &str, body: &str, run: &str) -> u16 {
    client
        .post(format!(
            "{base}/api/ingest?repo=acme/allowedrepo&commit_sha=c0ffee&branch=m4rk-branch&ci_run_id={run}&forge_kind=github&forge_address=https://m4rk-forge.example"
        ))
        .header("x-api-key", token)
        .header("x-forwarded-for", CLIENT_IP)
        .body(body.to_owned())
        .send()
        .await
        .expect("the server answers")
        .status()
        .as_u16()
}

const PASSED: &str = r#"<testsuite name="m4rk-suite"><testcase classname="m4rk-class" name="m4rk-test"/></testsuite>"#;
const CLIENT_IP: &str = "203.0.113.77";
const PEER_IP: &str = "198.51.100.23";

/// Every flow that handles a secret or a private value, with a marker in each,
/// against a real server with its processor. No marker may leave the process.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one server runs every flow, so that one collector sees them all"
)]
async fn no_secret_or_private_value_leaves_in_any_signal() {
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Write, None);
    let limited = sign_in(&db, AccessLevel::Write, Some(&["acme/allowedrepo"]));
    make_tracker()
        .credential("m4rk-tracker-credential")
        .create(&db)
        .await;
    let hook = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500).set_body_string("m4rk-hook-answer"))
        .mount(&hook)
        .await;
    let provider = MockProvider::start().await;
    let collector = Collector::start();
    let test = telemetry(
        &collector,
        &[
            ("RUST_LOG", "trace"),
            ("FLAKERADAR_OTEL_DASHBOARD", "true"),
            (
                "OTEL_EXPORTER_OTLP_HEADERS",
                "authorization=m4rk-otlp-header",
            ),
        ],
    );
    let webhook = format!("{}/hooks/m4rk-webhook-path", hook.uri());
    let collector_url = collector.url();
    let pairs = [
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_ENCRYPTION_KEY", ENCRYPTION_KEY),
        ("FLAKERADAR_PORT", "0"),
        ("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL),
        ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1/32"),
        ("FLAKERADAR_WEBHOOK_URLS", webhook.as_str()),
        ("FLAKERADAR_WORKER_POLL_SECONDS", "0.05"),
        ("FLAKERADAR_OIDC_ISSUER", provider.issuer()),
        ("FLAKERADAR_OIDC_CLIENT_ID", MOCK_CLIENT_ID),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", MOCK_CLIENT_SECRET),
        ("FLAKERADAR_OTEL_DASHBOARD", "true"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", collector_url.as_str()),
    ];
    let server = Server::start_with_telemetry(settings(&pairs), Telemetry::off())
        .await
        .expect("the server starts");
    let base = format!("http://{}", server.local_addr());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(server.serve(async {
        let _ = stopped.await;
    }));
    let app = traced_app(&db, &test, &pairs);
    let client = reqwest::Client::new();

    // Login: the OAuth and session secrets, a wrong password and a wrong code.
    let signed_in = mcp_sign_in(&app, &db, "m4rk-username", AccessLevel::Write, &[]).await;
    for (path, body) in [
        (
            "/api/auth/login",
            json!({"username": "m4rk-username", "password": "m4rk-wrong-password"}),
        ),
        (
            "/api/auth/login",
            json!({"username": "m4rk-nobody", "password": MCP_PASSWORD}),
        ),
        ("/api/auth/login/totp", json!({"code": "m4rk-totp-code"})),
    ] {
        client
            .post(format!("{base}{path}"))
            .header("x-forwarded-for", CLIENT_IP)
            .json(&body)
            .send()
            .await
            .expect("the server answers");
    }

    // OIDC login.
    let origin = [("host", "localhost:8000"), ("origin", MCP_PUBLIC_URL)];
    let started = post(
        &app,
        "/api/auth/oidc/start",
        &[origin[0], origin[1], ("content-type", "application/json")],
        json!({"next": "/"}).to_string(),
    )
    .await;
    let authorize = started.json()["authorize_url"]
        .as_str()
        .expect("a URL")
        .parse::<url::Url>()
        .expect("it parses");
    let query = |name: &str| {
        authorize
            .query_pairs()
            .find_map(|(key, value)| (key == name).then(|| value.into_owned()))
            .expect("the authorize URL carries it")
    };
    let (state, nonce, code) = (
        query("state"),
        query("nonce"),
        provider.authorize(&authorize),
    );
    let binding = started.header("set-cookie").expect("the binding cookie");
    let binding = binding.split(';').next().expect("a pair");
    let callback = format!(
        "/api/auth/oidc/callback?code={code}&state={state}&iss={}",
        provider.issuer()
    );
    request_with_headers(
        &app,
        Method::GET,
        &callback,
        &[origin[0], ("cookie", binding)],
    )
    .await;
    assert_eq!(provider.token_requests(), 1, "the code was exchanged");

    // Uploads: a pass and a failure of one Test on one commit, then a bad body.
    for (run, body) in [("1", PASSED), ("2", REPORT), ("3", PASSED), ("4", REPORT)] {
        assert_eq!(upload(&client, &base, &caller.token, body, run).await, 202);
    }
    let broken = "<testsuite><m4rk-broken-body";
    assert_eq!(
        upload(&client, &base, &caller.token, broken, "5").await,
        422
    );
    wait_until("the notification is sent", || async {
        !hook
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    })
    .await;

    // Search, an MCP call, the session cookie and refused requests.
    for (path, header, value) in [
        (
            "/api/tests?repo=acme/allowedrepo&q=m4rk-search",
            "cookie",
            signed_in.cookie.as_str(),
        ),
        (
            "/api/tests?q=m4rk-search",
            "x-api-key",
            caller.token.as_str(),
        ),
        (
            "/api/m4rk-path?k=m4rk-query",
            "x-api-key",
            "m4rk-bogus-token",
        ),
        (
            "/api/tests",
            "cookie",
            "flakeradar_session=m4rk-bogus-session",
        ),
    ] {
        client
            .get(format!("{base}{path}"))
            .header(header, value)
            .header("x-forwarded-for", CLIENT_IP)
            .send()
            .await
            .expect("the server answers");
    }
    let refused = client
        .post(format!(
            "{base}/api/ingest?repo=acme/refusedrepo&commit_sha=c0ffee"
        ))
        .header("x-api-key", &limited.token)
        .body(PASSED)
        .send()
        .await
        .expect("the server answers");
    assert_eq!(refused.status().as_u16(), 403);
    let arguments = json!({"name": "search_tests", "arguments": {"search": "m4rk-mcp-search"}});
    mcp_call(
        &app,
        &signed_in.access_token,
        "tools/call",
        Some("search_tests"),
        arguments,
    )
    .await;
    // 2FA: enrolment, a login with a code and one with a recovery code.
    let second_factor = use_second_factor(&app, &signed_in.cookie).await;
    // Browser telemetry: the markers sit in unknown fields, an unknown route,
    // script and error type, and none may leave the process.
    let browser = json!({"v":1,"records":[
        {"type":"page_load","age_ms":1,"duration_ms":1,"ttfb_ms":1,"dom_ms":1,"marker":"m4rk-browser-load"},
        {"type":"api","age_ms":1,"trace_id":"0123456789abcdef0123456789abcdef","span_id":"0123456789abcdef","method":"GET","route":"/api/m4rk-browser-route","status":200,"duration_ms":1,"url":"m4rk-browser-url"},
        {"type":"error","age_ms":1,"error_type":"m4rk-browser-type","script":"/assets/m4rk-browser-script.js","line":1,"column":2,"message":"m4rk-browser-message"}
    ]});
    let browser_headers = [
        ("content-type", "application/json"),
        ("origin", MCP_PUBLIC_URL),
        ("cookie", signed_in.cookie.as_str()),
    ];
    let browser_reply = post(
        &app,
        "/api/telemetry/browser",
        &browser_headers,
        browser.to_string(),
    )
    .await;
    assert_eq!(browser_reply.status, StatusCode::NO_CONTENT);
    // A forwarded header from a peer that is not the proxy logs a warning.
    let mut forged = Request::get("/api/tests")
        .header("x-forwarded-for", CLIENT_IP)
        .body(Body::empty())
        .expect("a request");
    forged.extensions_mut().insert(ConnectInfo(SocketAddr::new(
        PEER_IP.parse().expect("an address"),
        1,
    )));
    send(&app, forged).await;

    stop.send(()).expect("the server is running");
    serving
        .await
        .expect("the task ends")
        .expect("the server stops");
    flushed(&test);

    assert!(test.stdout().contains(PEER_IP), "the warning was logged");
    let logs = collector.logs();
    assert!(
        logs.iter()
            .any(|log| log.event_name == "server.untrusted_forwarded_peer"),
        "the logs were exported"
    );
    assert!(collector.contains("acme/allowedrepo"), "the Repo is named");
    assert!(!collector.contains("m4rk-browser"), "a browser marker left");
    assert!(
        collector
            .spans()
            .iter()
            .any(|span| span.name == "page.load"),
        "the browser flow exported its page load"
    );
    let session = signed_in.cookie.split_once('=').expect("a cookie").1;
    let verifier_and_password = [MCP_VERIFIER, MCP_PASSWORD, MOCK_CLIENT_SECRET];
    let oauth = [
        signed_in.access_token.as_str(),
        signed_in.refresh_token.as_str(),
    ];
    let issued = [
        caller.token.as_str(),
        limited.token.as_str(),
        &caller.username,
        session,
        &state,
        &nonce,
        &code,
    ];
    for private in [
        ENCRYPTION_KEY,
        "m4rk",
        "test-token",
        "acme/refusedrepo",
        "flakeradar:flakeradar@",
        CLIENT_IP,
        PEER_IP,
    ]
    .into_iter()
    .chain(verifier_and_password)
    .chain(oauth)
    .chain(issued)
    .chain(second_factor.iter().map(String::as_str))
    {
        assert!(!collector.contains(private), "{private} left the process");
    }
    // Only this server's own spans and the dashboard's: no request log span
    // and no library's.
    let spans = collector.spans();
    assert!(
        spans.iter().any(|span| span.name == "report.process"),
        "Report processing was traced"
    );
    assert!(
        spans.iter().any(|span| span.name == "webhook"),
        "Webhook delivery was traced"
    );
    assert!(
        spans
            .iter()
            .any(|span| attribute(span, "peer.kind") == Some("webhook")),
        "The outbound webhook call was traced"
    );
    for span in &spans {
        let ours = [
            "http.request.method",
            "db.operation.name",
            "report.id",
            "task",
            "db.system",
        ]
        .iter()
        .any(|key| span.attributes.contains_key(*key))
            || span.resource["service.name"] == "flakeradar-dashboard";
        assert!(
            ours,
            "an unexpected span: {} {:?}",
            span.name, span.attributes
        );
        assert_ne!(
            span.name, "request",
            "the stdout request log span stays out"
        );
    }
}

/// Uploads one passing Report through `app` and answers the Report's id.
async fn upload_through_app(app: &Router, token: &str, run: &str) -> i64 {
    let reply = post(
        app,
        &format!("/api/ingest?repo=acme/app&commit_sha=c0ffee&branch=main&ci_run_id={run}"),
        &[("x-api-key", token)],
        PASSED,
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    assert_eq!(
        reply.json().get("duplicate"),
        Some(&json!(false)),
        "the upload is a new Report, not a duplicate"
    );
    reply
        .json()
        .get("report_id")
        .and_then(serde_json::Value::as_i64)
        .expect("a Report id")
}

#[tokio::test(flavor = "current_thread")]
async fn report_processing_links_the_upload_across_instances_and_after_a_retry() {
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Write, None);
    let collector = Collector::start();
    let first = telemetry(&collector, &[]);
    let app = traced_app(&db, &first, &[]);
    let first_report = upload_through_app(&app, &caller.token, "1").await;
    flushed(&first);
    let upload = collector
        .spans()
        .into_iter()
        .find(|span| span.name == "POST /api/ingest")
        .expect("the upload span");
    let upload_trace = upload.trace_id.clone();

    // A second process reads the stored trace context from the database.
    let second = telemetry(&collector, &[]);
    let outcome = DatabaseProcessor::default()
        .process_next(db.connection().clone(), ProcessingSettings::default())
        .await
        .expect("the claim answers")
        .expect("one Report is pending");
    assert_eq!(
        outcome.status,
        flakeradar_core::model::ReportStatus::Processed
    );
    flushed(&second);
    let report = collector
        .spans()
        .into_iter()
        .find(|span| span.name == "report.process")
        .expect("the processing span");
    assert_eq!(
        report.links[0].0, upload_trace,
        "linked to the upload trace"
    );
    assert_ne!(
        upload.resource["service.instance.id"], report.resource["service.instance.id"],
        "the two instances are told apart"
    );
    assert_eq!(
        outcome.trace,
        Some(format!("00-{}-{}-01", report.trace_id, report.span_id))
    );

    // A manual retry must keep the upload's link and not adopt the retry request.
    let report_id2 = upload_through_app(&app, &caller.token, "2").await;
    assert_ne!(report_id2, first_report, "the retry is a new Report");
    flushed(&second);
    let second_upload_trace = collector
        .spans()
        .into_iter()
        .rev()
        .find(|span| span.name == "POST /api/ingest")
        .map(|span| span.trace_id)
        .expect("the second upload span");
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE reports SET status = 'failed', error = 'retry me' WHERE id = {report_id2}"
        ))
        .await
        .expect("the Report is marked failed");
    let retried = post(
        &app,
        &format!("/api/reports/{report_id2}/retry"),
        &[("x-api-key", &caller.token)],
        "",
    )
    .await;
    assert_eq!(retried.status, StatusCode::OK, "{}", retried.text());
    flushed(&second);
    let retry_trace = collector
        .spans()
        .into_iter()
        .rev()
        .find(|span| span.name == "POST /api/reports/{report_id}/retry")
        .map(|span| span.trace_id)
        .expect("the retry request span");
    let outcome = DatabaseProcessor::default()
        .process_next(db.connection().clone(), ProcessingSettings::default())
        .await
        .expect("the claim answers")
        .expect("the retried Report is pending");
    assert_eq!(
        outcome.status,
        flakeradar_core::model::ReportStatus::Processed
    );
    flushed(&second);
    let retried_span = collector
        .spans()
        .into_iter()
        .rfind(|span| span.name == "report.process")
        .expect("the retried processing span");
    assert_eq!(
        retried_span.links[0].0, second_upload_trace,
        "the retry keeps the upload link"
    );
    assert_ne!(
        retried_span.links[0].0, retry_trace,
        "the retry request is not the Report's upload"
    );
}

#[tokio::test]
async fn report_processing_succeeds_with_a_broken_collector() {
    for behavior in [Behavior::Refuse, Behavior::Hang, Behavior::Unavailable] {
        let db = TestDb::new().await.expect("a test database");
        let collector = Collector::start();
        collector.set(behavior);
        let test = telemetry(
            &collector,
            &[
                ("OTEL_BSP_SCHEDULE_DELAY", "1"),
                ("OTEL_EXPORTER_OTLP_TIMEOUT", "500"),
            ],
        );
        let project = make_project().create(&db).await;
        make_report(&project, project.repo_id)
            .body(&make_junit(&[("t", "passed")]))
            .create(&db)
            .await;
        within("the processing", Duration::from_secs(10), async {
            let outcome = DatabaseProcessor::default()
                .process_next(db.connection().clone(), ProcessingSettings::default())
                .await
                .expect("the claim answers")
                .expect("one Report is pending");
            assert_eq!(
                outcome.status,
                flakeradar_core::model::ReportStatus::Processed,
                "{behavior:?}"
            );
        })
        .await;
        within(
            "the shutdown",
            Duration::from_secs(5),
            test.into_telemetry().shutdown(Duration::from_millis(100)),
        )
        .await;
    }
}

/// `SeaORM` puts the SQL and the database's error text on its spans.
#[tokio::test]
async fn a_statement_span_leaves_without_its_sql_or_its_error_text() {
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let statement = || {
        tracing::info_span!(
            target: "sea_orm::database::transaction",
            "sea_orm.query_one",
            db.system = "postgresql",
            db.statement = "SELECT m4rk-sql",
            otel.status_code = "ERROR",
            exception.message = "m4rk-database-error",
        )
    };
    drop(statement());
    tracing::info_span!(target: TARGET, "list tests").in_scope(|| drop(statement()));
    flushed(&test);

    let spans = collector.spans();
    assert_eq!(spans.len(), 2, "the statement and its operation");
    let statement = spans
        .iter()
        .find(|span| span.name == "sea_orm.query_one")
        .expect("the statement span");
    assert!(
        spans.iter().any(|span| span.name == "list tests"),
        "the operation span"
    );
    assert_eq!(attribute(statement, "db.system"), Some("postgresql"));
    assert_eq!(statement.status_message, "");
    assert!(!collector.contains("m4rk"));
}

/// A real failing statement has its parent and leaks neither SQL nor DB error text.
#[tokio::test(flavor = "current_thread")]
async fn a_real_statement_span_keeps_its_parent_and_hides_sql_and_error_text() {
    let db = TestDb::new().await.expect("a test database");
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let parent = tracing::info_span!(target: TARGET, "list tests");
    let answer: Result<_, sea_orm::DbErr> = async {
        db.connection()
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT CAST($1 AS integer)",
                [Value::from("m4rk-db-error-value")],
            ))
            .await
    }
    .instrument(parent)
    .await;
    assert!(answer.is_err(), "the value is not an integer");
    flushed(&test);

    let spans = collector.spans();
    let parent = spans
        .iter()
        .find(|span| span.name == "list tests")
        .expect("the operation span");
    let statement = spans
        .iter()
        .find(|span| span.name.starts_with("sea_orm."))
        .expect("the real statement span");
    assert_eq!(
        statement.parent_span_id, parent.span_id,
        "the statement sits under its operation"
    );
    assert_eq!(
        statement.status_message, "",
        "the error description is cleared"
    );
    assert_eq!(
        statement.attributes.get("db.statement"),
        None,
        "SQL text is not exported"
    );
    assert!(!collector.contains("m4rk-db-error-value"));
    assert!(!collector.contains("CAST"));
    test.into_telemetry()
        .shutdown(Duration::from_millis(100))
        .await;
}

/// A request, an upload and its processing, as stdout shows them.
async fn stdout_of_a_run(export: bool) -> Vec<String> {
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Write, None);
    let collector = Collector::start();
    let disabled = if export { "false" } else { "true" };
    let test = telemetry(&collector, &[("OTEL_SDK_DISABLED", disabled)]);
    let pairs = [
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_PORT", "0"),
        ("FLAKERADAR_WORKER_POLL_SECONDS", "0.05"),
    ];
    let server = Server::start_with_telemetry(settings(&pairs), Telemetry::off())
        .await
        .expect("the server starts");
    let base = format!("http://{}", server.local_addr());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(server.serve(async {
        let _ = stopped.await;
    }));
    let client = reqwest::Client::new();
    let uploaded = upload(&client, &base, &caller.token, PASSED, "1").await;
    assert_eq!(uploaded, 202, "the upload is accepted");
    wait_until("the Report is processed", || async {
        let reply = client
            .get(format!("{base}/api/reports/summary"))
            .header("x-api-key", &caller.token)
            .send()
            .await
            .expect("the server answers");
        let summary: serde_json::Value = reply.json().await.expect("a summary");
        summary.get("pending") == Some(&json!(0))
    })
    .await;
    // The first Tracker sync runs in the leader's Tracker task, not in the
    // Report's path, so wait for its line before stopping the server.
    wait_until("the first Tracker sync completes", || async {
        test.stdout()
            .contains("Tracker batch finished operation=Sync")
    })
    .await;
    stop.send(()).expect("the server is running");
    serving
        .await
        .expect("the task ends")
        .expect("the server stops");
    flushed(&test);
    let exported = !collector.spans().is_empty();
    assert_eq!(export, exported, "the run exports only when it is on");

    // Times, ids, ports and database names differ from run to run, and polls
    // repeat: compare the distinct lines without their digits.
    let mut lines: Vec<String> = test
        .stdout()
        .lines()
        .filter(|line| !line.contains("/api/reports/summary"))
        .map(|line| {
            line.split_once(' ')
                .map_or(line, |(_time, rest)| rest)
                .chars()
                .filter(|character| !character.is_ascii_digit())
                .collect()
        })
        .collect();
    lines.sort();
    lines.dedup();
    lines
}

#[tokio::test]
async fn stdout_is_the_same_with_export_on_and_off() {
    let off = stdout_of_a_run(false).await;
    assert!(
        off.iter().any(|line| line.contains("path=/api/ingest")),
        "{off:?}"
    );
    assert_eq!(stdout_of_a_run(true).await, off);
}

#[tokio::test]
async fn a_broken_collector_slows_nothing_and_shutdown_keeps_its_limit() {
    let db = TestDb::new().await.expect("a test database");
    let caller = sign_in(&db, AccessLevel::Write, None);
    let token = [("x-api-key", caller.token.as_str())];
    for behavior in [Behavior::Refuse, Behavior::Hang, Behavior::Unavailable] {
        let collector = Collector::start();
        collector.set(behavior);
        let test = telemetry(
            &collector,
            &[
                ("OTEL_BSP_MAX_QUEUE_SIZE", "2"),
                ("OTEL_BSP_MAX_EXPORT_BATCH_SIZE", "1"),
                ("OTEL_BSP_SCHEDULE_DELAY", "1"),
                ("OTEL_EXPORTER_OTLP_TIMEOUT", "60000"),
            ],
        );
        let app = traced_app(&db, &test, &[]);
        within("the requests", Duration::from_secs(20), async {
            for _ in 0..30 {
                let reply = request_with_headers(&app, Method::GET, "/api/tests", &token).await;
                assert_eq!(reply.status, StatusCode::OK, "{behavior:?}");
            }
        })
        .await;
        if behavior == Behavior::Hang {
            let drops = test.stdout().matches("SpanDroppingStarted").count();
            assert_eq!(drops, 2, "one warning per span queue: {}", test.stdout());
        }
        within(
            "the shutdown",
            Duration::from_secs(5),
            test.into_telemetry().shutdown(Duration::from_millis(100)),
        )
        .await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn statement_spans_cannot_push_out_the_report_root_when_the_queue_is_tiny() {
    let db = TestDb::new().await.expect("a test database");
    let collector = Collector::start();
    collector.set(Behavior::Hang);
    let test = telemetry(
        &collector,
        &[
            ("OTEL_BSP_MAX_QUEUE_SIZE", "2"),
            ("OTEL_BSP_MAX_EXPORT_BATCH_SIZE", "1"),
            ("OTEL_BSP_SCHEDULE_DELAY", "1"),
            ("OTEL_EXPORTER_OTLP_TIMEOUT", "150"),
        ],
    );
    let root = spans::report(1, "junit", Duration::ZERO, None);
    async {
        for _ in 0..40 {
            db.connection()
                .query_one_raw(Statement::from_string(
                    DbBackend::Postgres,
                    "SELECT 1".to_owned(),
                ))
                .await
                .expect("the query answers");
        }
    }
    .instrument(root)
    .await;
    wait_until("report.process arrives", || async {
        collector
            .spans()
            .iter()
            .any(|span| span.name == spans::REPORT)
    })
    .await;
    within(
        "the shutdown",
        Duration::from_secs(5),
        test.into_telemetry().shutdown(Duration::from_millis(100)),
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn flush_sends_spans_from_both_queues() {
    let db = TestDb::new().await.expect("a test database");
    let collector = Collector::start();
    let test = telemetry(&collector, &[("OTEL_BSP_SCHEDULE_DELAY", "3600000")]);
    let root = spans::report(1, "junit", Duration::ZERO, None);
    async {
        db.connection()
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT 1".to_owned(),
            ))
            .await
            .expect("the query answers");
    }
    .instrument(root)
    .await;
    flushed(&test);
    let names: Vec<String> = collector
        .spans()
        .into_iter()
        .map(|span| span.name)
        .collect();
    assert!(names.iter().any(|name| name == spans::REPORT), "{names:?}");
    assert!(
        names.iter().any(|name| name.starts_with("sea_orm.")),
        "{names:?}"
    );
    test.into_telemetry().shutdown(SHUTDOWN_LIMIT).await;
}

#[tokio::test]
async fn a_private_authority_compression_and_a_login_header_are_used() {
    let (collector, authority) = Collector::start_tls();
    let file = std::env::temp_dir().join(format!("otel-ca-{}.pem", std::process::id()));
    std::fs::write(&file, authority).expect("the file is written");
    let test = telemetry(
        &collector,
        &[
            (
                "OTEL_EXPORTER_OTLP_CERTIFICATE",
                file.to_str().expect("UTF-8"),
            ),
            ("OTEL_EXPORTER_OTLP_COMPRESSION", "gzip"),
            ("OTEL_EXPORTER_OTLP_HEADERS", "authorization=Bearer%20t"),
        ],
    );
    work(&test);
    flushed(&test);
    assert_eq!(collector.spans().len(), 1, "read through TLS and gzip");
    let requests = collector.requests();
    let headers = &requests[0].headers;
    for expected in [("authorization", "Bearer t"), ("content-encoding", "gzip")] {
        assert!(
            headers
                .iter()
                .any(|(name, value)| (name.as_str(), value.as_str()) == expected),
            "{expected:?} in {headers:?}"
        );
    }
}

#[test]
fn a_span_that_nobody_reads_is_not_created() {
    let off = Telemetry::off().dispatch(EnvFilter::new("info"), std::io::sink);
    tracing::dispatcher::with_default(&off, || {
        let ours = tracing::info_span!(target: TARGET, "http.server");
        let library = tracing::trace_span!(target: "sea_orm::database::x", "query_all_raw");
        assert!(ours.is_disabled(), "no exporter reads it");
        assert!(library.is_disabled(), "RUST_LOG hides it");
    });

    let collector = Collector::start();
    let test = telemetry(&collector, &[("RUST_LOG", "off")]);
    let ours = tracing::info_span!(target: TARGET, "http.server");
    assert!(!ours.is_disabled(), "RUST_LOG removes no trace");
    drop(ours);
    flushed(&test);
    assert_eq!(collector.spans().len(), 1);
}

#[tokio::test]
async fn a_log_record_keeps_each_listed_value_in_its_type_and_its_level() {
    let collector = Collector::start();
    let test = telemetry(&collector, &[("RUST_LOG", "trace")]);
    tracing::debug!(
        name: "test.debug",
        target: "flakeradar::test",
        dropped = true,
        attempts = -3_i64,
        affected = u64::MAX,
        seconds = 1.5_f64,
    );
    tracing::trace!(name: "test.trace", target: "flakeradar::test", attempts = 7_u64);
    flushed(&test);

    let logs = collector.logs();
    let record = |name: &str| {
        logs.iter()
            .find(|log| log.event_name == name)
            .expect("the record was exported")
    };
    let debug = record("test.debug");
    assert_eq!(debug.severity, "DEBUG");
    for (key, value) in [
        ("dropped", "true"),
        ("attempts", "-3"),
        // Past the range of the protocol's integer, so it is sent as text.
        ("affected", "18446744073709551615"),
        ("seconds", "1.5"),
    ] {
        assert_eq!(debug.attributes[key], value, "{key}");
    }
    let trace = record("test.trace");
    assert_eq!(trace.severity, "TRACE");
    assert_eq!(trace.attributes["attempts"], "7");
}

/// A batch that the allow-list empties must not become a request with no span.
#[tokio::test]
async fn a_statement_outside_any_work_sends_nothing_at_all() {
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    drop(tracing::info_span!(
        target: "sea_orm::database::transaction",
        "sea_orm.query_one",
    ));
    flushed(&test);
    let traces = collector
        .requests()
        .into_iter()
        .filter(|request| request.path == "/v1/traces")
        .count();
    assert_eq!(traces, 0);
}

/// Asking for the dashboard's telemetry starts the export, with and without
/// logs, and gives handlers a sink.
#[tokio::test]
async fn telemetry_asked_for_the_dashboard_starts_with_and_without_logs() {
    let collector = Collector::start();
    let url = collector.url();
    for logs in ["otlp", "none"] {
        let mut settings = settings(&[
            ("OTEL_EXPORTER_OTLP_ENDPOINT", url.as_str()),
            ("OTEL_LOGS_EXPORTER", logs),
        ]);
        settings.telemetry.dashboard = true;
        let telemetry = Telemetry::start(&settings.telemetry).expect("it starts");
        assert!(telemetry.browser_sink().is_some());
        assert!(telemetry.meter().is_some());
        let db = TestDb::new().await.expect("a test database");
        let state = AppState::new(db.connection().clone(), Arc::new(settings))
            .expect("the app state builds")
            .with_telemetry(telemetry.handle());
        assert!(state.telemetry().meter.is_some());
        assert!(state.telemetry().browser.is_some());
        telemetry.shutdown(SHUTDOWN_LIMIT).await;
    }
}

#[tokio::test]
async fn a_server_that_exports_metrics_serves_and_stops() {
    let db = TestDb::new().await.expect("a test database");
    let collector = Collector::start();
    let url = collector.url();
    let settings = settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_PORT", "0"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", url.as_str()),
        ("OTEL_TRACES_EXPORTER", "none"),
        ("OTEL_LOGS_EXPORTER", "none"),
    ]);
    let telemetry = Telemetry::start(&settings.telemetry).expect("it starts");
    assert!(telemetry.meter().is_some());
    let server = Server::start_with_telemetry(settings, telemetry)
        .await
        .expect("the server starts");
    let base = format!("http://{}", server.local_addr());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(server.serve(async {
        let _ = stopped.await;
    }));
    let answer = reqwest::get(format!("{base}/api/tests"))
        .await
        .expect("the server answers");
    assert_eq!(answer.status().as_u16(), 401);
    stop.send(()).expect("the server is running");
    serving
        .await
        .expect("the task ends")
        .expect("the server stops");
}

#[tokio::test]
async fn a_server_logs_the_settings_that_do_less_than_they_say() {
    let db = TestDb::new().await.expect("a test database");
    let collector = Collector::start();
    let test = telemetry(&collector, &[]);
    let mut settings = settings(&[
        ("FLAKERADAR_DATABASE_URL", db.url()),
        ("FLAKERADAR_PORT", "0"),
    ]);
    settings.telemetry.warnings = vec![
        TelemetryWarning::Unsupported("OTEL_PROPAGATORS".to_owned()),
        TelemetryWarning::DashboardWithoutTraces,
    ];
    let _server = Server::start_with_telemetry(settings, Telemetry::off())
        .await
        .expect("the server starts");
    let stdout = test.stdout();
    assert!(stdout.contains("OTEL_PROPAGATORS"), "{stdout}");
    assert!(stdout.contains("needs trace export"), "{stdout}");
}

#[tokio::test]
async fn a_logs_only_export_sends_logs_and_no_spans_or_metrics() {
    let collector = Collector::start();
    let test = telemetry(
        &collector,
        &[
            ("OTEL_TRACES_EXPORTER", "none"),
            ("OTEL_METRICS_EXPORTER", "none"),
        ],
    );
    assert!(test.telemetry().meter().is_none());
    tracing::warn!(
        name: "http.route.failed",
        target: "flakeradar::test",
        "only the log record leaves"
    );
    flushed(&test);
    assert!(collector.spans().is_empty());
    assert!(collector.metrics().is_empty());
    let logs = collector.logs();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].event_name, "http.route.failed");
    assert_eq!(logs[0].body, "only the log record leaves");
}
