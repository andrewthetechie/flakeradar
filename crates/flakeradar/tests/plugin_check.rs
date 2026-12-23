//! The plugin contract check command against a stateful in-process stub.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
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
}

impl Fake {
    fn new(token: &str) -> Self {
        Self {
            issue: None,
            next_id: 1,
            creates: HashMap::new(),
            comments: HashMap::new(),
            token: token.to_owned(),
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
    let expected = state.lock().expect("the stub state locks").token.clone();
    if token != Some(expected.as_str()) {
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
        ("GET", "/v1/describe") => json_response(
            StatusCode::OK,
            &json!({
                "name": "Stub plugin",
                "contract_version": "1.0",
                "max_state_batch": 2,
                "max_body_chars": 60000,
            }),
        ),
        ("POST", "/v1/issues") => {
            let Some(key) = headers
                .get("idempotency-key")
                .and_then(|value| value.to_str().ok())
            else {
                return problem(StatusCode::BAD_REQUEST, "Bad Request", "missing key");
            };
            if let Some(existing) = state.creates.get(key).cloned() {
                return json_response(StatusCode::CREATED, &existing);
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
            json_response(StatusCode::CREATED, &view)
        }
        ("POST", "/v1/issues/comment") => {
            let Some(key) = headers
                .get("idempotency-key")
                .and_then(|value| value.to_str().ok())
            else {
                return problem(StatusCode::BAD_REQUEST, "Bad Request", "missing key");
            };
            let Some(id) = body.get("id").and_then(Value::as_str) else {
                return problem(StatusCode::BAD_REQUEST, "Bad Request", "missing id");
            };
            if state.issue.as_ref().is_some_and(|issue| issue.id == id) {
                let body = body
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                state.comments.entry(key.to_owned()).or_insert(body);
                return StatusCode::NO_CONTENT.into_response();
            }
            problem(StatusCode::NOT_FOUND, "Not Found", "missing issue")
        }
        ("POST", "/v1/issues/find") => {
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
            match found {
                Some(issue) => json_response(StatusCode::OK, &issue.view()),
                None => problem(StatusCode::NOT_FOUND, "Not Found", "no such issue"),
            }
        }
        ("POST", "/v1/issues/states") => {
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
                    results.push(
                        json!({"destination": destination, "id": id, "outcome": "not_found"}),
                    );
                }
            }
            json_response(StatusCode::OK, &json!({"results": results}))
        }
        ("POST", "/v1/issues/close") => {
            let Some(id) = body.get("id").and_then(Value::as_str) else {
                return problem(StatusCode::BAD_REQUEST, "Bad Request", "missing id");
            };
            let reason = body
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let Some(issue) = state.issue.as_mut() else {
                return problem(StatusCode::NOT_FOUND, "Not Found", "missing issue");
            };
            if issue.id != id {
                return problem(StatusCode::NOT_FOUND, "Not Found", "missing issue");
            }
            if issue.state == "open" {
                issue.state = "closed".to_owned();
                issue.close_reason = reason.to_owned();
            }
            StatusCode::NO_CONTENT.into_response()
        }
        ("POST", "/v1/issues/reopen") => {
            let Some(id) = body.get("id").and_then(Value::as_str) else {
                return problem(StatusCode::BAD_REQUEST, "Bad Request", "missing id");
            };
            let Some(issue) = state.issue.as_mut() else {
                return problem(StatusCode::NOT_FOUND, "Not Found", "missing issue");
            };
            if issue.id != id {
                return problem(StatusCode::NOT_FOUND, "Not Found", "missing issue");
            }
            issue.state = "open".to_owned();
            issue.close_reason = "none".to_owned();
            StatusCode::NO_CONTENT.into_response()
        }
        _ => problem(StatusCode::NOT_FOUND, "Not Found", "unknown operation"),
    }
}

async fn stub(token: &str) -> (String, tokio::task::JoinHandle<()>) {
    let state = Arc::new(Mutex::new(Fake::new(token)));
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
    assert!(report.lines.is_empty());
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
    assert!(tracker_check("http://127.0.0.1:1", "QA", "").await.is_err());
    assert!(
        tracker_check("http://127.0.0.1:1", "QA", "bad\ntoken")
            .await
            .is_err()
    );
}
