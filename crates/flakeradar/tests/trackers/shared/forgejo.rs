//! The Forgejo stub for the shared Tracker suite.

// Rust guideline compliant 2026-07-21

use serde_json::{Value as Json, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{IssueModel, RequestKind};

/// Mounts a request on one exact path.
async fn mount(
    server: &MockServer,
    method_name: &str,
    request_path: &str,
    response: ResponseTemplate,
) {
    Mock::given(method(method_name))
        .and(path(request_path.to_owned()))
        .respond_with(response)
        .mount(server)
        .await;
}

/// Adds headers to a response template.
fn with_headers(mut response: ResponseTemplate, headers: &[(&str, &str)]) -> ResponseTemplate {
    for (name, value) in headers {
        response = response.insert_header(*name, *value);
    }
    response
}

fn api_path(rest: &str) -> String {
    format!("/api/v1{rest}")
}

fn labels_path(destination: &str) -> String {
    api_path(&format!("/repos/{destination}/labels"))
}

fn create_path(destination: &str) -> String {
    api_path(&format!("/repos/{destination}/issues"))
}

fn issue_path(destination: &str, issue_id: &str) -> String {
    api_path(&format!("/repos/{destination}/issues/{issue_id}"))
}

fn comments_path(destination: &str, issue_id: &str) -> String {
    api_path(&format!("/repos/{destination}/issues/{issue_id}/comments"))
}

fn pinned_path(destination: &str) -> String {
    api_path(&format!("/repos/{destination}/issues/pinned"))
}

fn issue_body(destination: &str, issue_id: i64, model: IssueModel, url: &str) -> Json {
    let labels = match model {
        IssueModel::ClosedDeclined => json!([{"id": 2, "name": "wontfix"}]),
        IssueModel::Open | IssueModel::ClosedCompleted => json!([]),
    };
    let state = match model {
        IssueModel::Open => "open",
        IssueModel::ClosedCompleted | IssueModel::ClosedDeclined => "closed",
    };
    json!({
        "id": issue_id,
        "number": issue_id,
        "state": state,
        "html_url": url,
        "labels": labels,
        "repository": {"full_name": destination},
        "pull_request": null
    })
}

pub(super) async fn mount_create_ok(
    server: &MockServer,
    destination: &str,
    issue_id: i32,
    url: &str,
) {
    mount(
        server,
        "GET",
        &labels_path(destination),
        ResponseTemplate::new(200).set_body_json(json!([{"id": 1, "name": "flakeradar"}])),
    )
    .await;
    let body = json!({
        "id": issue_id,
        "number": issue_id,
        "state": "open",
        "html_url": url,
        "labels": [{"id": 1, "name": "flakeradar"}],
        "repository": {"full_name": destination},
        "pull_request": null
    });
    mount(
        server,
        "POST",
        &create_path(destination),
        ResponseTemplate::new(201).set_body_json(body),
    )
    .await;
}

pub(super) async fn mount_create_fails(
    server: &MockServer,
    destination: &str,
    status: u16,
    headers: &[(&str, &str)],
) {
    let response = with_headers(
        ResponseTemplate::new(status).set_body_json(json!({"message": "refused"})),
        headers,
    );
    mount(server, "GET", &labels_path(destination), response.clone()).await;
    mount(server, "POST", &create_path(destination), response).await;
}

pub(super) async fn mount_comment_ok(server: &MockServer, destination: &str, issue_id: &str) {
    mount(
        server,
        "POST",
        &comments_path(destination, issue_id),
        ResponseTemplate::new(201).set_body_json(json!({"id": 1, "body": "ok"})),
    )
    .await;
}

pub(super) async fn mount_close_ok(server: &MockServer, destination: &str, issue_id: &str) {
    mount(
        server,
        "PATCH",
        &issue_path(destination, issue_id),
        ResponseTemplate::new(201).set_body_json(json!({
            "number": 1,
            "state": "closed",
            "labels": []
        })),
    )
    .await;
}

pub(super) async fn mount_reopen_ok(server: &MockServer, destination: &str, issue_id: &str) {
    mount(
        server,
        "PATCH",
        &issue_path(destination, issue_id),
        ResponseTemplate::new(201).set_body_json(json!({
            "number": 1,
            "state": "open",
            "labels": []
        })),
    )
    .await;
}

pub(super) async fn mount_issue(
    server: &MockServer,
    destination: &str,
    issue_id: &str,
    model: IssueModel,
    url: &str,
) {
    let number: i64 = issue_id.parse().expect("a numeric Forgejo issue id");
    mount(
        server,
        "GET",
        &issue_path(destination, issue_id),
        ResponseTemplate::new(200).set_body_json(issue_body(destination, number, model, url)),
    )
    .await;
}

pub(super) async fn mount_issue_moved_unreadable(
    server: &MockServer,
    destination: &str,
    issue_id: &str,
) {
    mount(
        server,
        "GET",
        &issue_path(destination, issue_id),
        ResponseTemplate::new(307).insert_header(
            "location",
            api_path(&format!("/repos/other/app/issues/{issue_id}")),
        ),
    )
    .await;
    mount(
        server,
        "GET",
        &issue_path("other/app", issue_id),
        ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"})),
    )
    .await;
}

pub(super) async fn mount_issue_cross_origin_redirect(
    server: &MockServer,
    destination: &str,
    issue_id: &str,
) {
    mount(
        server,
        "GET",
        &issue_path(destination, issue_id),
        ResponseTemplate::new(302)
            .insert_header("location", "https://elsewhere.example/other/app/issues/1"),
    )
    .await;
}

pub(super) async fn mount_issue_redirect_fails(
    server: &MockServer,
    destination: &str,
    issue_id: &str,
    status: u16,
) {
    mount(
        server,
        "GET",
        &issue_path(destination, issue_id),
        ResponseTemplate::new(307).insert_header(
            "location",
            api_path(&format!("/repos/other/app/issues/{issue_id}")),
        ),
    )
    .await;
    mount(
        server,
        "GET",
        &issue_path("other/app", issue_id),
        ResponseTemplate::new(status).set_body_json(json!({"message": "refused"})),
    )
    .await;
}

pub(super) async fn mount_create_cross_origin_redirect(server: &MockServer, destination: &str) {
    mount(
        server,
        "GET",
        &labels_path(destination),
        ResponseTemplate::new(200).set_body_json(json!([{"id": 1, "name": "flakeradar"}])),
    )
    .await;
    mount(
        server,
        "POST",
        &create_path(destination),
        ResponseTemplate::new(302)
            .insert_header("location", "https://elsewhere.example/other/app/issues/1"),
    )
    .await;
}

pub(super) async fn mount_issue_missing(server: &MockServer, destination: &str, issue_id: &str) {
    mount(
        server,
        "GET",
        &issue_path(destination, issue_id),
        ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"})),
    )
    .await;
}

pub(super) async fn mount_issue_fails(
    server: &MockServer,
    destination: &str,
    issue_id: &str,
    status: u16,
    headers: &[(&str, &str)],
) {
    let response = with_headers(
        ResponseTemplate::new(status).set_body_json(json!({"message": "refused"})),
        headers,
    );
    mount(server, "GET", &issue_path(destination, issue_id), response).await;
}

pub(super) async fn mount_destination(server: &MockServer, destination: &str, readable: bool) {
    let response = if readable {
        ResponseTemplate::new(200).set_body_json(json!([]))
    } else {
        ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"}))
    };
    mount(server, "GET", &pinned_path(destination), response).await;
}

pub(super) async fn mount_connection_ok(server: &MockServer, _login: &str) {
    mount(
        server,
        "GET",
        &api_path("/repos/issues/search"),
        ResponseTemplate::new(200).set_body_json(json!([])),
    )
    .await;
}

pub(super) async fn mount_connection_fails(server: &MockServer, status: u16) {
    mount(
        server,
        "GET",
        &api_path("/repos/issues/search"),
        ResponseTemplate::new(status).set_body_json(json!({"message": "refused"})),
    )
    .await;
}

/// Parses a request JSON object.
fn object(request: &Request) -> Json {
    serde_json::from_slice(&request.body).expect("the request body is JSON")
}

pub(super) fn created_parts(request: &Request) -> (String, String, String) {
    let body = object(request);
    let title = body
        .get("title")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_owned();
    let description = body
        .get("body")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_owned();
    let label = body
        .get("labels")
        .and_then(Json::as_array)
        .filter(|labels| !labels.is_empty())
        .map_or("", |_| "flakeradar")
        .to_owned();
    (title, description, label)
}

pub(super) fn note_body(request: &Request) -> String {
    object(request)
        .get("body")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_owned()
}

pub(super) fn credential_ok(request: &Request, token: &str) -> bool {
    request
        .headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == format!("Bearer {token}"))
}

pub(super) fn request_kind(request: &Request) -> RequestKind {
    let method_name = request.method.as_str();
    let request_path = request.url.path();
    if method_name == "GET" && request_path == "/api/v1/repos/issues/search" {
        return RequestKind::Connection;
    }
    if method_name == "POST" && request_path.ends_with("/comments") {
        return RequestKind::Comment;
    }
    if method_name == "POST" && request_path.ends_with("/issues") {
        return RequestKind::Create;
    }
    if method_name == "POST"
        && (request_path.ends_with("/labels") || request_path.contains("/labels/"))
    {
        return RequestKind::Other;
    }
    if method_name == "PATCH" && request_path.contains("/issues/") {
        let body = object(request);
        return match body.get("state").and_then(Json::as_str) {
            Some("open") => RequestKind::Reopen,
            _ => RequestKind::Close,
        };
    }
    if method_name == "GET" && request_path.ends_with("/issues/pinned") {
        return RequestKind::DestinationRead;
    }
    if method_name == "GET" && request_path.starts_with("/api/v1/repos/") {
        if request_path.ends_with("/labels") {
            return RequestKind::Other;
        }
        if request_path.contains("/issues/") {
            return RequestKind::IssueRead;
        }
    }
    RequestKind::Other
}
