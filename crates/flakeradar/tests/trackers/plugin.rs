//! The HTTP plugin Tracker adapter against a contract stub.

// Rust guideline compliant 2026-07-21

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use flakeradar::settings::Secret;
use flakeradar::trackers::http::Http;
use flakeradar::trackers::plugin::PluginApi;
use flakeradar::trackers::registry::{self, LoadedTracker};
use flakeradar::trackers::{CloseReason, CreateIssue, IssueOutcome, IssueRef, Tracker};
use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::tracker_write_keys::IdempotencyKey;
use flakeradar_db::trackers::TrackerRow;
use flakeradar_test_support::{TEST_KEY, TestDb, make_tracker, settings};
use serde_json::{Value as Json, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const TOKEN: &str = "plugin_adapter_secret_token";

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
    request
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
}

#[tokio::test]
async fn registry_builds_a_plugin_client_and_caches_its_description() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    mount_describe(&server, 3, 500).await;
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
    assert_eq!(
        requests.len(),
        1,
        "describe is cached after its first answer"
    );
    assert_eq!(
        request_header(&requests[0], "authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
    assert!(!format!("{loaded:?}").contains(TOKEN));
}

#[tokio::test]
async fn plugin_description_contract_failures_are_reported() {
    let db = TestDb::new().await.expect("a test database");
    for (index, body) in [
        json!({"name": "", "contract_version": "1.0", "max_state_batch": 1, "max_body_chars": 1}),
        json!({"name": "x".repeat(101), "contract_version": "1.0", "max_state_batch": 1, "max_body_chars": 1}),
        json!({"name": "P", "contract_version": "2.0", "max_state_batch": 1, "max_body_chars": 1}),
        json!({"name": "P", "contract_version": "1.x", "max_state_batch": 1, "max_body_chars": 1}),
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
    assert_eq!(requests.len(), 6);
    let first_comment: Json = serde_json::from_slice(&requests[0].body).expect("JSON");
    assert_eq!(
        first_comment,
        json!({"destination": "QA", "id": "12", "body": "Note body"})
    );
    assert_eq!(
        request_header(&requests[0], "idempotency-key"),
        Some("comment-key")
    );
    let plain_key =
        request_header(&requests[1], "idempotency-key").expect("plain comment sends a key");
    assert_ne!(plain_key, "comment-key");
    assert!(IdempotencyKey::from_wire(plain_key).is_some());
    for (request, reason) in requests[2..5].iter().zip(["completed", "declined", "none"]) {
        let body: Json = serde_json::from_slice(&request.body).expect("JSON");
        assert_eq!(
            body,
            json!({"destination": "QA", "id": "12", "reason": reason})
        );
        assert!(request.url.path() == "/v1/issues/close");
    }
    let reopen: Json = serde_json::from_slice(&requests[5].body).expect("JSON");
    assert_eq!(reopen, json!({"destination": "QA", "id": "12"}));
    assert_eq!(requests[5].url.path(), "/v1/issues/reopen");
}

#[derive(Clone)]
struct StatesResponder {
    batches: Arc<Mutex<Vec<usize>>>,
}

impl Respond for StatesResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Json = serde_json::from_slice(&request.body).expect("JSON");
        let queries = body["issues"].as_array().expect("issues array");
        self.batches
            .lock()
            .expect("batches lock")
            .push(queries.len());
        let mut results = Vec::new();
        for query in queries {
            let destination = query["destination"].as_str().expect("destination");
            let id = query["id"].as_str().expect("id");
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
                "5" => json!({"destination": destination, "id": id, "outcome": "not_found"}),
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
        if body["key"] == json!("missing") {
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
            "title": "Refused",
            "status": status,
            "detail": format!("bad {TOKEN}")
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
    }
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
            {"destination": "QA", "id": "1", "outcome": "moved", "issue": null}
        ]}),
        json!({"results": [
            {"destination": "QA", "id": "1", "outcome": "moved", "moved_to": "", "issue": null}
        ]}),
        json!({"results": [
            {"destination": "QA", "id": "1", "outcome": "moved", "moved_to": "ENG", "issue": issue_json("1", "X-1", "https://x.example/1", "open", "declined")}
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
