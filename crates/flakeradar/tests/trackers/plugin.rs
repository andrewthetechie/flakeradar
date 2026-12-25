//! The HTTP plugin Tracker adapter against a contract stub.

// Rust guideline compliant 2026-07-21

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use flakeradar::settings::Secret;
use flakeradar::trackers::TrackerError;
use flakeradar::trackers::http::Http;
use flakeradar::trackers::plugin::{PluginApi, StateQuery};
use flakeradar::trackers::registry::{self, LoadedTracker};
use flakeradar::trackers::{CloseReason, CreateIssue, IssueOutcome, IssueRef, Tracker};
use flakeradar_core::model::EntityKind;
use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::tracker_write_keys::IdempotencyKey;
use flakeradar_db::trackers::{RepoAssignmentChoice, TrackerRow};
use flakeradar_test_support::{
    TEST_KEY, TestDb, make_execution, make_project, make_run, make_test_case, make_tracker,
    settings,
};
use sea_orm::{ConnectionTrait as _, DbBackend, Statement};
use serde_json::{Value as Json, json};
use tokio::io::AsyncWriteExt as _;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const TOKEN: &str = "plugin_adapter_secret_token";
const INVALID_TOKEN: &str = "flakeradar-check-invalid-token";

fn keys() -> flakeradar::totp_key::TotpKeys {
    settings(&[("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY)]).totp_keys
}

fn describe_body(max_state_batch: usize, max_body_chars: usize) -> Json {
    json!({
        "name": "Jira bridge",
        "contract_version": "1.4",
        "max_state_batch": max_state_batch,
        "max_body_chars": max_body_chars,
    })
}

async fn mount_describe(server: &MockServer, max_state_batch: usize, max_body_chars: usize) {
    Mock::given(method("GET"))
        .and(path("/v1/describe"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(describe_body(max_state_batch, max_body_chars)),
        )
        .mount(server)
        .await;
}

async fn mount_describe_unauthorized(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/v1/describe"))
        .and(header(
            "authorization",
            format!("Bearer {INVALID_TOKEN}").as_str(),
        ))
        .respond_with(ResponseTemplate::new(401).set_body_raw(
            problem_body(401, "Unauthorized", "bad token").to_string(),
            "application/problem+json",
        ))
        .mount(server)
        .await;
}

async fn plugin_row(db: &TestDb, server: &MockServer, name: &str) -> TrackerRow {
    let stored = make_tracker()
        .name(name)
        .kind("plugin")
        .address(&server.uri())
        .is_default(false)
        .credential(TOKEN)
        .create(db)
        .await;
    flakeradar_db::trackers::tracker_row(db.connection(), stored.id)
        .await
        .expect("reads")
        .expect("exists")
}

async fn loaded_row(db: &TestDb, row: TrackerRow) -> LoadedTracker {
    registry::load_one(
        db.connection(),
        &keys(),
        &Http::new().expect("http"),
        row.id,
    )
    .await
    .expect("loads")
    .expect("exists")
}

async fn loaded_plugin(db: &TestDb, server: &MockServer, name: &str) -> LoadedTracker {
    let row = plugin_row(db, server, name).await;
    loaded_row(db, row).await
}

fn issue_json(id: &str, key: &str, url: &str, state: &str, close_reason: &str) -> Json {
    json!({
        "id": id,
        "key": key,
        "url": url,
        "state": state,
        "close_reason": close_reason,
    })
}

fn sample_issue(id: &str) -> Json {
    issue_json(
        id,
        &format!("QA-{id}"),
        &format!("https://jira.example/browse/QA-{id}"),
        "open",
        "none",
    )
}

fn issue_ref(id: &str) -> IssueRef {
    IssueRef {
        tracker_id: 0,
        destination: "QA".to_owned(),
        issue_id: id.to_owned(),
        key: format!("QA-{id}"),
        url: format!("https://jira.example/browse/QA-{id}"),
    }
}

fn create_req<'a>() -> CreateIssue<'a> {
    CreateIssue {
        destination: "QA",
        title: "Flaky test",
        body: "Body",
        label: "flakeradar",
    }
}

fn request_header<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    let value = request.headers.get(name)?;
    value.to_str().ok()
}

#[tokio::test]
async fn registry_builds_a_plugin_client_and_caches_its_description() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    mount_describe(&server, 3, 500).await;
    mount_describe_unauthorized(&server).await;
    let row = plugin_row(&db, &server, "Jira").await;
    let loaded = registry::load_one(
        db.connection(),
        &keys(),
        &Http::new().expect("http"),
        row.id,
    )
    .await
    .expect("loads")
    .expect("exists");
    assert_eq!(loaded.state, registry::TrackerState::Ready);
    let client = loaded.ready().expect("ready");
    assert_eq!(client.name(), "Jira");
    assert_eq!(client.kind(), TrackerKind::Plugin);
    assert_eq!(client.limits().title_max_chars, 512);
    assert_eq!(client.limits().body_max_chars, 65_536);
    assert_eq!(client.limits().state_batch, 1000);
    assert!(client.requires_idempotency_key());
    assert_eq!(
        client.check_connection().await.expect("describe passes"),
        "Connected to Jira bridge (contract 1.4)"
    );
    assert_eq!(
        client.check_connection().await.expect("cached describe"),
        "Connected to Jira bridge (contract 1.4)"
    );
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 3, "one describe and two bad-token checks");
    assert_eq!(
        requests
            .iter()
            .filter(|request| request_header(request, "authorization")
                == Some(format!("Bearer {TOKEN}").as_str()))
            .count(),
        1,
        "describe is cached after its first answer"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request_header(request, "authorization")
                == Some(format!("Bearer {INVALID_TOKEN}").as_str()))
            .count(),
        2,
        "every connection check proves a wrong token is refused"
    );
    assert!(!format!("{loaded:?}").contains(TOKEN));
}

#[tokio::test]
async fn check_connection_refuses_a_plugin_that_accepts_any_token() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/describe"))
        .respond_with(ResponseTemplate::new(200).set_body_json(describe_body(10, 100)))
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "AcceptsAny").await;
    let error = loaded
        .ready()
        .expect("ready")
        .check_connection()
        .await
        .expect_err("a plugin that accepts any token is refused");
    assert_eq!(error.verdict, flakeradar::trackers::Verdict::Other);
    assert!(
        error.detail.contains("expected 401 for a bad Bearer"),
        "{}",
        error.detail
    );
    assert!(error.detail.contains("got 200"), "{}", error.detail);
}

#[tokio::test]
async fn plugin_description_contract_failures_are_reported() {
    let db = TestDb::new().await.expect("a test database");
    for (index, body) in [
        json!({"name": "", "contract_version": "1.0", "max_state_batch": 1, "max_body_chars": 1}),
        json!({"name": "x".repeat(101), "contract_version": "1.0", "max_state_batch": 1, "max_body_chars": 1}),
        json!({"name": "P", "contract_version": "2.0", "max_state_batch": 1, "max_body_chars": 1}),
        json!({"name": "P", "contract_version": "1.x", "max_state_batch": 1, "max_body_chars": 1}),
        json!({"name": "P", "contract_version": "1.", "max_state_batch": 1, "max_body_chars": 1}),
        json!({"name": "P", "contract_version": "1.0.0", "max_state_batch": 1, "max_body_chars": 1}),
        json!({"name": "P", "contract_version": "1", "max_state_batch": 0, "max_body_chars": 1}),
        json!({"name": "P", "contract_version": "1", "max_state_batch": 1001, "max_body_chars": 1}),
        json!({"name": "P", "contract_version": "1", "max_state_batch": 1, "max_body_chars": 0}),
        json!({"name": "P", "contract_version": "1", "max_state_batch": 1, "max_body_chars": 65_537}),
    ]
    .into_iter()
    .enumerate()
    {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/describe"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let loaded = loaded_plugin(&db, &server, &format!("BadDescribe{index}")).await;
        let error = loaded
            .ready()
            .expect("ready")
            .check_connection()
            .await
            .expect_err("an invalid description is refused");
        assert_eq!(error.verdict, flakeradar::trackers::Verdict::Other);
        assert!(
            error.detail.contains("invalid describe"),
            "{}",
            error.detail
        );
    }
}

#[tokio::test]
async fn create_issue_shortens_the_body_and_sends_the_key() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    mount_describe(&server, 4, 40).await;
    Mock::given(method("POST"))
        .and(path("/v1/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(issue_json(
            "100",
            "QA-1",
            "https://jira.example/browse/QA-1",
            "open",
            "none",
        )))
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "Create").await;
    let client = loaded.ready().expect("ready");
    let key = IdempotencyKey::from_wire("fixed-key-1").expect("a valid key");
    let long = format!("Heading\n\n```\n{}\n```\nTail", "é".repeat(120));
    let created = client
        .create_issue_with_key(
            CreateIssue {
                destination: "QA",
                title: "Title",
                body: &long,
                label: "flakeradar",
            },
            &key,
        )
        .await
        .expect("create succeeds");
    assert_eq!(created.issue_id, "100");
    assert_eq!(created.key, "QA-1");
    assert_eq!(created.url, "https://jira.example/browse/QA-1");
    let plain = client
        .create_issue(create_req())
        .await
        .expect("plain create succeeds");
    assert_eq!(plain.issue_id, "100");
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 3, "one describe and two creates");
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.url.path() == "/v1/describe")
            .count(),
        1,
        "describe is cached across creates"
    );
    let first = &requests[1];
    assert_eq!(
        request_header(first, "idempotency-key"),
        Some("fixed-key-1")
    );
    assert_eq!(
        request_header(first, "content-type"),
        Some("application/json")
    );
    let body: Json = serde_json::from_slice(&first.body).expect("JSON body");
    assert_eq!(body["destination"], json!("QA"));
    assert_eq!(body["title"], json!("Title"));
    assert_eq!(body["label"], json!("flakeradar"));
    let sent = body["body"].as_str().expect("a body");
    assert!(sent.chars().count() <= 40, "{sent}");
    assert!(sent.contains("Heading"), "{sent}");
    let second_key =
        request_header(&requests[2], "idempotency-key").expect("plain create sends a key");
    assert_ne!(second_key, "fixed-key-1");
    assert!(IdempotencyKey::from_wire(second_key).is_some());
}

#[tokio::test]
async fn create_issue_shortens_the_title_to_the_contract_limit() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    mount_describe(&server, 4, 100).await;
    Mock::given(method("POST"))
        .and(path("/v1/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(issue_json(
            "100",
            "QA-1",
            "https://jira.example/browse/QA-1",
            "open",
            "none",
        )))
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "LongTitle").await;
    let client = loaded.ready().expect("ready");
    assert_eq!(client.limits().title_max_chars, 512);
    let title = "é".repeat(600);
    client
        .create_issue(CreateIssue {
            destination: "QA",
            title: &title,
            body: "Body",
            label: "flakeradar",
        })
        .await
        .expect("create succeeds");
    let requests = server.received_requests().await.expect("record");
    let create = requests
        .iter()
        .find(|request| request.url.path() == "/v1/issues")
        .expect("a create request");
    let body: Json = serde_json::from_slice(&create.body).expect("JSON body");
    let sent = body["title"].as_str().expect("a title");
    assert_eq!(sent.chars().count(), 512);
    assert_eq!(sent, "é".repeat(512));
}

#[tokio::test]
async fn comment_shortens_the_body_to_the_plugin_limit() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    mount_describe(&server, 4, 40).await;
    Mock::given(method("POST"))
        .and(path("/v1/issues/comment"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "LongComment").await;
    let client = loaded.ready().expect("ready");
    let issue = issue_ref("12");
    let key = IdempotencyKey::from_wire("long-comment-key").expect("a key");
    let long = "é".repeat(120);
    client
        .comment_with_key(&issue, &long, &key)
        .await
        .expect("comment succeeds");
    let requests = server.received_requests().await.expect("record");
    let comment = requests
        .iter()
        .find(|request| request.url.path() == "/v1/issues/comment")
        .expect("a comment request");
    let body: Json = serde_json::from_slice(&comment.body).expect("JSON body");
    let sent = body["body"].as_str().expect("a comment body");
    assert!(sent.chars().count() <= 40, "{}", sent.chars().count());
    assert_eq!(sent, "é".repeat(40));
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test stages a hostile Report, files an issue and posts a fixed note"
)]
async fn hostile_report_text_reaches_plugin_requests_harmless() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    mount_describe(&server, 4, 8_000).await;
    let url = "https://jira.example/browse/QA-7";
    Mock::given(method("POST"))
        .and(path("/v1/issues"))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(issue_json("7", "QA-7", url, "open", "none")),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/issues/comment"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    plugin_tracker_id(&db, &server.uri(), "Hostile").await;
    let project = make_project()
        .repo("acme/app")
        .project("backend")
        .create(&db)
        .await;
    let test = make_test_case(&project)
        .suite("unit")
        .classname("tests.test_cart")
        .name("test_total @octocat\n/close ```")
        .flakiness_score(0.5)
        .confirmed_flake_count(2)
        .file("tests/test_cart.py")
        .line(12)
        .create(&db)
        .await;
    let run = make_run(&project)
        .commit_sha("abcdef1234567890")
        .branch("main")
        .create(&db)
        .await;
    make_execution(&test, &run)
        .status("failed")
        .message("boom")
        .details("Traceback:\n```\n/close @octocat\n```")
        .create(&db)
        .await;
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE repos SET default_branch = $1 WHERE name = $2",
            [
                sea_orm::Value::from("main\n/close @octocat"),
                sea_orm::Value::from("acme/app"),
            ],
        ))
        .await
        .expect("the default branch writes");
    let settings = crate::support::gh_settings(&[]);
    let loaded = loaded_plugins(&db).await;
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();

    let filed = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test.id],
        &settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(filed.linked.into_iter().collect::<Vec<_>>(), vec![test.id]);

    let requests = server.received_requests().await.expect("record");
    let create = requests
        .iter()
        .find(|request| request.url.path() == "/v1/issues")
        .expect("a create request");
    let body: Json = serde_json::from_slice(&create.body).expect("JSON body");
    let title = body["title"].as_str().expect("a title");
    let issue_body = body["body"].as_str().expect("a body");
    crate::shared::assert_harmless("Plugin", "title", title);
    crate::shared::assert_harmless("Plugin", "body", issue_body);
    assert!(
        issue_body.contains("````"),
        "the fence outgrows the report's backticks"
    );

    db.connection()
        .execute_unprepared(&format!(
            "UPDATE test_cases SET clean_streak = 5 WHERE id = {}",
            test.id
        ))
        .await
        .expect("the clean streak writes");
    let note_settings = crate::support::fixed_settings(&[]);
    let _ = flakeradar::trackers::notes::note_fixed_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test.id],
        &note_settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    let requests = server.received_requests().await.expect("record");
    let comment = requests
        .iter()
        .find(|request| request.url.path() == "/v1/issues/comment")
        .expect("a comment request");
    let body: Json = serde_json::from_slice(&comment.body).expect("JSON body");
    crate::shared::assert_harmless(
        "Plugin",
        "note",
        body["body"].as_str().expect("a comment body"),
    );
    assert!(
        stored_link(&db, test.id)
            .await
            .expect("the link stays")
            .fixed_noted_at
            .is_some(),
        "the fixed note is stamped"
    );
}

#[tokio::test]
async fn a_write_redirect_names_the_location_host_and_is_not_followed() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    mount_describe(&server, 4, 100).await;
    Mock::given(method("POST"))
        .and(path("/v1/issues"))
        .respond_with(
            ResponseTemplate::new(301).insert_header("location", "https://redirect.example/final"),
        )
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "WriteRedirect").await;
    let error = loaded
        .ready()
        .expect("ready")
        .create_issue(create_req())
        .await
        .expect_err("a write redirect is not followed");
    assert_eq!(error.status, Some(301));
    assert_eq!(error.verdict, flakeradar::trackers::Verdict::Other);
    assert!(
        error.detail.contains("plugin answered 301 on create issue"),
        "{}",
        error.detail
    );
    assert!(
        error.detail.contains("redirect.example"),
        "{}",
        error.detail
    );
    assert!(
        error.detail.contains("Set the address to the final URL."),
        "{}",
        error.detail
    );
    let requests = server.received_requests().await.expect("record");
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.url.path() == "/v1/issues")
            .count(),
        1
    );
}

#[tokio::test]
async fn a_write_redirect_without_a_location_still_gives_the_hint() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    mount_describe(&server, 4, 100).await;
    Mock::given(method("POST"))
        .and(path("/v1/issues"))
        .respond_with(ResponseTemplate::new(302))
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "WriteRedirectNoLocation").await;
    let error = loaded
        .ready()
        .expect("ready")
        .create_issue(create_req())
        .await
        .expect_err("a write redirect is not followed");
    assert_eq!(error.status, Some(302));
    assert!(
        error
            .detail
            .contains("the write redirected. Set the address to the final URL."),
        "{}",
        error.detail
    );
}

#[tokio::test]
async fn comment_close_and_reopen_send_the_contract_requests() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    mount_describe(&server, 1, 10).await;
    Mock::given(method("POST"))
        .and(path("/v1/issues/comment"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/issues/close"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/issues/reopen"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "Operations").await;
    let client = loaded.ready().expect("ready");
    let issue = issue_ref("12");
    let key = IdempotencyKey::from_wire("comment-key").expect("a key");
    client
        .comment_with_key(&issue, "Note body", &key)
        .await
        .expect("comment succeeds");
    client
        .comment(&issue, "Plain note")
        .await
        .expect("plain comment succeeds");
    for reason in [
        CloseReason::Completed,
        CloseReason::Declined,
        CloseReason::NoReason,
    ] {
        client.close(&issue, reason).await.expect("close succeeds");
    }
    client.reopen(&issue).await.expect("reopen succeeds");
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 7, "one describe and six operations");
    assert_eq!(requests[0].url.path(), "/v1/describe");
    let first_comment: Json = serde_json::from_slice(&requests[1].body).expect("JSON");
    assert_eq!(
        first_comment,
        json!({"destination": "QA", "id": "12", "body": "Note body"})
    );
    assert_eq!(
        request_header(&requests[1], "idempotency-key"),
        Some("comment-key")
    );
    let plain_key =
        request_header(&requests[2], "idempotency-key").expect("plain comment sends a key");
    assert_ne!(plain_key, "comment-key");
    assert!(IdempotencyKey::from_wire(plain_key).is_some());
    for (request, reason) in requests[3..6].iter().zip(["completed", "declined", "none"]) {
        let body: Json = serde_json::from_slice(&request.body).expect("JSON");
        assert_eq!(
            body,
            json!({"destination": "QA", "id": "12", "reason": reason})
        );
        assert_eq!(request.url.path(), "/v1/issues/close");
    }
    let reopen: Json = serde_json::from_slice(&requests[6].body).expect("JSON");
    assert_eq!(reopen, json!({"destination": "QA", "id": "12"}));
    assert_eq!(requests[6].url.path(), "/v1/issues/reopen");
}

#[derive(Clone)]
struct StatesResponder {
    batches: Arc<Mutex<Vec<usize>>>,
}

impl Respond for StatesResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Json = serde_json::from_slice(&request.body).expect("JSON");
        let queries = body
            .get("issues")
            .and_then(Json::as_array)
            .expect("issues array");
        self.batches
            .lock()
            .expect("batches lock")
            .push(queries.len());
        let mut results = Vec::new();
        for query in queries {
            let destination = query
                .get("destination")
                .and_then(Json::as_str)
                .expect("destination");
            let id = query.get("id").and_then(Json::as_str).expect("id");
            let result = match id {
                "1" => {
                    json!({"destination": destination, "id": id, "outcome": "found", "issue": sample_issue("1")})
                }
                "2" => {
                    json!({"destination": destination, "id": id, "outcome": "found", "issue": issue_json("2", "QA-2", "https://jira.example/browse/QA-2", "closed", "completed")})
                }
                "3" => {
                    json!({"destination": destination, "id": id, "outcome": "found", "issue": issue_json("3", "QA-3", "https://jira.example/browse/QA-3", "closed", "declined")})
                }
                "4" => {
                    json!({"destination": destination, "id": id, "outcome": "found", "issue": issue_json("4", "QA-4", "https://jira.example/browse/QA-4", "closed", "none")})
                }
                "6" => {
                    json!({"destination": destination, "id": id, "outcome": "moved", "moved_to": "ENG", "issue": issue_json("6", "ENG-6", "https://jira.example/browse/ENG-6", "open", "none")})
                }
                "7" => {
                    json!({"destination": destination, "id": id, "outcome": "moved", "moved_to": "ENG", "issue": null})
                }
                _ => json!({"destination": destination, "id": id, "outcome": "not_found"}),
            };
            results.push(result);
        }
        ResponseTemplate::new(200).set_body_json(json!({"results": results}))
    }
}

#[tokio::test]
async fn read_states_chunks_and_maps_every_outcome() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    mount_describe(&server, 2, 100).await;
    let batches = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(path("/v1/issues/states"))
        .respond_with(StatesResponder {
            batches: Arc::clone(&batches),
        })
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "States").await;
    let client = loaded.ready().expect("ready");
    assert!(
        client
            .read_states(&[])
            .await
            .expect("an empty read")
            .is_empty(),
        "an empty read answers no outcomes"
    );
    assert_eq!(server.received_requests().await.expect("record").len(), 0);
    let issues: Vec<IssueRef> = ["1", "2", "3", "4", "5", "6", "7"]
        .iter()
        .map(|id| issue_ref(id))
        .collect();
    let outcomes = client.read_states(&issues).await.expect("states read");
    assert_eq!(outcomes.len(), 7);
    match &outcomes[0] {
        IssueOutcome::Open(found) => {
            assert_eq!(found.issue_id, "1");
            assert_eq!(found.destination, "QA");
            assert_eq!(found.state, IssueState::Open);
            assert_eq!(found.close_reason, CloseReason::NoReason);
        }
        other => panic!("expected open, got {other:?}"),
    }
    match &outcomes[1] {
        IssueOutcome::Closed { issue, reason } => {
            assert_eq!(reason, &CloseReason::Completed);
            assert_eq!(issue.state, IssueState::Open);
        }
        other => panic!("expected completed close, got {other:?}"),
    }
    match &outcomes[2] {
        IssueOutcome::Closed { issue, reason } => {
            assert_eq!(reason, &CloseReason::Declined);
            assert_eq!(issue.state, IssueState::Declined);
        }
        other => panic!("expected declined close, got {other:?}"),
    }
    match &outcomes[3] {
        IssueOutcome::Closed { issue, reason } => {
            assert_eq!(reason, &CloseReason::NoReason);
            assert_eq!(issue.state, IssueState::Open);
        }
        other => panic!("expected no-reason close, got {other:?}"),
    }
    assert_eq!(
        outcomes[4],
        IssueOutcome::NotFound {
            destination_readable: true
        }
    );
    match &outcomes[5] {
        IssueOutcome::Moved {
            to,
            readable: Some(found),
        } => {
            assert_eq!(to, "ENG");
            assert_eq!(found.destination, "ENG");
            assert_eq!(found.issue_id, "6");
            assert_eq!(found.url, "https://jira.example/browse/ENG-6");
        }
        other => panic!("expected moved readable, got {other:?}"),
    }
    assert_eq!(
        outcomes[6],
        IssueOutcome::Moved {
            to: "ENG".to_owned(),
            readable: None,
        }
    );
    assert_eq!(*batches.lock().expect("lock"), vec![2, 2, 2, 1]);
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 5, "one describe and four state batches");
    assert_eq!(requests[0].url.path(), "/v1/describe");
}

#[derive(Clone)]
struct FindResponder;

impl Respond for FindResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Json = serde_json::from_slice(&request.body).expect("JSON");
        if body.get("key") == Some(&json!("missing")) {
            ResponseTemplate::new(404).set_body_json(json!({
                "type": "about:blank",
                "title": "Not Found",
                "status": 404,
                "detail": "no issue"
            }))
        } else {
            ResponseTemplate::new(200).set_body_json(issue_json(
                "12",
                "QA-12",
                "https://jira.example/browse/QA-12",
                "closed",
                "declined",
            ))
        }
    }
}

#[tokio::test]
async fn find_issue_maps_found_and_missing_answers() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/issues/find"))
        .respond_with(FindResponder)
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "Find").await;
    let client = loaded.ready().expect("ready");
    let found = client
        .find_issue("QA", Some("QA-12"), None)
        .await
        .expect("find succeeds");
    assert_eq!(found.issue_id, "12");
    assert_eq!(found.key, "QA-12");
    assert_eq!(found.destination, "QA");
    assert_eq!(found.state, IssueState::Declined);
    assert_eq!(found.close_reason, CloseReason::Declined);
    let by_url = client
        .find_issue(
            "QA",
            Some("ignored-key"),
            Some("https://jira.example/browse/QA-12"),
        )
        .await
        .expect("url find succeeds");
    assert_eq!(by_url.issue_id, "12");
    let missing = client
        .find_issue("QA", Some("missing"), None)
        .await
        .expect_err("a missing issue is refused");
    assert_eq!(missing.verdict, flakeradar::trackers::Verdict::NotFound);
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 3);
    let first: Json = serde_json::from_slice(&requests[0].body).expect("JSON");
    assert_eq!(first, json!({"destination": "QA", "key": "QA-12"}));
    let second: Json = serde_json::from_slice(&requests[1].body).expect("JSON");
    assert_eq!(
        second,
        json!({"destination": "QA", "url": "https://jira.example/browse/QA-12"})
    );
}

#[tokio::test]
async fn status_answers_map_to_the_shared_verdicts_and_scrub_the_token() {
    use flakeradar::trackers::Verdict;

    let db = TestDb::new().await.expect("a test database");
    for (index, (status, verdict, retry_after)) in [
        (401, Verdict::Unauthorized, None),
        (403, Verdict::RepoDenied, None),
        (404, Verdict::NotFound, None),
        (410, Verdict::Gone, None),
        (429, Verdict::RateLimited, Some(60)),
        (409, Verdict::Other, Some(5)),
        (422, Verdict::Other, None),
        (500, Verdict::Other, None),
        (400, Verdict::Other, None),
    ]
    .into_iter()
    .enumerate()
    {
        let server = MockServer::start().await;
        mount_describe(&server, 2, 100).await;
        let mut answer = ResponseTemplate::new(status).set_body_json(json!({
            "type": "about:blank",
            "title": "Refused\nforged",
            "status": status,
            "detail": format!("bad {TOKEN}\nforged\u{1b}[31m")
        }));
        if status == 429 {
            answer = answer.insert_header("retry-after", "60");
        }
        if status == 409 {
            answer = answer.insert_header("retry-after", "5");
        }
        Mock::given(method("POST"))
            .and(path("/v1/issues"))
            .respond_with(answer)
            .mount(&server)
            .await;
        let loaded = loaded_plugin(&db, &server, &format!("Status{index}{status}")).await;
        let error = loaded
            .ready()
            .expect("ready")
            .create_issue(create_req())
            .await
            .expect_err("a refusal is an error");
        assert_eq!(error.verdict, verdict, "{status}: {error:?}");
        assert_eq!(error.status, Some(status));
        assert_eq!(
            error.retry_after,
            retry_after.map(std::time::Duration::from_secs),
            "{status}"
        );
        assert!(
            error
                .detail
                .contains(&format!("plugin answered {status} on create issue:")),
            "{}",
            error.detail
        );
        assert!(!error.detail.contains(TOKEN), "{}", error.detail);
        assert!(error.detail.contains("***"), "{}", error.detail);
        assert!(
            !error.detail.chars().any(char::is_control),
            "{}",
            error.detail
        );
    }

    let server = MockServer::start().await;
    mount_describe(&server, 2, 100).await;
    let odd_header = reqwest::header::HeaderValue::from_bytes(&[0xc3, 0xa9])
        .expect("a non-ASCII header value is accepted by the HTTP types");
    Mock::given(method("POST"))
        .and(path("/v1/issues"))
        .respond_with(
            ResponseTemplate::new(429)
                .set_body_json(problem_body(429, "Throttled", "slow down"))
                .insert_header("retry-after", odd_header),
        )
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "BadRetryAfter").await;
    let error = loaded
        .ready()
        .expect("ready")
        .create_issue(create_req())
        .await
        .expect_err("a rate limit is an error");
    assert_eq!(error.verdict, Verdict::RateLimited);
    assert_eq!(error.retry_after, None);
}

#[tokio::test]
async fn transport_redirect_and_malformed_answers_fail_as_documented() {
    use flakeradar::trackers::Verdict;

    let db = TestDb::new().await.expect("a test database");
    let dead = TrackerRow {
        id: 900,
        name: "Dead".to_owned(),
        kind: TrackerKind::Plugin,
        address: "http://127.0.0.1:1".to_owned(),
        issue_label: "flakeradar".to_owned(),
        declined_label: "wontfix".to_owned(),
        default_destination: None,
        enabled: true,
        is_default: false,
        last_success_at: None,
        last_error_at: None,
        last_error: None,
    };
    let dead_client = flakeradar::trackers::plugin::PluginTracker::new(
        dead,
        Secret::new(TOKEN),
        Http::new().expect("http"),
    );
    let debug = format!("{dead_client:?}");
    assert!(debug.contains("PluginTracker"), "{debug}");
    assert!(!debug.contains(TOKEN), "{debug}");
    let error = dead_client
        .create_issue(create_req())
        .await
        .expect_err("a dead server is unreachable");
    assert_eq!(error.verdict, Verdict::Unreachable);
    assert_eq!(error.status, None);
    assert!(
        error.detail.contains("plugin request failed"),
        "{}",
        error.detail
    );
    assert!(!error.detail.contains(TOKEN), "{}", error.detail);

    let other = MockServer::start().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/describe"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/final", other.uri()).as_str()),
        )
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "Redirect").await;
    let error = loaded
        .ready()
        .expect("ready")
        .check_connection()
        .await
        .expect_err("a cross-origin redirect stops");
    assert_eq!(error.verdict, Verdict::Other);
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );
    assert!(!error.detail.contains(TOKEN), "{}", error.detail);
    assert!(other.received_requests().await.expect("record").is_empty());

    for (index, (body, needle)) in [
        ("not json".to_owned(), "invalid create issue body"),
        (
            issue_json("1", "QA-1", "https://jira.example/browse/QA-1", "open", "completed").to_string(),
            "an open issue has close_reason other than none",
        ),
        (
            issue_json("", "QA-1", "https://jira.example/browse/QA-1", "open", "none").to_string(),
            "id breaks the contract",
        ),
        (
            issue_json("1", "QA-1", "ftp://jira.example/QA-1", "open", "none").to_string(),
            "url must be http or https",
        ),
        (
            json!({"id": "1", "key": "QA-1", "url": "https://jira.example/1", "state": "open", "close_reason": "none", "status_name": "bad\u{1}"}).to_string(),
            "status_name breaks the contract",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let server = MockServer::start().await;
        mount_describe(&server, 2, 100).await;
        Mock::given(method("POST"))
            .and(path("/v1/issues"))
            .respond_with(ResponseTemplate::new(201).set_body_string(body))
            .mount(&server)
            .await;
        let loaded = loaded_plugin(&db, &server, &format!("Malformed{index}")).await;
        let error = loaded
            .ready()
            .expect("ready")
            .create_issue(create_req())
            .await
            .expect_err("a malformed answer is refused");
        assert_eq!(error.verdict, Verdict::Other);
        assert!(error.detail.contains(needle), "{}", error.detail);
        assert!(!error.detail.contains(TOKEN), "{}", error.detail);
    }
}

struct SequenceResponder {
    responses: Mutex<VecDeque<ResponseTemplate>>,
}

impl Respond for SequenceResponder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.responses
            .lock()
            .expect("sequence lock")
            .pop_front()
            .expect("a queued response")
    }
}

#[tokio::test]
async fn malformed_state_batches_are_refused() {
    let db = TestDb::new().await.expect("a test database");
    let query = issue_ref("1");
    let valid_query = json!({"destination": "QA", "id": "1"});
    let cases = [
        json!({"results": []}),
        json!({"results": [
            {"destination": "QA", "id": "2", "outcome": "found", "issue": sample_issue("1")}
        ]}),
        json!({"results": [
            {"destination": "ENG", "id": "1", "outcome": "found", "issue": sample_issue("1")}
        ]}),
        json!({"results": [{"destination": "QA", "id": "1", "outcome": "bogus"}]}),
        json!({"results": [{"destination": "QA", "id": "1", "outcome": "found"}]}),
        json!({"results": [
            {"destination": "QA", "id": "1", "outcome": "not_found", "issue": sample_issue("1")}
        ]}),
        json!({"results": [
            {"destination": "QA", "id": "1", "outcome": "not_found", "moved_to": "ENG"}
        ]}),
        json!({"results": [
            {"destination": "QA", "id": "1", "outcome": "moved", "issue": null}
        ]}),
        json!({"results": [
            {"destination": "QA", "id": "1", "outcome": "moved", "moved_to": "", "issue": null}
        ]}),
        json!({"results": [
            {"destination": "QA", "id": "1", "outcome": "moved", "moved_to": "ENG", "issue": issue_json("1", "X-1", "https://x.example/1", "open", "declined")}
        ]}),
        json!({"results": [
            {"destination": "QA", "id": "1", "outcome": "found", "issue": sample_issue("2")}
        ]}),
        json!({"results": [
            {"destination": "QA", "id": "1", "outcome": "moved", "moved_to": "ENG", "issue": sample_issue("2")}
        ]}),
    ];
    let responses: Vec<ResponseTemplate> = cases
        .iter()
        .map(|body| ResponseTemplate::new(200).set_body_json(body.clone()))
        .collect();
    let server = MockServer::start().await;
    mount_describe(&server, 2, 100).await;
    Mock::given(method("POST"))
        .and(path("/v1/issues/states"))
        .respond_with(SequenceResponder {
            responses: Mutex::new(responses.into()),
        })
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "BadStates").await;
    let client = loaded.ready().expect("ready");
    for case in 0..cases.len() {
        let error = client
            .read_states(std::slice::from_ref(&query))
            .await
            .expect_err(&format!("case {case} is refused"));
        assert_eq!(error.verdict, flakeradar::trackers::Verdict::Other);
        assert!(
            error.detail.contains("invalid read states"),
            "case {case}: {}",
            error.detail
        );
    }
    let requests = server.received_requests().await.expect("record");
    let states_requests: Vec<&Request> = requests
        .iter()
        .filter(|request| request.url.path() == "/v1/issues/states")
        .collect();
    assert_eq!(states_requests.len(), cases.len());
    for request in states_requests {
        let body: Json = serde_json::from_slice(&request.body).expect("JSON");
        assert_eq!(body, json!({"issues": [valid_query]}));
    }
}

#[tokio::test]
async fn plugin_api_rejects_find_without_exactly_one_selector() {
    let api = PluginApi::new(
        "http://127.0.0.1:1",
        Secret::new(TOKEN),
        Http::new().expect("http"),
    );
    for (key, url) in [
        (None, None),
        (Some("QA-1"), Some("https://jira.example/QA-1")),
    ] {
        let error = api
            .find_issue("QA", key, url)
            .await
            .expect_err("one selector is required");
        assert_eq!(error.detail, "find needs exactly one of key or url");
    }
}

/// Records one request the raw plugin received.
#[derive(Clone)]
struct SeenRequest {
    path: String,
    key: Option<String>,
    body: Json,
}

struct RawState {
    next_id: i32,
    creates: HashMap<String, Json>,
    create_count: usize,
    comments: HashSet<String>,
    requests: Vec<SeenRequest>,
    drop_create: bool,
    drop_comment: bool,
    fail_describe: bool,
    fail_create: Option<u16>,
    fail_comment: Option<u16>,
}

impl RawState {
    fn new() -> Self {
        Self {
            next_id: 1,
            creates: HashMap::new(),
            create_count: 0,
            comments: HashSet::new(),
            requests: Vec::new(),
            drop_create: false,
            drop_comment: false,
            fail_describe: false,
            fail_create: None,
            fail_comment: None,
        }
    }
}

/// A small stateful plugin over a loopback socket that can drop an answer after
/// storing its accepted write.
struct RawPlugin {
    base: String,
    state: Arc<Mutex<RawState>>,
    task: tokio::task::JoinHandle<()>,
}

impl RawPlugin {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("the raw plugin binds");
        let address = listener.local_addr().expect("the raw plugin address");
        let state = Arc::new(Mutex::new(RawState::new()));
        let served = Arc::clone(&state);
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let state = Arc::clone(&served);
                tokio::spawn(async move {
                    handle_raw_request(&mut socket, &state).await;
                });
            }
        });
        Self {
            base: format!("http://{address}"),
            state,
            task,
        }
    }

    fn set_drop_create(&self) {
        self.state.lock().expect("raw state").drop_create = true;
    }

    fn set_drop_comment(&self) {
        self.state.lock().expect("raw state").drop_comment = true;
    }

    fn fail_next_describe(&self) {
        self.state.lock().expect("raw state").fail_describe = true;
    }

    fn fail_next_create(&self, status: u16) {
        self.state.lock().expect("raw state").fail_create = Some(status);
    }

    fn fail_next_comment(&self, status: u16) {
        self.state.lock().expect("raw state").fail_comment = Some(status);
    }

    fn requests_to(&self, path: &str) -> Vec<SeenRequest> {
        self.state
            .lock()
            .expect("raw state")
            .requests
            .iter()
            .filter(|request| request.path == path)
            .cloned()
            .collect()
    }

    fn create_count(&self) -> usize {
        self.state.lock().expect("raw state").create_count
    }

    fn comment_count(&self) -> usize {
        self.state.lock().expect("raw state").comments.len()
    }
}

impl Drop for RawPlugin {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn read_raw_request(
    socket: &mut tokio::net::TcpStream,
) -> Option<(String, String, HashMap<String, String>, Vec<u8>)> {
    use tokio::io::AsyncReadExt as _;

    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(chunk.get(..read).unwrap_or_default());
        if let Some(head_end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let head =
                String::from_utf8_lossy(buffer.get(..head_end).unwrap_or_default()).into_owned();
            let mut lines = head.split("\r\n");
            let mut first = lines.next()?.split_whitespace();
            let method = first.next()?.to_owned();
            let path = first.next()?.to_owned();
            let mut headers = HashMap::new();
            for line in lines {
                if let Some((name, value)) = line.split_once(':') {
                    headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
                }
            }
            let length = headers
                .get("content-length")
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            let body_start = head_end + 4;
            while buffer.len() < body_start + length {
                let read = socket.read(&mut chunk).await.ok()?;
                if read == 0 {
                    break;
                }
                buffer.extend_from_slice(chunk.get(..read).unwrap_or_default());
            }
            let body = buffer
                .get(body_start..(body_start + length).min(buffer.len()))
                .unwrap_or_default()
                .to_vec();
            return Some((method, path, headers, body));
        }
    }
}

async fn respond_raw(
    socket: &mut tokio::net::TcpStream,
    status: u16,
    reason: &str,
    content_type: Option<&str>,
    body: &str,
) {
    let content_type =
        content_type.map_or_else(String::new, |value| format!("Content-Type: {value}\r\n"));
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\n{content_type}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = socket.write_all(head.as_bytes()).await;
    let _ = socket.write_all(body.as_bytes()).await;
    let _ = socket.shutdown().await;
}

async fn raw_missing_key(socket: &mut tokio::net::TcpStream) {
    respond_raw(
        socket,
        400,
        "Bad Request",
        Some("application/problem+json"),
        &json!({
            "type": "about:blank",
            "title": "Bad Request",
            "status": 400,
            "detail": "missing key"
        })
        .to_string(),
    )
    .await;
}

async fn raw_create(
    socket: &mut tokio::net::TcpStream,
    key: Option<String>,
    state: &Arc<Mutex<RawState>>,
) {
    let Some(key) = key else {
        raw_missing_key(socket).await;
        return;
    };
    let fail = {
        let mut guard = state.lock().expect("raw state");
        guard.fail_create.take()
    };
    if let Some(status) = fail {
        respond_raw(
            socket,
            status,
            "Refused",
            Some("application/problem+json"),
            &problem_body(status, "Refused", "the plugin refused the write").to_string(),
        )
        .await;
        return;
    }
    let (issue, drop_it) = {
        let mut guard = state.lock().expect("raw state");
        let issue = if let Some(issue) = guard.creates.get(&key).cloned() {
            issue
        } else {
            let id = guard.next_id;
            guard.next_id += 1;
            guard.create_count += 1;
            let issue = issue_json(
                &id.to_string(),
                &format!("QA-{id}"),
                &format!("https://jira.example/browse/QA-{id}"),
                "open",
                "none",
            );
            guard.creates.insert(key, issue.clone());
            issue
        };
        let drop_it = guard.drop_create;
        guard.drop_create = false;
        (issue, drop_it)
    };
    if drop_it {
        let _ = socket.shutdown().await;
        return;
    }
    respond_raw(
        socket,
        201,
        "Created",
        Some("application/json"),
        &issue.to_string(),
    )
    .await;
}

async fn raw_comment(
    socket: &mut tokio::net::TcpStream,
    key: Option<String>,
    state: &Arc<Mutex<RawState>>,
) {
    let Some(key) = key else {
        raw_missing_key(socket).await;
        return;
    };
    let fail = {
        let mut guard = state.lock().expect("raw state");
        guard.fail_comment.take()
    };
    if let Some(status) = fail {
        respond_raw(
            socket,
            status,
            "Refused",
            Some("application/problem+json"),
            &problem_body(status, "Refused", "the plugin refused the write").to_string(),
        )
        .await;
        return;
    }
    let drop_it = {
        let mut guard = state.lock().expect("raw state");
        let first = !guard.comments.contains(&key);
        if first {
            guard.comments.insert(key);
        }
        let drop_it = first && guard.drop_comment;
        guard.drop_comment = false;
        drop_it
    };
    if drop_it {
        let _ = socket.shutdown().await;
        return;
    }
    respond_raw(socket, 204, "No Content", None, "").await;
}

async fn handle_raw_request(socket: &mut tokio::net::TcpStream, state: &Arc<Mutex<RawState>>) {
    let Some((method, path, headers, body)) = read_raw_request(socket).await else {
        return;
    };
    let key = headers.get("idempotency-key").cloned();
    let parsed: Json = serde_json::from_slice(&body).unwrap_or(Json::Null);
    state.lock().expect("raw state").requests.push(SeenRequest {
        path: path.clone(),
        key: key.clone(),
        body: parsed,
    });
    match (method.as_str(), path.as_str()) {
        ("GET", "/v1/describe") => {
            let fail = {
                let mut guard = state.lock().expect("raw state");
                let fail = guard.fail_describe;
                guard.fail_describe = false;
                fail
            };
            if fail {
                respond_raw(
                    socket,
                    404,
                    "Not Found",
                    Some("application/problem+json"),
                    &json!({
                        "type": "about:blank",
                        "title": "Not Found",
                        "status": 404,
                        "detail": "describe is unavailable"
                    })
                    .to_string(),
                )
                .await;
                return;
            }
            respond_raw(
                socket,
                200,
                "OK",
                Some("application/json"),
                &describe_body(10, 1000).to_string(),
            )
            .await;
        }
        ("POST", "/v1/issues") => raw_create(socket, key, state).await,
        ("POST", "/v1/issues/comment") => raw_comment(socket, key, state).await,
        ("POST", "/v1/issues/close" | "/v1/issues/reopen") => {
            respond_raw(socket, 204, "No Content", None, "").await;
        }
        _ => {
            respond_raw(
                socket,
                404,
                "Not Found",
                Some("application/problem+json"),
                &json!({
                    "type": "about:blank",
                    "title": "Not Found",
                    "status": 404,
                    "detail": "unknown operation"
                })
                .to_string(),
            )
            .await;
        }
    }
}

fn fixture_clock() -> flakeradar_db::clock::SharedClock {
    Arc::new(flakeradar_test_support::FixedClock::new(
        flakeradar_test_support::FIXTURE_INSTANT.fixed_offset(),
    ))
}

async fn loaded_plugins(db: &TestDb) -> Vec<LoadedTracker> {
    registry::load(db.connection(), &keys(), &Http::new().expect("http"))
        .await
        .expect("the registry loads")
}

async fn plugin_tracker_id(db: &TestDb, address: &str, name: &str) -> i32 {
    use flakeradar::trackers::credential::{self, TrackerToken};

    let id = flakeradar_test_support::ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let _ = flakeradar_db::trackers::update_tracker(
        db.connection(),
        id,
        &flakeradar_db::trackers::TrackerPatch {
            name: Some(name.to_owned()),
            kind: Some(TrackerKind::Plugin),
            address: Some(address.trim_end_matches('/').to_owned()),
            default_destination: Some(Some("QA".to_owned())),
            ..flakeradar_db::trackers::TrackerPatch::default()
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the Tracker updates")
    .expect("the Tracker exists");
    let key = flakeradar::totp_key::TotpKey::from_base64(TEST_KEY).expect("the test key");
    let sealed = credential::seal(&key, id, &TrackerToken::new(TOKEN)).expect("the token seals");
    let _ = flakeradar_db::trackers::replace_tracker_credential(
        db.connection(),
        id,
        &sealed,
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the credential stores");
    id
}

async fn fail_write_key_inserts(db: &TestDb) {
    for statement in [
        "CREATE FUNCTION fail_write_key() RETURNS trigger AS $$ BEGIN \
         RAISE EXCEPTION 'the write key store is broken'; END; $$ LANGUAGE plpgsql"
            .to_owned(),
        "CREATE TRIGGER fail_write_key BEFORE INSERT OR UPDATE ON tracker_write_keys \
         FOR EACH ROW EXECUTE FUNCTION fail_write_key()"
            .to_owned(),
    ] {
        db.connection()
            .execute_unprepared(&statement)
            .await
            .expect("the failing insert trigger installs");
    }
}

async fn fail_write_key_deletes(db: &TestDb) {
    for statement in [
        "CREATE FUNCTION fail_write_key_delete() RETURNS trigger AS $$ BEGIN \
         RAISE EXCEPTION 'the write key delete is broken'; END; $$ LANGUAGE plpgsql"
            .to_owned(),
        "CREATE TRIGGER fail_write_key_delete BEFORE DELETE ON tracker_write_keys \
         FOR EACH ROW EXECUTE FUNCTION fail_write_key_delete()"
            .to_owned(),
    ] {
        db.connection()
            .execute_unprepared(&statement)
            .await
            .expect("the failing delete trigger installs");
    }
}

fn close_pool(connection: sea_orm::DatabaseConnection) {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a current-thread runtime builds");
        runtime.block_on(async move {
            connection.close().await.expect("the pool closes");
        });
    })
    .join()
    .expect("the closing thread finishes");
}

async fn write_key_rows(db: &TestDb, tracker_id: i32) -> Vec<String> {
    db.connection()
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT idempotency_key FROM tracker_write_keys WHERE tracker_id = $1 \
             ORDER BY id",
            [sea_orm::Value::from(tracker_id)],
        ))
        .await
        .expect("the key rows read")
        .into_iter()
        .map(|row| {
            row.try_get::<String>("", "idempotency_key")
                .expect("a key row")
        })
        .collect()
}

async fn stored_link(db: &TestDb, test: i32) -> Option<flakeradar_db::issue_links::StoredLink> {
    flakeradar_db::issue_links::link_of(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
    )
    .await
    .expect("the link reads")
}

#[tokio::test]
async fn a_lost_create_answer_reuses_its_key_after_a_restart_and_stores_one_link() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "LostCreate").await;
    plugin.set_drop_create();
    let settings = crate::support::gh_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let first = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert!(first.linked.is_empty());
    assert!(stored_link(&db, test).await.is_none());
    let keys_after_loss = write_key_rows(&db, tracker_id).await;
    assert_eq!(keys_after_loss.len(), 1);
    assert_eq!(plugin.create_count(), 1);
    assert_eq!(plugin.requests_to("/v1/issues").len(), 1);

    let restarted = loaded_plugins(&db).await;
    let second = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &restarted,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(second.linked.into_iter().collect::<Vec<_>>(), vec![test]);
    let link = stored_link(&db, test).await.expect("the link stores");
    assert_eq!(link.issue_id, "1");
    assert_eq!(link.key, "QA-1");
    assert_eq!(link.destination, "QA");
    assert_eq!(link.state, IssueState::Open);
    assert_eq!(write_key_rows(&db, tracker_id).await, Vec::<String>::new());
    assert_eq!(plugin.create_count(), 1, "the plugin created one issue");
    let sent = plugin.requests_to("/v1/issues");
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].key.as_deref(), Some(keys_after_loss[0].as_str()));
    assert_eq!(sent[1].key, sent[0].key, "the restart reused its key");
    assert_eq!(sent[1].body["destination"], json!("QA"));
}

#[tokio::test]
async fn a_describe_refusal_on_the_retry_keeps_the_create_key() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "DescribeRetry").await;
    plugin.set_drop_create();
    let settings = crate::support::gh_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let first = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert!(first.linked.is_empty());
    let keys = write_key_rows(&db, tracker_id).await;
    assert_eq!(keys.len(), 1);
    assert_eq!(plugin.create_count(), 1);
    assert_eq!(plugin.requests_to("/v1/issues").len(), 1);

    plugin.fail_next_describe();
    let restarted = loaded_plugins(&db).await;
    let second = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &restarted,
        &clock,
        &stop,
    )
    .await;
    assert!(second.linked.is_empty());
    assert_eq!(
        write_key_rows(&db, tracker_id).await,
        keys,
        "a describe refusal did not send the keyed create and must keep the key"
    );
    assert_eq!(
        plugin.requests_to("/v1/issues").len(),
        1,
        "no create was sent while describe failed"
    );
    assert_eq!(plugin.create_count(), 1);

    let third = loaded_plugins(&db).await;
    let report = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &third,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(report.linked.into_iter().collect::<Vec<_>>(), vec![test]);
    assert_eq!(write_key_rows(&db, tracker_id).await, Vec::<String>::new());
    assert_eq!(plugin.create_count(), 1, "the plugin created one issue");
    let sent = plugin.requests_to("/v1/issues");
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].key.as_deref(), Some(keys[0].as_str()));
    assert_eq!(sent[1].key, sent[0].key, "the retry reused its key");
}

struct KeyedQueue {
    keys: Arc<Mutex<Vec<String>>>,
    responses: Mutex<VecDeque<ResponseTemplate>>,
}

impl Respond for KeyedQueue {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let key = request
            .headers
            .get("idempotency-key")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        self.keys.lock().expect("keys").push(key);
        self.responses
            .lock()
            .expect("responses")
            .pop_front()
            .expect("a queued response")
    }
}

async fn refusal_case(index: usize, status: u16, keeps: bool) {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let server = MockServer::start().await;
    mount_describe(&server, 10, 1000).await;
    let keys = Arc::new(Mutex::new(Vec::new()));
    let responses = VecDeque::from([
        ResponseTemplate::new(status).set_body_json(json!({
            "type": "about:blank",
            "title": "Refused",
            "status": status,
            "detail": "no"
        })),
        ResponseTemplate::new(201).set_body_json(issue_json(
            "7",
            "QA-7",
            "https://jira.example/browse/QA-7",
            "open",
            "none",
        )),
    ]);
    Mock::given(method("POST"))
        .and(path("/v1/issues"))
        .respond_with(KeyedQueue {
            keys: Arc::clone(&keys),
            responses: Mutex::new(responses),
        })
        .mount(&server)
        .await;
    let tracker_id = plugin_tracker_id(&db, &server.uri(), &format!("Keep{index}")).await;
    let settings = crate::support::gh_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let first = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert!(first.linked.is_empty(), "{status}");
    let first_sent = keys
        .lock()
        .expect("keys")
        .last()
        .cloned()
        .expect("a key was sent");
    let rows = write_key_rows(&db, tracker_id).await;
    if keeps {
        assert_eq!(rows, vec![first_sent.clone()], "{status}");
    } else {
        assert_eq!(rows, Vec::<String>::new(), "{status}");
    }
    let tracker = flakeradar_db::trackers::tracker_row(db.connection(), tracker_id)
        .await
        .expect("reads")
        .expect("exists");
    assert!(tracker.last_error.is_some(), "{status}");

    let restarted = loaded_plugins(&db).await;
    let second = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &restarted,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(
        second.linked.into_iter().collect::<Vec<_>>(),
        vec![test],
        "{status}"
    );
    let sent = keys.lock().expect("keys").clone();
    assert_eq!(sent.len(), 2, "{status}");
    let second_sent = sent.get(1).expect("a second key is sent");
    if keeps {
        assert_eq!(second_sent, &first_sent, "{status}: the same key retries");
    } else {
        assert_ne!(second_sent, &first_sent, "{status}: a fresh key is sent");
    }
    assert_eq!(
        write_key_rows(&db, tracker_id).await,
        Vec::<String>::new(),
        "{status}"
    );
    let link = stored_link(&db, test).await.expect("the link stores");
    assert_eq!(link.issue_id, "7", "{status}");
}

#[tokio::test]
async fn create_refusals_keep_or_clear_their_key_across_retries() {
    for (index, (status, keeps)) in [
        (401, true),
        (403, true),
        (409, true),
        (429, true),
        (500, true),
        (422, false),
        (404, false),
        (410, false),
    ]
    .into_iter()
    .enumerate()
    {
        refusal_case(index, status, keeps).await;
    }
}

#[tokio::test]
async fn a_store_failure_keeps_the_key_and_a_retry_returns_the_same_issue() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "StoreFailure").await;
    crate::support::fail_link_stores(&db, "issue_links").await;
    let settings = crate::support::gh_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let first = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(
        first.stopped,
        Some(flakeradar::trackers::BatchStop::StoreFailed)
    );
    let keys = write_key_rows(&db, tracker_id).await;
    assert_eq!(keys.len(), 1);
    assert_eq!(plugin.create_count(), 1);
    assert!(stored_link(&db, test).await.is_none());
    db.connection()
        .execute_unprepared("DROP TRIGGER fail_link ON issue_links; DROP FUNCTION fail_link()")
        .await
        .expect("the failing trigger drops");

    let restarted = loaded_plugins(&db).await;
    let second = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &restarted,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(second.linked.into_iter().collect::<Vec<_>>(), vec![test]);
    let sent = plugin.requests_to("/v1/issues");
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].key, sent[1].key);
    assert_eq!(sent[0].key.as_deref(), Some(keys[0].as_str()));
    assert_eq!(plugin.create_count(), 1);
    assert_eq!(write_key_rows(&db, tracker_id).await, Vec::<String>::new());
    assert_eq!(
        stored_link(&db, test).await.expect("the link stores").key,
        "QA-1"
    );
}

#[tokio::test]
async fn a_lost_fixed_note_answer_reuses_its_key_and_stamps_once() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "FixedNote").await;
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: Some("QA".to_owned()),
            issue_id: "12".to_owned(),
            key: "QA-12".to_owned(),
            url: "https://jira.example/browse/QA-12".to_owned(),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");
    crate::support::set_clean_streak(&db, "test_cases", test, 5).await;
    plugin.set_drop_comment();
    let settings = crate::support::fixed_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let (first, logged) = flakeradar_test_support::CapturedLog::during_call(async {
        flakeradar::trackers::notes::note_fixed_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &loaded,
            &clock,
            &stop,
        )
        .await
    })
    .await;
    assert_eq!(
        first.stopped,
        Some(flakeradar::trackers::BatchStop::Unreachable)
    );
    let keys = write_key_rows(&db, tracker_id).await;
    assert_eq!(keys.len(), 1);
    assert!(
        !logged.contains(&keys[0]),
        "the key never reaches a log line"
    );
    assert_eq!(plugin.comment_count(), 1);
    assert!(!crate::support::noted(&db, "test_cases", test).await);

    let restarted = loaded_plugins(&db).await;
    let second = flakeradar::trackers::notes::note_fixed_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &restarted,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(second.stopped, None);
    assert!(crate::support::noted(&db, "test_cases", test).await);
    assert_eq!(write_key_rows(&db, tracker_id).await, Vec::<String>::new());
    assert_eq!(plugin.comment_count(), 1, "the comment posted once");
    let comments = plugin.requests_to("/v1/issues/comment");
    assert_eq!(comments.len(), 2);
    assert_eq!(comments[0].key, comments[1].key);
    assert_eq!(comments[0].key.as_deref(), Some(keys[0].as_str()));
}

#[tokio::test]
async fn a_describe_refusal_on_the_retry_keeps_the_note_key() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "DescribeNote").await;
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: Some("QA".to_owned()),
            issue_id: "12".to_owned(),
            key: "QA-12".to_owned(),
            url: "https://jira.example/browse/QA-12".to_owned(),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");
    crate::support::set_clean_streak(&db, "test_cases", test, 5).await;
    plugin.set_drop_comment();
    let settings = crate::support::fixed_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let first = flakeradar::trackers::notes::note_fixed_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(
        first.stopped,
        Some(flakeradar::trackers::BatchStop::Unreachable)
    );
    let keys = write_key_rows(&db, tracker_id).await;
    assert_eq!(keys.len(), 1);
    assert_eq!(plugin.comment_count(), 1);

    plugin.fail_next_describe();
    let restarted = loaded_plugins(&db).await;
    let second = flakeradar::trackers::notes::note_fixed_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &restarted,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(second.stopped, None);
    assert_eq!(
        write_key_rows(&db, tracker_id).await,
        keys,
        "a describe refusal did not send the keyed comment and must keep the key"
    );
    assert_eq!(
        plugin.requests_to("/v1/issues/comment").len(),
        1,
        "no comment was sent while describe failed"
    );
    assert_eq!(plugin.comment_count(), 1);

    let third = loaded_plugins(&db).await;
    let report = flakeradar::trackers::notes::note_fixed_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &third,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(report.stopped, None);
    assert!(crate::support::noted(&db, "test_cases", test).await);
    assert_eq!(write_key_rows(&db, tracker_id).await, Vec::<String>::new());
    assert_eq!(plugin.comment_count(), 1, "the comment posted once");
    let comments = plugin.requests_to("/v1/issues/comment");
    assert_eq!(comments.len(), 2);
    assert_eq!(comments[0].key, comments[1].key, "the retry reused its key");
    assert_eq!(comments[0].key.as_deref(), Some(keys[0].as_str()));
}

#[tokio::test]
async fn a_reopen_comment_uses_and_clears_its_key_with_the_stored_link() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "ReopenComment").await;
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: Some("QA".to_owned()),
            issue_id: "12".to_owned(),
            key: "QA-12".to_owned(),
            url: "https://jira.example/browse/QA-12".to_owned(),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");
    db.connection()
        .execute_unprepared(
            "UPDATE issue_links SET state = 'closed', closed_at = now(), \
             checked_at = now() WHERE test_case_id IS NOT NULL",
        )
        .await
        .expect("the close is remembered");
    let settings = crate::support::gh_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let report = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(report.linked.into_iter().collect::<Vec<_>>(), vec![test]);
    let link = stored_link(&db, test)
        .await
        .expect("the reopened link stays");
    assert_eq!(link.issue_id, "12");
    assert_eq!(link.state, IssueState::Open);
    assert!(link.filed);
    assert_eq!(write_key_rows(&db, tracker_id).await, Vec::<String>::new());
    let reopens = plugin.requests_to("/v1/issues/reopen");
    let comments = plugin.requests_to("/v1/issues/comment");
    assert_eq!(reopens.len(), 1);
    assert_eq!(comments.len(), 1);
    let key = comments[0]
        .key
        .as_deref()
        .expect("the comment carries a key");
    assert!(IdempotencyKey::from_wire(key).is_some());
    assert!(
        comments[0].body["body"]
            .as_str()
            .is_some_and(|body| body.contains("reopened this issue"))
    );
}

#[tokio::test]
async fn a_key_store_failure_sends_no_keyed_write_and_keeps_the_plugin_healthy() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "KeyStoreFailure").await;
    fail_write_key_inserts(&db).await;
    let settings = crate::support::gh_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let (report, logged) = flakeradar_test_support::CapturedLog::during_call(async {
        flakeradar::trackers::filing::file_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &loaded,
            &clock,
            &stop,
        )
        .await
    })
    .await;
    assert!(report.linked.is_empty());
    assert_eq!(report.stopped, None);
    assert!(
        plugin.requests_to("/v1/issues").is_empty(),
        "no create is sent without a pending key"
    );
    assert!(stored_link(&db, test).await.is_none());
    assert_eq!(write_key_rows(&db, tracker_id).await, Vec::<String>::new());
    assert!(logged.contains("could not store its write key"), "{logged}");
}

#[tokio::test]
async fn a_fixed_note_key_store_failure_sends_no_comment() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "NoteKeyFailure").await;
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: Some("QA".to_owned()),
            issue_id: "12".to_owned(),
            key: "QA-12".to_owned(),
            url: "https://jira.example/browse/QA-12".to_owned(),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");
    crate::support::set_clean_streak(&db, "test_cases", test, 5).await;
    fail_write_key_inserts(&db).await;
    let settings = crate::support::fixed_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let (report, logged) = flakeradar_test_support::CapturedLog::during_call(async {
        flakeradar::trackers::notes::note_fixed_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &loaded,
            &clock,
            &stop,
        )
        .await
    })
    .await;
    assert_eq!(report.stopped, None);
    assert!(plugin.requests_to("/v1/issues/comment").is_empty());
    assert_eq!(plugin.comment_count(), 0);
    assert!(!crate::support::noted(&db, "test_cases", test).await);
    assert_eq!(write_key_rows(&db, tracker_id).await, Vec::<String>::new());
    assert!(logged.contains("could not store its write key"), "{logged}");
}

#[tokio::test]
async fn a_reopen_comment_key_store_failure_skips_the_comment() {
    struct Seen {
        report: flakeradar::trackers::BatchReport,
        reopens: usize,
        comments: usize,
        keys: Vec<String>,
        test: i32,
    }

    let (_, logged) = crate::support::captured_and_plain(
        || async {
            let db = TestDb::new().await.expect("a test database");
            let test = crate::support::flaky_test(&db).await;
            let plugin = RawPlugin::start().await;
            let tracker_id = plugin_tracker_id(&db, &plugin.base, "ReopenKeyFailure").await;
            flakeradar_db::issue_links::store_filed_link(
                db.connection(),
                flakeradar_db::issue_links::IssueTarget {
                    entity: EntityKind::Test,
                    entity_id: test,
                },
                flakeradar_db::issue_links::NewFiledLink {
                    tracker_id: Some(tracker_id),
                    destination: Some("QA".to_owned()),
                    issue_id: "12".to_owned(),
                    key: "QA-12".to_owned(),
                    url: "https://jira.example/browse/QA-12".to_owned(),
                },
                flakeradar_test_support::FIXTURE_INSTANT,
            )
            .await
            .expect("the link stores");
            db.connection()
                .execute_unprepared(
                    "UPDATE issue_links SET state = 'closed', closed_at = now(), \
                     checked_at = now() WHERE test_case_id IS NOT NULL",
                )
                .await
                .expect("the close is remembered");
            fail_write_key_inserts(&db).await;
            let settings = crate::support::gh_settings(&[]);
            let clock = fixture_clock();
            let stop = tokio_util::sync::CancellationToken::new();
            let loaded = loaded_plugins(&db).await;
            let report = flakeradar::trackers::filing::file_for_clients(
                db.connection(),
                EntityKind::Test,
                &[test],
                &settings,
                &loaded,
                &clock,
                &stop,
            )
            .await;
            Seen {
                report,
                reopens: plugin.requests_to("/v1/issues/reopen").len(),
                comments: plugin.requests_to("/v1/issues/comment").len(),
                keys: write_key_rows(&db, tracker_id).await,
                test,
            }
        },
        |seen: &Seen| {
            assert_eq!(
                seen.report.linked.iter().copied().collect::<Vec<_>>(),
                vec![seen.test]
            );
            assert_eq!(seen.reopens, 1);
            assert_eq!(seen.comments, 0, "no comment is sent without its key");
            assert!(seen.keys.is_empty(), "no write key row stays");
        },
    )
    .await;
    assert!(
        logged.contains("reopen comment could not store its write key"),
        "{logged}"
    );
}

#[tokio::test]
async fn a_refused_reopen_comment_clears_its_key_and_leaves_the_link_open() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "ReopenCommentRefused").await;
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: Some("QA".to_owned()),
            issue_id: "12".to_owned(),
            key: "QA-12".to_owned(),
            url: "https://jira.example/browse/QA-12".to_owned(),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");
    db.connection()
        .execute_unprepared(
            "UPDATE issue_links SET state = 'closed', closed_at = now(), \
             checked_at = now() WHERE test_case_id IS NOT NULL",
        )
        .await
        .expect("the close is remembered");
    plugin.fail_next_comment(422);
    let settings = crate::support::gh_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let (report, logged) = flakeradar_test_support::CapturedLog::during_call(async {
        flakeradar::trackers::filing::file_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &loaded,
            &clock,
            &stop,
        )
        .await
    })
    .await;
    assert_eq!(report.linked.into_iter().collect::<Vec<_>>(), vec![test]);
    assert_eq!(plugin.requests_to("/v1/issues/comment").len(), 1);
    assert_eq!(write_key_rows(&db, tracker_id).await, Vec::<String>::new());
    assert_eq!(
        stored_link(&db, test).await.expect("the link stays").state,
        IssueState::Open
    );
    assert!(logged.contains("the reopen comment failed"), "{logged}");
}

#[tokio::test]
async fn a_clear_failure_after_a_create_refusal_keeps_the_key_and_logs() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "ClearRefusedFailure").await;
    fail_write_key_deletes(&db).await;
    plugin.fail_next_create(422);
    let settings = crate::support::gh_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let (report, logged) = flakeradar_test_support::CapturedLog::during_call(async {
        flakeradar::trackers::filing::file_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &loaded,
            &clock,
            &stop,
        )
        .await
    })
    .await;
    assert!(report.linked.is_empty());
    assert_eq!(report.stopped, None);
    assert_eq!(plugin.requests_to("/v1/issues").len(), 1);
    assert!(stored_link(&db, test).await.is_none());
    assert_eq!(write_key_rows(&db, tracker_id).await.len(), 1);
    assert!(
        logged.contains("could not be cleared after a permanent refusal"),
        "{logged}"
    );
}

#[tokio::test]
async fn a_key_clear_failure_while_storing_the_link_stops_the_batch() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "ClearOnStoreFailure").await;
    fail_write_key_deletes(&db).await;
    let settings = crate::support::gh_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let (report, logged) = flakeradar_test_support::CapturedLog::during_call(async {
        flakeradar::trackers::filing::file_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &loaded,
            &clock,
            &stop,
        )
        .await
    })
    .await;
    assert_eq!(
        report.stopped,
        Some(flakeradar::trackers::BatchStop::StoreFailed)
    );
    assert_eq!(plugin.create_count(), 1);
    assert!(stored_link(&db, test).await.is_none());
    assert_eq!(write_key_rows(&db, tracker_id).await.len(), 1);
    assert!(logged.contains("could not store its link"), "{logged}");
}

#[tokio::test]
async fn a_key_clear_failure_while_storing_a_reopen_stops_the_batch() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "ReopenClearFailure").await;
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: Some("QA".to_owned()),
            issue_id: "12".to_owned(),
            key: "QA-12".to_owned(),
            url: "https://jira.example/browse/QA-12".to_owned(),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");
    db.connection()
        .execute_unprepared(
            "UPDATE issue_links SET state = 'closed', closed_at = now(), \
             checked_at = now() WHERE test_case_id IS NOT NULL",
        )
        .await
        .expect("the close is remembered");
    fail_write_key_deletes(&db).await;
    let settings = crate::support::gh_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let (report, logged) = flakeradar_test_support::CapturedLog::during_call(async {
        flakeradar::trackers::filing::file_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &loaded,
            &clock,
            &stop,
        )
        .await
    })
    .await;
    assert_eq!(
        report.stopped,
        Some(flakeradar::trackers::BatchStop::StoreFailed)
    );
    assert!(report.linked.is_empty());
    assert_eq!(plugin.requests_to("/v1/issues/reopen").len(), 1);
    assert_eq!(write_key_rows(&db, tracker_id).await.len(), 1);
    assert!(logged.contains("could not store its link"), "{logged}");
}

#[tokio::test]
async fn a_create_key_clear_failure_while_storing_a_reopen_stops_the_batch() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "ReopenCreateClearFailure").await;
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: Some("QA".to_owned()),
            issue_id: "12".to_owned(),
            key: "QA-12".to_owned(),
            url: "https://jira.example/browse/QA-12".to_owned(),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");
    db.connection()
        .execute_unprepared(
            "UPDATE issue_links SET state = 'closed', closed_at = now(), \
             checked_at = now() WHERE test_case_id IS NOT NULL",
        )
        .await
        .expect("the close is remembered");
    let _ = flakeradar_db::tracker_write_keys::key_for(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        flakeradar_db::tracker_write_keys::Operation::Create,
        tracker_id,
        "QA",
        "",
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("a pending create row");
    fail_write_key_deletes(&db).await;
    let settings = crate::support::gh_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let (report, logged) = flakeradar_test_support::CapturedLog::during_call(async {
        flakeradar::trackers::filing::file_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &loaded,
            &clock,
            &stop,
        )
        .await
    })
    .await;
    assert_eq!(
        report.stopped,
        Some(flakeradar::trackers::BatchStop::StoreFailed)
    );
    assert!(report.linked.is_empty());
    assert_eq!(plugin.requests_to("/v1/issues/reopen").len(), 1);
    assert_eq!(
        write_key_rows(&db, tracker_id).await.len(),
        2,
        "the create row and the reopen comment key stay"
    );
    assert!(logged.contains("could not store its link"), "{logged}");
}

#[tokio::test]
async fn a_note_whose_transaction_cannot_start_stays_unnoted() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let server = MockServer::start().await;
    mount_describe(&server, 10, 1000).await;
    let connection = db.connection().clone();
    Mock::given(method("POST"))
        .and(path("/v1/issues/comment"))
        .respond_with(move |_request: &Request| {
            close_pool(connection.clone());
            ResponseTemplate::new(204)
        })
        .mount(&server)
        .await;
    let tracker_id = plugin_tracker_id(&db, &server.uri(), "NoteBeginFailure").await;
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: Some("QA".to_owned()),
            issue_id: "12".to_owned(),
            key: "QA-12".to_owned(),
            url: "https://jira.example/browse/QA-12".to_owned(),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");
    crate::support::set_clean_streak(&db, "test_cases", test, 5).await;
    let settings = crate::support::fixed_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let (report, logged) = flakeradar_test_support::CapturedLog::during_call(async {
        flakeradar::trackers::notes::note_fixed_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &loaded,
            &clock,
            &stop,
        )
        .await
    })
    .await;
    assert_eq!(report.stopped, None);
    assert!(
        logged.contains("could not start its stamp transaction"),
        "{logged}"
    );
}

#[tokio::test]
async fn a_note_whose_key_clear_fails_rolls_back_its_stamp() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "NoteClearFailure").await;
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: Some("QA".to_owned()),
            issue_id: "12".to_owned(),
            key: "QA-12".to_owned(),
            url: "https://jira.example/browse/QA-12".to_owned(),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");
    crate::support::set_clean_streak(&db, "test_cases", test, 5).await;
    fail_write_key_deletes(&db).await;
    let settings = crate::support::fixed_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let (report, logged) = flakeradar_test_support::CapturedLog::during_call(async {
        flakeradar::trackers::notes::note_fixed_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &loaded,
            &clock,
            &stop,
        )
        .await
    })
    .await;
    assert_eq!(report.stopped, None);
    assert!(!crate::support::noted(&db, "test_cases", test).await);
    assert_eq!(plugin.comment_count(), 1);
    assert_eq!(write_key_rows(&db, tracker_id).await.len(), 1);
    assert!(logged.contains("could not clear its write key"), "{logged}");
}

#[tokio::test]
async fn a_note_whose_stamp_commit_fails_stays_unnoted() {
    let db = TestDb::new().await.expect("a test database");
    let test = crate::support::flaky_test(&db).await;
    let plugin = RawPlugin::start().await;
    let tracker_id = plugin_tracker_id(&db, &plugin.base, "NoteCommitFailure").await;
    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: Some("QA".to_owned()),
            issue_id: "12".to_owned(),
            key: "QA-12".to_owned(),
            url: "https://jira.example/browse/QA-12".to_owned(),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the link stores");
    crate::support::set_clean_streak(&db, "test_cases", test, 5).await;
    for statement in [
        "CREATE FUNCTION fail_note_commit() RETURNS trigger AS $$ BEGIN \
         RAISE EXCEPTION 'the note stamp cannot commit'; END; $$ LANGUAGE plpgsql"
            .to_owned(),
        "CREATE CONSTRAINT TRIGGER fail_note_commit AFTER UPDATE ON issue_links \
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_note_commit()"
            .to_owned(),
    ] {
        db.connection()
            .execute_unprepared(&statement)
            .await
            .expect("the deferred trigger installs");
    }
    let settings = crate::support::fixed_settings(&[]);
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();
    let loaded = loaded_plugins(&db).await;
    let (report, logged) = flakeradar_test_support::CapturedLog::during_call(async {
        flakeradar::trackers::notes::note_fixed_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &loaded,
            &clock,
            &stop,
        )
        .await
    })
    .await;
    assert_eq!(report.stopped, None);
    assert!(!crate::support::noted(&db, "test_cases", test).await);
    assert_eq!(plugin.comment_count(), 1);
    assert_eq!(write_key_rows(&db, tracker_id).await.len(), 1);
    assert!(logged.contains("could not commit its stamp"), "{logged}");
}

fn problem_body(status: u16, title: &str, detail: &str) -> Json {
    json!({"type": "about:blank", "title": title, "status": status, "detail": detail})
}

#[tokio::test]
async fn plugin_api_transport_and_describe_errors() {
    let token = Secret::new(TOKEN);
    let dead = PluginApi::new(
        "http://127.0.0.1:1",
        token.clone(),
        Http::new().expect("http"),
    );
    assert!(!format!("{dead:?}").contains(TOKEN));
    let key = IdempotencyKey::generate();
    let query = StateQuery {
        destination: "QA".to_owned(),
        id: "1".to_owned(),
    };
    let results: Vec<Result<(), TrackerError>> = vec![
        dead.describe().await.map(|_| ()),
        dead.check_unauthorized().await,
        dead.create_issue("QA", "t", "b", "l", &key)
            .await
            .map(|_| ()),
        dead.comment("QA", "1", "body", &key).await,
        dead.close("QA", "1", CloseReason::Completed).await,
        dead.reopen("QA", "1").await,
        dead.find_issue("QA", Some("k"), None).await.map(|_| ()),
        dead.find_missing_problem("QA", "k").await,
        dead.read_states(std::slice::from_ref(&query))
            .await
            .map(|_| ()),
    ];
    assert!(results.iter().all(Result::is_err));
    for error in results.into_iter().filter_map(Result::err) {
        assert_eq!(error.verdict, flakeradar::trackers::Verdict::Unreachable);
        assert!(!error.detail.contains(TOKEN), "{}", error.detail);
    }

    let bad_url = PluginApi::new(
        "ftp://example.com",
        token.clone(),
        Http::new().expect("http"),
    );
    let error = bad_url
        .describe()
        .await
        .expect_err("a non-http address is refused");
    assert!(
        error.detail.starts_with("invalid plugin URL:"),
        "{}",
        error.detail
    );

    let malformed = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/describe"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(&malformed)
        .await;
    let api = PluginApi::new(&malformed.uri(), token, Http::new().expect("http"));
    let error = api
        .describe()
        .await
        .expect_err("malformed describe JSON is refused");
    assert!(
        error.detail.contains("invalid describe body"),
        "{}",
        error.detail
    );
}

#[tokio::test]
async fn plugin_api_check_unauthorized_shape_errors() {
    let token = Secret::new(TOKEN);
    for (template, needle) in [
        (
            ResponseTemplate::new(200).set_body_json(problem_body(200, "OK", "not auth")),
            "expected 401",
        ),
        (
            ResponseTemplate::new(401).set_body_string("no"),
            "content type is not application/problem+json",
        ),
        (
            ResponseTemplate::new(401).set_body_raw("[]", "application/problem+json"),
            "body is not a JSON object",
        ),
        (
            ResponseTemplate::new(401).set_body_raw(
                json!({"type": "", "title": "x", "status": 401}).to_string(),
                "application/problem+json",
            ),
            "it lacks type, title or the matching status",
        ),
        (
            ResponseTemplate::new(401).set_body_raw(
                json!({"type": "about:blank", "status": 401}).to_string(),
                "application/problem+json",
            ),
            "it lacks type, title or the matching status",
        ),
        (
            ResponseTemplate::new(401).set_body_raw(
                json!({"type": "about:blank", "title": "x", "status": 402}).to_string(),
                "application/problem+json",
            ),
            "it lacks type, title or the matching status",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/describe"))
            .respond_with(template)
            .mount(&server)
            .await;
        let api = PluginApi::new(&server.uri(), token.clone(), Http::new().expect("http"));
        let error = api
            .check_unauthorized()
            .await
            .expect_err("a bad auth answer is refused");
        assert!(error.detail.contains(needle), "{}", error.detail);
    }

    let other = MockServer::start().await;
    let redirect = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/describe"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/final", other.uri()).as_str()),
        )
        .mount(&redirect)
        .await;
    let api = PluginApi::new(&redirect.uri(), token, Http::new().expect("http"));
    let error = api
        .check_unauthorized()
        .await
        .expect_err("a cross-origin redirect stops");
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );
    assert!(other.received_requests().await.expect("record").is_empty());
}

#[tokio::test]
async fn plugin_api_find_and_state_answer_errors() {
    let token = Secret::new(TOKEN);
    for (template, needle) in [
        (
            ResponseTemplate::new(422).set_body_json(json!({"title": "Only title"})),
            "Only title",
        ),
        (
            ResponseTemplate::new(422).set_body_json(json!({"title": "Only title", "detail": ""})),
            "Only title",
        ),
        (
            ResponseTemplate::new(422).set_body_string("plain refusal"),
            "plain refusal",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/issues"))
            .respond_with(template)
            .mount(&server)
            .await;
        let api = PluginApi::new(&server.uri(), token.clone(), Http::new().expect("http"));
        let error = api
            .create_issue("QA", "t", "b", "l", &IdempotencyKey::generate())
            .await
            .expect_err("a refusal is an error");
        assert!(error.detail.contains(needle), "{}", error.detail);
    }

    let server = MockServer::start().await;
    let responses = vec![
        ResponseTemplate::new(500).set_body_json(problem_body(500, "Boom", "failed")),
        ResponseTemplate::new(200).set_body_string("not json"),
        ResponseTemplate::new(200).set_body_json(issue_json(
            "1",
            "",
            "https://jira.example/browse/QA-1",
            "open",
            "none",
        )),
    ];
    Mock::given(method("POST"))
        .and(path("/v1/issues/find"))
        .respond_with(SequenceResponder {
            responses: Mutex::new(responses.into()),
        })
        .mount(&server)
        .await;
    let api = PluginApi::new(&server.uri(), token.clone(), Http::new().expect("http"));
    for needle in [
        "plugin answered 500 on find issue",
        "invalid find issue body",
        "key breaks the contract",
    ] {
        let error = api
            .find_issue("QA", Some("QA-1"), None)
            .await
            .expect_err("a bad find answer is refused");
        assert!(error.detail.contains(needle), "{}", error.detail);
    }
    let missing_server = MockServer::start().await;
    let responses = vec![
        ResponseTemplate::new(200).set_body_json(issue_json(
            "1",
            "QA-1",
            "https://jira.example/browse/QA-1",
            "open",
            "none",
        )),
        ResponseTemplate::new(404).set_body_string("<html>missing</html>"),
    ];
    Mock::given(method("POST"))
        .and(path("/v1/issues/find"))
        .respond_with(SequenceResponder {
            responses: Mutex::new(responses.into()),
        })
        .mount(&missing_server)
        .await;
    let missing_api = PluginApi::new(
        &missing_server.uri(),
        Secret::new(TOKEN),
        Http::new().expect("http"),
    );
    for needle in [
        "expected 404",
        "content type is not application/problem+json",
    ] {
        let error = missing_api
            .find_missing_problem("QA", "missing")
            .await
            .expect_err("a bad missing answer is refused");
        assert!(error.detail.contains(needle), "{}", error.detail);
    }
}

#[tokio::test]
async fn plugin_api_state_answer_errors() {
    let token = Secret::new(TOKEN);
    let states_server = MockServer::start().await;
    let responses = vec![
        ResponseTemplate::new(500).set_body_json(problem_body(500, "Boom", "failed")),
        ResponseTemplate::new(200).set_body_string("not json"),
        ResponseTemplate::new(200).set_body_json(json!({"results": [{
            "destination": "QA",
            "id": "1",
            "outcome": "found",
            "issue": issue_json("1", "", "https://jira.example/browse/QA-1", "open", "none")
        }]})),
    ];
    Mock::given(method("POST"))
        .and(path("/v1/issues/states"))
        .respond_with(SequenceResponder {
            responses: Mutex::new(responses.into()),
        })
        .mount(&states_server)
        .await;
    let api = PluginApi::new(&states_server.uri(), token, Http::new().expect("http"));
    let query = StateQuery {
        destination: "QA".to_owned(),
        id: "1".to_owned(),
    };
    for needle in [
        "plugin answered 500 on read states",
        "invalid read states body",
        "key breaks the contract",
    ] {
        let error = api
            .read_states(std::slice::from_ref(&query))
            .await
            .expect_err("a bad state answer is refused");
        assert!(error.detail.contains(needle), "{}", error.detail);
    }
}

#[tokio::test]
async fn plugin_api_issue_validation_errors() {
    let malformed = MockServer::start().await;
    let responses = [
        issue_json("1", "", "https://jira.example/browse/QA-1", "open", "none"),
        issue_json(
            "1",
            "QA-1",
            &format!("https://jira.example/{}", "a".repeat(2050)),
            "open",
            "none",
        ),
        issue_json("1", "QA-1", "https://jira.example/bad\u{1}", "open", "none"),
        issue_json("1", "QA-1", "not-a-url", "open", "none"),
    ]
    .into_iter()
    .map(|body| ResponseTemplate::new(201).set_body_json(body))
    .collect::<Vec<_>>();
    Mock::given(method("POST"))
        .and(path("/v1/issues"))
        .respond_with(SequenceResponder {
            responses: Mutex::new(responses.into()),
        })
        .mount(&malformed)
        .await;
    let api = PluginApi::new(
        &malformed.uri(),
        Secret::new(TOKEN),
        Http::new().expect("http"),
    );
    for needle in [
        "key breaks the contract",
        "url breaks the contract",
        "url breaks the contract",
        "url is not absolute",
    ] {
        let error = api
            .create_issue("QA", "t", "b", "l", &IdempotencyKey::generate())
            .await
            .expect_err("a malformed issue is refused");
        assert!(error.detail.contains(needle), "{}", error.detail);
    }
}

/// Runs one issue-state sync over the stored plugin Trackers.
async fn sync_plugins(db: &TestDb) {
    let loaded = loaded_plugins(db).await;
    let _ = flakeradar::trackers::sync::sync_closed_issues_for_clients(
        db.connection(),
        &crate::support::gh_settings(&[]),
        &loaded,
        &fixture_clock(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
}

/// A states answer that says the one linked issue is gone.
async fn mount_item_not_found(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/v1/issues/states"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{"destination": "acme/app", "id": "12", "outcome": "not_found"}]
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_whole_request_404_or_410_keeps_every_link() {
    for (case, describe, states) in [
        ("states 404", 200, 404),
        ("states 410", 200, 410),
        ("describe 404", 404, 200),
    ] {
        let db = TestDb::new().await.expect("a test database");
        let test = crate::support::flaky_test(&db).await;
        flakeradar_test_support::stamp_link(
            &db,
            EntityKind::Test,
            test,
            flakeradar_test_support::stamp().number(12),
        )
        .await;
        let server = MockServer::start().await;
        if describe == 200 {
            mount_describe(&server, 10, 100).await;
            Mock::given(method("POST"))
                .and(path("/v1/issues/states"))
                .respond_with(ResponseTemplate::new(states))
                .mount(&server)
                .await;
        } else {
            Mock::given(method("GET"))
                .and(path("/v1/describe"))
                .respond_with(ResponseTemplate::new(describe))
                .mount(&server)
                .await;
        }
        let tracker_id = plugin_tracker_id(&db, &server.uri(), "Missing").await;
        let before = stored_link(&db, test).await.expect("the seeded link");

        sync_plugins(&db).await;

        let after = stored_link(&db, test).await.expect(case);
        assert_eq!(after.key, before.key, "{case}");
        let row = flakeradar_db::trackers::tracker_row(db.connection(), tracker_id)
            .await
            .expect("reads")
            .expect("exists");
        assert!(row.last_error.is_some(), "{case}: the Tracker shows it");

        let _ = flakeradar::trackers::filing::file_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &crate::support::gh_settings(&[]),
            &loaded_plugins(&db).await,
            &fixture_clock(),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;
        let requests = server.received_requests().await.expect("record");
        assert!(
            requests
                .iter()
                .all(|request| request.url.path() != "/v1/issues"),
            "{case}: no second issue is filed"
        );

        server.reset().await;
        mount_describe(&server, 10, 100).await;
        mount_item_not_found(&server).await;
        sync_plugins(&db).await;
        assert!(
            stored_link(&db, test).await.is_none(),
            "{case}: a not_found result re-arms the link"
        );
    }
}

#[derive(Clone)]
struct OpenStatesResponder {
    batches: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Respond for OpenStatesResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Json = serde_json::from_slice(&request.body).expect("JSON");
        let queries = body
            .get("issues")
            .and_then(Json::as_array)
            .expect("issues array");
        let mut ids = Vec::new();
        let mut results = Vec::new();
        for query in queries {
            let destination = query
                .get("destination")
                .and_then(Json::as_str)
                .expect("destination");
            let id = query.get("id").and_then(Json::as_str).expect("id");
            ids.push(id.to_owned());
            results.push(json!({
                "destination": destination,
                "id": id,
                "outcome": "found",
                "issue": issue_json(
                    id,
                    &format!("QA-{id}"),
                    &format!("https://jira.example/browse/QA-{id}"),
                    "open",
                    "none",
                ),
            }));
        }
        self.batches.lock().expect("batches lock").push(ids);
        ResponseTemplate::new(200).set_body_json(json!({"results": results}))
    }
}

#[tokio::test]
async fn sync_batches_plugin_state_reads_and_splits_at_the_plugin_limit() {
    let cases: Vec<(usize, Vec<Vec<&str>>)> = vec![
        (10, vec![vec!["11", "12", "13"]]),
        (2, vec![vec!["11", "12"], vec!["13"]]),
        (1, vec![vec!["11"], vec!["12"], vec!["13"]]),
    ];
    for (max_state_batch, expected) in cases {
        let db = TestDb::new().await.expect("a test database");
        let server = MockServer::start().await;
        mount_describe(&server, max_state_batch, 100).await;
        let batches = Arc::new(Mutex::new(Vec::new()));
        Mock::given(method("POST"))
            .and(path("/v1/issues/states"))
            .respond_with(OpenStatesResponder {
                batches: Arc::clone(&batches),
            })
            .mount(&server)
            .await;
        plugin_tracker_id(&db, &server.uri(), "Batched").await;
        let mut tests = Vec::new();
        for number in [11, 12, 13] {
            let test = crate::support::flaky_test_in(
                &db,
                "acme/app",
                &format!("p{number}"),
                &format!("t{number}"),
            )
            .await;
            flakeradar_test_support::stamp_link(
                &db,
                EntityKind::Test,
                test,
                flakeradar_test_support::stamp().number(number),
            )
            .await;
            tests.push(test);
        }

        sync_plugins(&db).await;

        let expected: Vec<Vec<String>> = expected
            .into_iter()
            .map(|batch| batch.into_iter().map(str::to_owned).collect())
            .collect();
        assert_eq!(
            *batches.lock().expect("batches lock"),
            expected,
            "max_state_batch {max_state_batch}"
        );
        let requests = server.received_requests().await.expect("record");
        let describe = requests
            .iter()
            .filter(|request| request.url.path() == "/v1/describe")
            .count();
        let states = requests
            .iter()
            .filter(|request| request.url.path() == "/v1/issues/states")
            .count();
        assert_eq!(describe, 1, "one cached describe for the pass");
        assert_eq!(
            states,
            expected.len(),
            "max_state_batch {max_state_batch}: one request per plugin batch, not per link"
        );
        for test in tests {
            let link = flakeradar_test_support::link_of(&db, EntityKind::Test, test).await;
            assert!(
                link.checked(),
                "max_state_batch {max_state_batch}: every link is stamped"
            );
        }
    }
}

#[tokio::test]
async fn multi_item_state_batches_refuse_reordered_duplicate_incomplete_and_foreign_answers() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    mount_describe(&server, 10, 100).await;
    let not_found = |destination: &str, id: &str| json!({"destination": destination, "id": id, "outcome": "not_found"});
    let bodies = [
        json!({"results": [not_found("QA", "2"), not_found("QA", "1")]}),
        json!({"results": [not_found("QA", "1"), not_found("QA", "1")]}),
        json!({"results": [not_found("QA", "1")]}),
        json!({"results": [not_found("QA", "1"), not_found("QA", "9")]}),
        json!({"results": [not_found("QA", "1"), not_found("ENG", "2")]}),
        json!({"results": [
            not_found("QA", "1"),
            not_found("QA", "2"),
            not_found("QA", "1")
        ]}),
    ];
    let responses: Vec<ResponseTemplate> = bodies
        .iter()
        .map(|body| ResponseTemplate::new(200).set_body_json(body.clone()))
        .collect();
    Mock::given(method("POST"))
        .and(path("/v1/issues/states"))
        .respond_with(SequenceResponder {
            responses: Mutex::new(responses.into()),
        })
        .mount(&server)
        .await;
    let loaded = loaded_plugin(&db, &server, "BadBatch").await;
    let client = loaded.ready().expect("ready");
    let issues = [issue_ref("1"), issue_ref("2")];
    for case in 0..bodies.len() {
        let error = client
            .read_states(&issues)
            .await
            .expect_err(&format!("case {case} is refused"));
        assert_eq!(error.verdict, flakeradar::trackers::Verdict::Other);
        assert!(
            error.detail.contains("invalid read states"),
            "case {case}: {}",
            error.detail
        );
    }
    let requests = server.received_requests().await.expect("record");
    let states_requests: Vec<&Request> = requests
        .iter()
        .filter(|request| request.url.path() == "/v1/issues/states")
        .collect();
    assert_eq!(states_requests.len(), bodies.len());
    for request in states_requests {
        let body: Json = serde_json::from_slice(&request.body).expect("JSON");
        assert_eq!(
            body,
            json!({"issues": [
                {"destination": "QA", "id": "1"},
                {"destination": "QA", "id": "2"}
            ]})
        );
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test stages a failing and a healthy plugin for filing and sync isolation"
)]
async fn one_plugin_trackers_failure_leaves_another_plugin_trackers_filing_and_sync_untouched() {
    let db = TestDb::new().await.expect("a test database");
    let failing = MockServer::start().await;
    let healthy = MockServer::start().await;
    mount_describe(&failing, 4, 100).await;
    mount_describe(&healthy, 4, 100).await;
    Mock::given(method("POST"))
        .and(path("/v1/issues"))
        .respond_with(ResponseTemplate::new(500).set_body_json(problem_body(
            500,
            "Internal Server Error",
            "exploded",
        )))
        .mount(&failing)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/issues/states"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "60")
                .set_body_json(problem_body(429, "Too Many Requests", "slow down")),
        )
        .mount(&failing)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(issue_json(
            "7",
            "QA-7",
            "https://jira.example/browse/QA-7",
            "open",
            "none",
        )))
        .mount(&healthy)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/issues/states"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{
                "destination": "QA",
                "id": "7",
                "outcome": "found",
                "issue": issue_json(
                    "7",
                    "QA-7",
                    "https://jira.example/browse/QA-7",
                    "open",
                    "none",
                ),
            }],
        })))
        .mount(&healthy)
        .await;
    let a = make_tracker()
        .name("PluginA")
        .kind("plugin")
        .address(&failing.uri())
        .default_destination("QA")
        .credential(TOKEN)
        .create(&db)
        .await;
    let b = make_tracker()
        .name("PluginB")
        .kind("plugin")
        .is_default(false)
        .address(&healthy.uri())
        .default_destination("QA")
        .credential(TOKEN)
        .create(&db)
        .await;
    let a_test = crate::support::flaky_test_in(&db, "acme/a", "default", "a_test").await;
    let b_test = crate::support::flaky_test_in(&db, "acme/b", "default", "b_test").await;
    flakeradar_db::trackers::assign_repo(
        db.connection(),
        "acme/b",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(b.id),
            destination: None,
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the Repo assignment stores");
    let settings = crate::support::gh_settings(&[]);
    let loaded = loaded_plugins(&db).await;
    let clock = fixture_clock();
    let stop = tokio_util::sync::CancellationToken::new();

    let filed = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[a_test, b_test],
        &settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(filed.linked.into_iter().collect::<Vec<_>>(), vec![b_test]);
    assert_eq!(stored_link(&db, a_test).await, None);
    assert_eq!(
        stored_link(&db, b_test)
            .await
            .expect("the healthy plugin filed")
            .key,
        "QA-7"
    );
    let a_row = flakeradar_db::trackers::tracker_row(db.connection(), a.id)
        .await
        .expect("reads")
        .expect("exists");
    let b_row = flakeradar_db::trackers::tracker_row(db.connection(), b.id)
        .await
        .expect("reads")
        .expect("exists");
    assert!(
        a_row
            .last_error
            .as_deref()
            .is_some_and(|text| text.contains("500")),
        "{:?}",
        a_row.last_error
    );
    assert!(a_row.last_success_at.is_none());
    assert!(b_row.last_error.is_none());
    assert!(b_row.last_success_at.is_some());

    flakeradar_db::issue_links::store_filed_link(
        db.connection(),
        flakeradar_db::issue_links::IssueTarget {
            entity: EntityKind::Test,
            entity_id: a_test,
        },
        flakeradar_db::issue_links::NewFiledLink {
            tracker_id: Some(a.id),
            destination: Some("QA".to_owned()),
            issue_id: "11".to_owned(),
            key: "QA-11".to_owned(),
            url: "https://jira.example/browse/QA-11".to_owned(),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the failing plugin link stores");
    let before_failing = stored_link(&db, a_test).await.expect("the seeded link");
    let sync_report = flakeradar::trackers::sync_closed_issues_for_clients(
        db.connection(),
        &settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(
        sync_report.stopped,
        Some(flakeradar::trackers::BatchStop::RateLimited)
    );
    assert!(
        stored_link(&db, b_test)
            .await
            .expect("the healthy link stays")
            .checked_at
            .is_some(),
        "the other plugin still syncs"
    );
    assert_eq!(
        stored_link(&db, a_test)
            .await
            .expect("the failing link stays"),
        before_failing,
        "the rate-limited plugin row stays untouched"
    );
}
