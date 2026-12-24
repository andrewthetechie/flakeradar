//! The plugin contract check command against a stateful in-process stub.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a fixture or server failure is the test failing loudly"
)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use flakeradar::cli::{tracker_check, validate_tracker_check_inputs};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const TOKEN: &str = "plugin-check-secret-token";

#[derive(Debug, Clone)]
struct Issue {
    id: String,
    key: String,
    url: String,
    state: String,
    close_reason: String,
}

impl Issue {
    fn view(&self) -> Value {
        json!({
            "id": self.id,
            "key": self.key,
            "url": self.url,
            "state": self.state,
            "close_reason": self.close_reason,
            "status_name": if self.state == "open" { "Open" } else { "Done" },
        })
    }
}

#[derive(Debug)]
struct Fake {
    issue: Option<Issue>,
    next_id: i32,
    creates: HashMap<String, Value>,
    comments: HashMap<String, String>,
    token: String,
    fault: Option<&'static str>,
}

impl Fake {
    fn new(token: &str, fault: Option<&'static str>) -> Self {
        Self {
            issue: None,
            next_id: 1,
            creates: HashMap::new(),
            comments: HashMap::new(),
            token: token.to_owned(),
            fault,
        }
    }
}

fn json_response(status: StatusCode, value: &Value) -> Response {
    (
        status,
        [("content-type", "application/json")],
        value.to_string(),
    )
        .into_response()
}

fn problem(status: StatusCode, title: &str, detail: &str) -> Response {
    (
        status,
        [("content-type", "application/problem+json")],
        json!({"type": "about:blank", "title": title, "status": status.as_u16(), "detail": detail})
            .to_string(),
    )
        .into_response()
}

fn idempotency_key(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get("idempotency-key")?;
    value.to_str().ok()
}

fn other_view() -> Value {
    json!({
        "id": "other",
        "key": "OTHER-1",
        "url": "http://stub.invalid/issues/other",
        "state": "open",
        "close_reason": "none"
    })
}

fn create_issue(state: &mut Fake, headers: &HeaderMap) -> Response {
    if state.fault == Some("create-error") {
        return problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
            "create failed",
        );
    }
    let Some(key) = idempotency_key(headers) else {
        return problem(StatusCode::BAD_REQUEST, "Bad Request", "missing key");
    };
    if let Some(existing) = state.creates.get(key).cloned() {
        return match state.fault {
            Some("create-idempotency-duplicate") => {
                json_response(StatusCode::CREATED, &other_view())
            }
            Some("create-idempotency-error") => problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "repeated create failed",
            ),
            Some("create-idempotency-key") => {
                let mut changed = existing;
                if let Some(object) = changed.as_object_mut() {
                    object.insert("key".to_owned(), json!("STUB-OTHER"));
                }
                json_response(StatusCode::CREATED, &changed)
            }
            Some("create-idempotency-url") => {
                let mut changed = existing;
                if let Some(object) = changed.as_object_mut() {
                    object.insert("url".to_owned(), json!("http://stub.invalid/issues/other"));
                }
                json_response(StatusCode::CREATED, &changed)
            }
            _ => json_response(StatusCode::CREATED, &existing),
        };
    }
    let id = state.next_id.to_string();
    state.next_id += 1;
    let issue = Issue {
        id: id.clone(),
        key: format!("STUB-{id}"),
        url: format!("http://stub.invalid/issues/{id}"),
        state: "open".to_owned(),
        close_reason: "none".to_owned(),
    };
    let view = issue.view();
    state.creates.insert(key.to_owned(), view.clone());
    state.issue = Some(issue);
    if state.fault == Some("create-wrong-state") {
        return json_response(
            StatusCode::CREATED,
            &json!({
                "id": "1",
                "key": "STUB-1",
                "url": "http://stub.invalid/issues/1",
                "state": "closed",
                "close_reason": "completed"
            }),
        );
    }
    json_response(StatusCode::CREATED, &view)
}

fn comment_issue(state: &mut Fake, headers: &HeaderMap, body: &Value) -> Response {
    if state.fault == Some("comment-error") {
        return problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
            "comment failed",
        );
    }
    let Some(key) = idempotency_key(headers) else {
        return problem(StatusCode::BAD_REQUEST, "Bad Request", "missing key");
    };
    let Some(id) = body.get("id").and_then(Value::as_str) else {
        return problem(StatusCode::BAD_REQUEST, "Bad Request", "missing id");
    };
    let comment_body = body
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if comment_body.chars().count() > 60_000 {
        if state.fault == Some("comment-limit-accepted") {
            return StatusCode::NO_CONTENT.into_response();
        }
        if state.fault == Some("comment-limit-400") {
            return problem(
                StatusCode::BAD_REQUEST,
                "Bad Request",
                "oversized body answered 400",
            );
        }
        return problem(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Payload Too Large",
            "body is over max_body_chars",
        );
    }
    if state.issue.as_ref().is_some_and(|issue| issue.id == id) {
        if state.comments.contains_key(key) && state.fault == Some("comment-repeat-error") {
            return problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "repeat comment failed",
            );
        }
        state.comments.entry(key.to_owned()).or_insert(comment_body);
        return StatusCode::NO_CONTENT.into_response();
    }
    problem(StatusCode::NOT_FOUND, "Not Found", "missing issue")
}

fn find_issue(state: &Fake, body: &Value) -> Response {
    let Some(destination) = body.get("destination").and_then(Value::as_str) else {
        return problem(
            StatusCode::BAD_REQUEST,
            "Bad Request",
            "missing destination",
        );
    };
    if destination != "QA" {
        return problem(StatusCode::NOT_FOUND, "Not Found", "outside destination");
    }
    let found = match (
        body.get("key").and_then(Value::as_str),
        body.get("url").and_then(Value::as_str),
    ) {
        (Some(key), None) => state.issue.as_ref().filter(|issue| issue.key == key),
        (None, Some(url)) => state.issue.as_ref().filter(|issue| issue.url == url),
        _ => return problem(StatusCode::BAD_REQUEST, "Bad Request", "one of key or url"),
    };
    if state.fault == Some("find-key-wrong") && body.get("key").is_some() {
        return json_response(StatusCode::OK, &other_view());
    }
    if state.fault == Some("find-url-wrong") && body.get("url").is_some() {
        return json_response(StatusCode::OK, &other_view());
    }
    if state.fault == Some("find-key-error") && body.get("key").is_some() {
        return problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
            "find by key failed",
        );
    }
    if state.fault == Some("find-url-error") && body.get("url").is_some() {
        return problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
            "find by URL failed",
        );
    }
    if state.fault == Some("find-missing-wrong")
        && body
            .get("key")
            .and_then(Value::as_str)
            .is_some_and(|key| key.starts_with("missing-"))
    {
        return json_response(StatusCode::OK, &other_view());
    }
    if state.fault == Some("find-missing-problem")
        && body
            .get("key")
            .and_then(Value::as_str)
            .is_some_and(|key| key.starts_with("missing-"))
    {
        return (
            StatusCode::NOT_FOUND,
            [("content-type", "text/html")],
            "<html>not found</html>",
        )
            .into_response();
    }
    match found {
        Some(issue) => json_response(StatusCode::OK, &issue.view()),
        None => problem(StatusCode::NOT_FOUND, "Not Found", "no such issue"),
    }
}

fn read_states(state: &Fake, body: &Value) -> Response {
    let Some(queries) = body.get("issues").and_then(Value::as_array) else {
        return problem(StatusCode::BAD_REQUEST, "Bad Request", "missing issues");
    };
    if queries.is_empty() || queries.len() > 2 {
        return problem(StatusCode::BAD_REQUEST, "Bad Request", "bad batch");
    }
    let mut results = Vec::new();
    for query in queries {
        let destination = query
            .get("destination")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let id = query.get("id").and_then(Value::as_str).unwrap_or_default();
        let found = state
            .issue
            .as_ref()
            .filter(|issue| issue.id == id && destination == "QA");
        if let Some(issue) = found {
            results.push(json!({"destination": destination, "id": id, "outcome": "found", "issue": issue.view()}));
        } else {
            results.push(json!({"destination": destination, "id": id, "outcome": "not_found"}));
        }
    }
    if state.fault == Some("states-wrong") {
        let mut replacement = json!({"destination": "QA", "id": "1", "outcome": "not_found"});
        if let Some(first) = results.first_mut() {
            *first = replacement.take();
        }
    }
    if state.fault == Some("states-second-found")
        && let Some(second) = results.get_mut(1)
    {
        let destination = second.get("destination").cloned().unwrap_or(Value::Null);
        let id = second.get("id").cloned().unwrap_or(Value::Null);
        let mut issue = other_view();
        if let Some(object) = issue.as_object_mut() {
            object.insert("id".to_owned(), id.clone());
        }
        *second = json!({
            "destination": destination,
            "id": id,
            "outcome": "found",
            "issue": issue
        });
    }
    if state.fault == Some("close-state-wrong")
        && state
            .issue
            .as_ref()
            .is_some_and(|issue| issue.state == "closed")
        && let Some(first) = results.first_mut()
    {
        let destination = first.get("destination").cloned().unwrap_or(Value::Null);
        let id = first.get("id").cloned().unwrap_or(Value::Null);
        *first = json!({"destination": destination, "id": id, "outcome": "not_found"});
    }
    if state.fault == Some("states-short") {
        results.clear();
    }
    json_response(StatusCode::OK, &json!({"results": results}))
}

fn close_issue(state: &mut Fake, body: &Value) -> Response {
    let Some(id) = body.get("id").and_then(Value::as_str) else {
        return problem(StatusCode::BAD_REQUEST, "Bad Request", "missing id");
    };
    let reason = body
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if state.fault == Some("close-completed-error") && reason == "completed" {
        return problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
            "close failed",
        );
    }
    if state.fault == Some("close-declined-error") && reason == "declined" {
        return problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
            "declined close failed",
        );
    }
    let Some(issue) = state.issue.as_mut() else {
        return problem(StatusCode::NOT_FOUND, "Not Found", "missing issue");
    };
    if issue.id != id {
        return problem(StatusCode::NOT_FOUND, "Not Found", "missing issue");
    }
    if reason == "completed"
        && issue.state == "closed"
        && state.fault == Some("close-completed-idempotency-error")
    {
        return problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
            "repeat close failed",
        );
    }
    if state.fault == Some("close-completed-ignored") && reason == "completed" {
        return StatusCode::NO_CONTENT.into_response();
    }
    if state.fault == Some("close-declined-ignored") && reason == "declined" {
        return StatusCode::NO_CONTENT.into_response();
    }
    if issue.state == "open" {
        "closed".clone_into(&mut issue.state);
        reason.clone_into(&mut issue.close_reason);
    }
    StatusCode::NO_CONTENT.into_response()
}

fn reopen_issue(state: &mut Fake, body: &Value) -> Response {
    let Some(id) = body.get("id").and_then(Value::as_str) else {
        return problem(StatusCode::BAD_REQUEST, "Bad Request", "missing id");
    };
    let Some(issue) = state.issue.as_mut() else {
        return problem(StatusCode::NOT_FOUND, "Not Found", "missing issue");
    };
    if issue.id != id {
        return problem(StatusCode::NOT_FOUND, "Not Found", "missing issue");
    }
    if state.fault == Some("reopen-ignored") && issue.state == "closed" {
        return StatusCode::NO_CONTENT.into_response();
    }
    if state.fault == Some("reopen-error") && issue.state == "closed" {
        return problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
            "reopen failed",
        );
    }
    if state.fault == Some("reopen-idempotency-error") && issue.state == "open" {
        return problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
            "repeat reopen failed",
        );
    }
    if issue.state == "closed" && issue.close_reason == "declined" {
        if state.fault == Some("reopen-declined-error") {
            return problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "declined reopen failed",
            );
        }
        if state.fault == Some("reopen-declined-ignored") {
            return StatusCode::NO_CONTENT.into_response();
        }
    }
    "open".clone_into(&mut issue.state);
    "none".clone_into(&mut issue.close_reason);
    StatusCode::NO_CONTENT.into_response()
}

async fn handle(
    State(state): State<Arc<Mutex<Fake>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let token = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let (expected, fault) = {
        let guard = state.lock().expect("the stub state locks");
        (guard.token.clone(), guard.fault)
    };
    if token != Some(expected.as_str()) {
        if fault == Some("describe-auth") {
            return json_response(
                StatusCode::OK,
                &json!({
                    "name": "Stub plugin",
                    "contract_version": "1.0",
                    "max_state_batch": 2,
                    "max_body_chars": 60000,
                }),
            );
        }
        let mut reply = problem(StatusCode::UNAUTHORIZED, "Unauthorized", "bad token");
        if let Some(headers) = reply.headers_mut().get_mut("www-authenticate") {
            *headers = "Bearer".parse().expect("a header value");
        }
        return reply;
    }
    let body: Value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or(Value::Null)
    };
    let path = uri.path();
    let mut state = state.lock().expect("the stub state locks");
    match (method.as_str(), path) {
        ("GET", "/v1/describe") => {
            let max_state_batch = if fault == Some("describe-single-batch") {
                1
            } else {
                2
            };
            json_response(
                StatusCode::OK,
                &json!({
                    "name": "Stub plugin",
                    "contract_version": "1.0",
                    "max_state_batch": max_state_batch,
                    "max_body_chars": 60000,
                }),
            )
        }
        ("POST", "/v1/issues") => create_issue(&mut state, &headers),
        ("POST", "/v1/issues/comment") => comment_issue(&mut state, &headers, &body),
        ("POST", "/v1/issues/find") => find_issue(&state, &body),
        ("POST", "/v1/issues/states") => read_states(&state, &body),
        ("POST", "/v1/issues/close") => close_issue(&mut state, &body),
        ("POST", "/v1/issues/reopen") => reopen_issue(&mut state, &body),
        _ => problem(StatusCode::NOT_FOUND, "Not Found", "unknown operation"),
    }
}

async fn stub_with_fault(
    token: &str,
    fault: Option<&'static str>,
) -> (String, tokio::task::JoinHandle<()>) {
    let state = Arc::new(Mutex::new(Fake::new(token, fault)));
    let app = Router::new().fallback(handle).with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("the stub binds");
    let port = listener.local_addr().expect("the stub has a port").port();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{port}"), task)
}

async fn stub(token: &str) -> (String, tokio::task::JoinHandle<()>) {
    stub_with_fault(token, None).await
}

#[tokio::test]
async fn the_check_passes_every_step_against_a_contract_plugin() {
    let (url, task) = stub(TOKEN).await;
    let report = tracker_check(&url, "QA", TOKEN)
        .await
        .expect("the inputs are valid");
    assert!(report.passed(), "{report:?}");
    assert_eq!(report.plugin_name.as_deref(), Some("Stub plugin"));
    let joined = report.lines.join("\n");
    for expected in [
        "ok   describe:",
        "ok   describe auth:",
        "ok   create issue:",
        "ok   create issue idempotency:",
        "ok   find by key:",
        "ok   find by URL:",
        "ok   read states:",
        "ok   comment:",
        "ok   comment idempotency:",
        "ok   comment body limit:",
        "ok   close completed:",
        "ok   close completed idempotency:",
        "ok   reopen:",
        "ok   reopen idempotency:",
        "ok   close declined:",
        "ok   close none:",
        "ok   find missing issue:",
    ] {
        assert!(joined.contains(expected), "missing {expected}: {joined}");
    }
    task.abort();
}

#[tokio::test]
async fn the_check_skips_the_missing_id_probe_when_the_state_batch_is_one() {
    let (url, task) = stub_with_fault(TOKEN, Some("describe-single-batch")).await;
    let report = tracker_check(&url, "QA", TOKEN)
        .await
        .expect("the inputs are valid");
    assert!(report.passed(), "{report:?}");
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.contains("ok   read states: 1 results in request order")),
        "{report:?}"
    );
    task.abort();
}

#[tokio::test]
async fn a_refused_connection_names_the_step_and_never_the_token() {
    let (url, task) = stub(TOKEN).await;
    let report = tracker_check(&url, "QA", "wrong-secret-token")
        .await
        .expect("the inputs are valid");
    assert!(!report.passed());
    let failure = report.failure.as_deref().expect("a failure");
    assert!(failure.starts_with("FAIL describe:"), "{failure}");
    assert!(failure.contains("401"), "{failure}");
    assert!(!format!("{report:?}").contains("wrong-secret-token"));
    assert_eq!(report.lines, Vec::<String>::new());
    task.abort();
}

#[tokio::test]
async fn the_input_rules_refuse_bad_urls_destinations_and_tokens() {
    assert_eq!(
        validate_tracker_check_inputs("http://127.0.0.1:8081/", "QA").expect("a valid url"),
        "http://127.0.0.1:8081",
        "the URL is normalized"
    );
    for (url, destination) in [
        ("ftp://127.0.0.1", "QA"),
        ("http://", "QA"),
        ("http://127.0.0.1", ""),
        ("http://127.0.0.1", "bad\u{1}destination"),
    ] {
        assert!(
            validate_tracker_check_inputs(url, destination).is_err(),
            "{url} {destination:?}"
        );
    }
    let empty = tracker_check("http://127.0.0.1:1", "QA", "")
        .await
        .expect_err("an empty token is refused");
    assert!(empty.contains("token"), "{empty}");
    let bad = tracker_check("http://127.0.0.1:1", "QA", "bad\ntoken")
        .await
        .expect_err("a token with a control character is refused");
    assert!(bad.contains("token"), "{bad}");
}

#[tokio::test]
async fn the_check_reports_each_failed_step() {
    for (fault, expected) in [
        ("describe-auth", "FAIL describe auth:"),
        ("create-error", "FAIL create issue:"),
        ("create-wrong-state", "FAIL create issue:"),
        (
            "create-idempotency-duplicate",
            "FAIL create issue idempotency:",
        ),
        ("create-idempotency-error", "FAIL create issue idempotency:"),
        ("create-idempotency-key", "FAIL create issue idempotency:"),
        ("create-idempotency-url", "FAIL create issue idempotency:"),
        ("find-key-wrong", "FAIL find by key:"),
        ("find-url-wrong", "FAIL find by URL:"),
        ("find-key-error", "FAIL find by key:"),
        ("find-url-error", "FAIL find by URL:"),
        ("states-wrong", "FAIL read states:"),
        ("states-second-found", "FAIL read states:"),
        ("states-short", "FAIL read states:"),
        ("comment-error", "FAIL comment:"),
        ("comment-repeat-error", "FAIL comment idempotency:"),
        ("comment-limit-accepted", "FAIL comment body limit:"),
        ("comment-limit-400", "FAIL comment body limit:"),
        ("close-completed-error", "FAIL close completed:"),
        ("close-completed-ignored", "FAIL close completed:"),
        ("close-state-wrong", "FAIL close completed:"),
        (
            "close-completed-idempotency-error",
            "FAIL close completed idempotency:",
        ),
        ("reopen-ignored", "FAIL reopen:"),
        ("reopen-error", "FAIL reopen:"),
        ("reopen-idempotency-error", "FAIL reopen idempotency:"),
        ("close-declined-error", "FAIL close declined:"),
        ("close-declined-ignored", "FAIL close declined:"),
        ("reopen-declined-error", "FAIL reopen after declined:"),
        ("reopen-declined-ignored", "FAIL reopen after declined:"),
        ("find-missing-wrong", "FAIL find missing issue:"),
        ("find-missing-problem", "FAIL find missing issue:"),
    ] {
        let (url, task) = stub_with_fault(TOKEN, Some(fault)).await;
        let report = tracker_check(&url, "QA", TOKEN)
            .await
            .expect("the inputs are valid");
        assert!(!report.passed(), "{fault}");
        let failure = report.failure.expect("a failed step");
        assert!(
            failure.starts_with(expected),
            "{fault}: expected {expected}, got {failure}"
        );
        task.abort();
    }
}
