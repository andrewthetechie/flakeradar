//! The GitLab stub for the shared Tracker suite.

// Rust guideline compliant 2026-07-21

use form_urlencoded::byte_serialize;
use serde_json::{Value as Json, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{IssueModel, RequestKind};

fn encoded(destination: &str) -> String {
    byte_serialize(destination.as_bytes()).collect()
}

fn project_path(destination: &str) -> String {
    format!("/api/v4/projects/{}", encoded(destination))
}

/// Mounts a GET or other method on one exact path.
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

fn with_headers(mut response: ResponseTemplate, headers: &[(&str, &str)]) -> ResponseTemplate {
    for (name, value) in headers {
        response = response.insert_header(*name, *value);
    }
    response
}

/// A GitLab error body in the shape the API sends for `status`.
fn error_body(status: u16) -> Json {
    match status {
        401 => json!({
            "error": "invalid_token",
            "error_description": "Token is expired. You can either do re-authorization or token refresh.",
        }),
        403 => json!({
            "error": "insufficient_scope",
            "error_description": "The request requires higher privileges than provided by the access token.",
            "scope": "ai_workflows mcp api",
        }),
        _ => json!({"message": "refused"}),
    }
}

fn issue_json(destination: &str, iid: i32, state: &str, labels: &[&str], url: &str) -> Json {
    json!({
        "id": 10_000 + iid,
        "iid": iid,
        "project_id": 4,
        "title": "FlakeRadar issue",
        "description": "body",
        "state": state,
        "labels": labels,
        "moved_to_id": null,
        "web_url": url,
        "references": {
            "short": format!("#{iid}"),
            "relative": format!("#{iid}"),
            "full": format!("{destination}#{iid}"),
        },
        "type": "ISSUE",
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
        "POST",
        &format!("{}/issues", project_path(destination)),
        ResponseTemplate::new(201).set_body_json(issue_json(
            destination,
            issue_id,
            "opened",
            &[],
            url,
        )),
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
        ResponseTemplate::new(status).set_body_json(error_body(status)),
        headers,
    );
    mount(
        server,
        "POST",
        &format!("{}/issues", project_path(destination)),
        response,
    )
    .await;
}

pub(super) async fn mount_comment_ok(server: &MockServer, destination: &str, issue_id: &str) {
    mount(
        server,
        "POST",
        &format!("{}/issues/{issue_id}/notes", project_path(destination)),
        ResponseTemplate::new(201).set_body_json(json!({
            "id": 301,
            "body": "ok",
            "noteable_iid": issue_id.parse::<i32>().unwrap_or_default(),
        })),
    )
    .await;
}

pub(super) async fn mount_close_ok(server: &MockServer, destination: &str, issue_id: &str) {
    mount(
        server,
        "PUT",
        &format!("{}/issues/{issue_id}", project_path(destination)),
        ResponseTemplate::new(200).set_body_json(json!({
            "iid": issue_id.parse::<i32>().unwrap_or_default(),
            "state": "closed",
        })),
    )
    .await;
}

pub(super) async fn mount_reopen_ok(server: &MockServer, destination: &str, issue_id: &str) {
    mount(
        server,
        "PUT",
        &format!("{}/issues/{issue_id}", project_path(destination)),
        ResponseTemplate::new(200).set_body_json(json!({
            "iid": issue_id.parse::<i32>().unwrap_or_default(),
            "state": "opened",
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
    let iid = issue_id.parse::<i32>().expect("a GitLab issue iid");
    let (state, labels) = match model {
        IssueModel::Open => ("opened", &[][..]),
        IssueModel::ClosedCompleted => ("closed", &[][..]),
        IssueModel::ClosedDeclined => ("closed", &["wontfix"][..]),
    };
    mount(
        server,
        "GET",
        &format!("{}/issues/{issue_id}", project_path(destination)),
        ResponseTemplate::new(200).set_body_json(issue_json(destination, iid, state, labels, url)),
    )
    .await;
}

pub(super) async fn mount_issue_moved_unreadable(
    server: &MockServer,
    destination: &str,
    issue_id: &str,
) {
    let iid = issue_id.parse::<i32>().expect("a GitLab issue iid");
    let mut body = issue_json(destination, iid, "closed", &[], "");
    if let Some(object) = body.as_object_mut() {
        object.insert("moved_to_id".to_owned(), json!(92));
    }
    mount(
        server,
        "GET",
        &format!("{}/issues/{issue_id}", project_path(destination)),
        ResponseTemplate::new(200).set_body_json(body),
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
        &format!("{}/issues/{issue_id}", project_path(destination)),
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
        &format!("{}/issues/{issue_id}", project_path(destination)),
        ResponseTemplate::new(302).insert_header(
            "location",
            format!("{}/issues/{issue_id}", project_path("other/app")),
        ),
    )
    .await;
    mount(
        server,
        "GET",
        &format!("{}/issues/{issue_id}", project_path("other/app")),
        ResponseTemplate::new(status).set_body_json(json!({"message": "refused"})),
    )
    .await;
}

pub(super) async fn mount_create_cross_origin_redirect(server: &MockServer, destination: &str) {
    mount(
        server,
        "POST",
        &format!("{}/issues", project_path(destination)),
        ResponseTemplate::new(302)
            .insert_header("location", "https://elsewhere.example/other/app/issues/1"),
    )
    .await;
}

pub(super) async fn mount_issue_missing(server: &MockServer, destination: &str, issue_id: &str) {
    mount(
        server,
        "GET",
        &format!("{}/issues/{issue_id}", project_path(destination)),
        ResponseTemplate::new(404).set_body_json(json!({"message": "404 Not found"})),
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
        ResponseTemplate::new(status).set_body_json(error_body(status)),
        headers,
    );
    mount(
        server,
        "GET",
        &format!("{}/issues/{issue_id}", project_path(destination)),
        response,
    )
    .await;
}

pub(super) async fn mount_destination(server: &MockServer, destination: &str, readable: bool) {
    let response = if readable {
        ResponseTemplate::new(200).set_body_json(json!({
            "id": 4,
            "path_with_namespace": destination,
            "issues_enabled": true,
            "issues_access_level": "enabled",
        }))
    } else {
        ResponseTemplate::new(404).set_body_json(json!({"message": "404 Project Not Found"}))
    };
    mount(server, "GET", &project_path(destination), response).await;
}

pub(super) async fn mount_connection_ok(server: &MockServer, login: &str) {
    mount(
        server,
        "GET",
        "/api/v4/user",
        ResponseTemplate::new(200).set_body_json(json!({
            "id": 1,
            "username": login,
            "name": "Test User",
        })),
    )
    .await;
}

pub(super) async fn mount_connection_fails(server: &MockServer, status: u16) {
    mount(
        server,
        "GET",
        "/api/v4/user",
        ResponseTemplate::new(status).set_body_json(json!({"message": "refused"})),
    )
    .await;
}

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
        .get("description")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_owned();
    let label = match body.get("labels") {
        Some(Json::String(text)) => text.split(',').next().unwrap_or_default().trim().to_owned(),
        Some(Json::Array(labels)) => labels
            .first()
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_owned(),
        _ => String::new(),
    };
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
    if request_path == "/api/v4/user" {
        return RequestKind::Connection;
    }
    if method_name == "POST" && request_path.ends_with("/notes") {
        return RequestKind::Comment;
    }
    if method_name == "POST" && request_path.ends_with("/issues") {
        return RequestKind::Create;
    }
    if method_name == "PUT" && request_path.contains("/issues/") {
        let body = object(request);
        return match body.get("state_event").and_then(Json::as_str) {
            Some("reopen") => RequestKind::Reopen,
            _ => RequestKind::Close,
        };
    }
    if method_name == "GET" && request_path.starts_with("/api/v4/projects/") {
        return if request_path.contains("/issues/") {
            RequestKind::IssueRead
        } else {
            RequestKind::DestinationRead
        };
    }
    RequestKind::Other
}
