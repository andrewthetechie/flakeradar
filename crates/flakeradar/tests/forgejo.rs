//! Forgejo adapter tests against a real container and documented stub answers.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a stub, container or assertion failure is the test failing loudly"
)]

use std::sync::atomic::{AtomicUsize, Ordering};

use flakeradar::settings::Secret;
use flakeradar::trackers::forgejo::{Answer, Api, ForgejoTracker, Success, TransportError};
use flakeradar::trackers::http::Http;
use flakeradar::trackers::policy::Verdict;
use flakeradar::trackers::{
    CloseReason, CreateIssue, IssueOutcome, IssueRef, Tracker, TrackerLimits,
};
use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::trackers::TrackerRow;
use flakeradar_test_support::CapturedLog;
use reqwest::Method;
use serde_json::{Value as Json, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REAL_URL_ENV: &str = "FLAKERADAR_TEST_FORGEJO_URL";
const REAL_ADMIN_ENV: &str = "FLAKERADAR_TEST_FORGEJO_ADMIN_TOKEN";
const REAL_TOKEN_ENV: &str = "FLAKERADAR_TEST_FORGEJO_TOKEN";

static REPO_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn row(address: &str) -> TrackerRow {
    TrackerRow {
        id: 1,
        name: "Forgejo".to_owned(),
        kind: TrackerKind::Forgejo,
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

fn tracker_at(address: &str, token: &str) -> ForgejoTracker {
    ForgejoTracker::new(
        row(address),
        Secret::new(token),
        Http::new().expect("the HTTP client builds"),
    )
    .expect("the Forgejo tracker builds")
}

fn issue_ref(destination: &str, issue_id: &str) -> IssueRef {
    IssueRef {
        tracker_id: 1,
        destination: destination.to_owned(),
        issue_id: issue_id.to_owned(),
        key: issue_id.to_owned(),
        url: String::new(),
    }
}

struct Real {
    base: String,
    owner: String,
    admin: String,
    token: String,
}

async fn real_forgejo() -> Option<Real> {
    let base = std::env::var(REAL_URL_ENV).ok()?;
    let admin = std::env::var(REAL_ADMIN_ENV).ok()?;
    let token = std::env::var(REAL_TOKEN_ENV).ok()?;
    let base = base.trim_end_matches('/').to_owned();
    let user = reqwest::Client::new()
        .get(format!("{base}/api/v1/user"))
        .header("Authorization", format!("token {admin}"))
        .send()
        .await
        .expect("the admin token reads its user")
        .error_for_status()
        .expect("the admin user answers")
        .json::<Json>()
        .await
        .expect("the admin user is JSON");
    let owner = user
        .get("login")
        .and_then(Json::as_str)
        .expect("the admin user has a login")
        .to_owned();
    Some(Real {
        base,
        owner,
        admin,
        token,
    })
}

async fn admin_call(real: &Real, method: Method, route: &str, body: Option<Json>) -> Json {
    let mut request = reqwest::Client::new()
        .request(method, format!("{}{route}", real.base))
        .header("Authorization", format!("token {}", real.admin));
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.expect("the admin request answers");
    let status = response.status();
    let text = response.text().await.expect("the answer is text");
    assert!(
        status.is_success(),
        "admin {route} answered {status}: {text}"
    );
    if text.is_empty() {
        Json::Null
    } else {
        serde_json::from_str(&text).expect("the admin answer is JSON")
    }
}

async fn create_repo(real: &Real, name: &str) -> String {
    let suffix = REPO_COUNTER.fetch_add(1, Ordering::SeqCst);
    let repo = format!("{name}-{}-{suffix}", std::process::id());
    let reply = reqwest::Client::new()
        .post(format!("{}/api/v1/user/repos", real.base))
        .header("Authorization", format!("token {}", real.admin))
        .json(&json!({"name": repo, "auto_init": true, "default_branch": "main"}))
        .send()
        .await
        .expect("the repo create request answers");
    let status = reply.status();
    let text = reply.text().await.expect("the repo answer is text");
    assert!(
        status.is_success(),
        "repo creation answered {status}: {text}"
    );
    format!("{}/{}", real.owner, repo)
}

async fn mount(server: &MockServer, method_name: &str, route: &str, response: ResponseTemplate) {
    Mock::given(method(method_name))
        .and(path(route.to_owned()))
        .respond_with(response)
        .mount(server)
        .await;
}

async fn mount_query(
    server: &MockServer,
    method_name: &str,
    route: &str,
    key: &str,
    value: &str,
    response: ResponseTemplate,
) {
    Mock::given(method(method_name))
        .and(path(route.to_owned()))
        .and(query_param(key, value))
        .respond_with(response)
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_real_forgejo_check_connection_uses_an_issue_scoped_token() {
    let Some(real) = real_forgejo().await else {
        return;
    };
    let tracker = tracker_at(&real.base, &real.token);
    assert_eq!(
        tracker
            .check_connection()
            .await
            .expect("a write:issue token answers"),
        "Connected"
    );
    assert_eq!(
        tracker.limits(),
        TrackerLimits {
            title_max_chars: 255,
            body_max_chars: 65_536,
            state_batch: 1,
        }
    );

    let bad = tracker_at(&real.base, "definitely-not-a-token");
    let error = bad
        .check_connection()
        .await
        .expect_err("an invalid token is refused");
    assert_eq!(error.verdict, Verdict::Unauthorized);
    assert_eq!(error.status, Some(401));
    assert!(
        error.detail.contains("Forgejo answered 401"),
        "{}",
        error.detail
    );
    assert!(
        !error.detail.contains("definitely-not-a-token"),
        "the token never reaches the detail: {}",
        error.detail
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one lifecycle test walks label creation, issue reads, notes and every close reason"
)]
async fn a_real_forgejo_issue_lifecycle_moves_through_every_state() {
    let Some(real) = real_forgejo().await else {
        return;
    };
    let destination = create_repo(&real, "lifecycle").await;
    let tracker = tracker_at(&real.base, &real.token);

    let created = tracker
        .create_issue(CreateIssue {
            destination: &destination,
            title: "[FlakeRadar] Flaky test: a::b",
            body: "body with `/close` and @octocat",
            label: "flakeradar",
        })
        .await
        .expect("the issue creates");
    assert_eq!(created.issue_id, "1");
    assert_eq!(created.key, "#1");
    assert_eq!(created.url, format!("{}/{destination}/issues/1", real.base));

    let labels = admin_call(
        &real,
        Method::GET,
        &format!("/api/v1/repos/{destination}/labels"),
        None,
    )
    .await;
    let labels = labels.as_array().expect("a label list");
    assert_eq!(labels.len(), 1, "the missing label was created once");
    assert_eq!(labels[0]["name"], json!("flakeradar"));
    let label_id = labels[0]["id"].as_i64().expect("a label id");

    let second = tracker
        .create_issue(CreateIssue {
            destination: &destination,
            title: "second",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the second issue creates");
    assert_eq!(second.issue_id, "2");
    let labels_again = admin_call(
        &real,
        Method::GET,
        &format!("/api/v1/repos/{destination}/labels"),
        None,
    )
    .await;
    assert_eq!(
        labels_again.as_array().map(Vec::len),
        Some(1),
        "an existing label is reused"
    );
    let issue = admin_call(
        &real,
        Method::GET,
        &format!("/api/v1/repos/{destination}/issues/1"),
        None,
    )
    .await;
    assert!(
        issue["labels"]
            .as_array()
            .expect("labels")
            .iter()
            .any(|label| label["id"] == json!(label_id)),
        "the created issue carries the label: {issue}"
    );

    let reference = IssueRef {
        tracker_id: 1,
        destination: destination.clone(),
        issue_id: "1".to_owned(),
        key: "1".to_owned(),
        url: created.url.clone(),
    };
    tracker
        .comment(&reference, "a harmless note")
        .await
        .expect("the comment lands");
    let states = tracker
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("the issue reads");
    assert!(
        matches!(
            states.first(),
            Some(IssueOutcome::Open(found)) if found.key == "#1" && found.destination == destination
        ),
        "{states:?}"
    );

    tracker
        .close(&reference, CloseReason::Completed)
        .await
        .expect("the close lands");
    let states = tracker
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("the closed issue reads");
    assert!(
        matches!(
            states.first(),
            Some(IssueOutcome::Closed {
                reason: CloseReason::Completed,
                ..
            })
        ),
        "{states:?}"
    );

    tracker.reopen(&reference).await.expect("the reopen lands");
    let states = tracker
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("the reopened issue reads");
    assert!(matches!(states.first(), Some(IssueOutcome::Open(_))));

    tracker
        .close(&reference, CloseReason::Declined)
        .await
        .expect("the declined close lands");
    let states = tracker
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("the declined issue reads");
    assert!(
        matches!(
            states.first(),
            Some(IssueOutcome::Closed {
                reason: CloseReason::Declined,
                issue
            }) if issue.state == IssueState::Declined
        ),
        "{states:?}"
    );

    tracker.reopen(&reference).await.expect("the reopen lands");
    tracker
        .close(&reference, CloseReason::Completed)
        .await
        .expect("a completed close clears the declined label");
    let issue = admin_call(
        &real,
        Method::GET,
        &format!("/api/v1/repos/{destination}/issues/1"),
        None,
    )
    .await;
    assert!(
        issue["labels"]
            .as_array()
            .expect("labels")
            .iter()
            .all(|label| label["name"] != json!("wontfix")),
        "a completed close removes the declined label: {issue}"
    );
    let states = tracker
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("the re-closed issue reads");
    assert!(
        matches!(
            states.first(),
            Some(IssueOutcome::Closed {
                reason: CloseReason::Completed,
                ..
            })
        ),
        "{states:?}"
    );

    tracker.reopen(&reference).await.expect("the reopen lands");
    tracker
        .close(&reference, CloseReason::NoReason)
        .await
        .expect("a plain close lands");
    let states = tracker
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("the closed issue reads");
    assert!(matches!(
        states.first(),
        Some(IssueOutcome::Closed {
            reason: CloseReason::Completed,
            ..
        })
    ));

    let bad_id = issue_ref(&destination, "not-a-number");
    let states = tracker
        .read_states(std::slice::from_ref(&bad_id))
        .await
        .expect("an unusable stored id is unchanged");
    assert!(matches!(states.first(), Some(IssueOutcome::Unchanged(_))));
    assert_eq!(
        tracker
            .comment(&bad_id, "note")
            .await
            .expect_err("a bad comment id is refused")
            .verdict,
        Verdict::Other
    );
    assert_eq!(
        tracker
            .close(&bad_id, CloseReason::Completed)
            .await
            .expect_err("a bad close id is refused")
            .verdict,
        Verdict::Other
    );
    assert_eq!(
        tracker
            .reopen(&bad_id)
            .await
            .expect_err("a bad reopen id is not found")
            .verdict,
        Verdict::NotFound
    );
    let bad_destination = issue_ref("not-a-destination", "1");
    assert_eq!(
        tracker
            .read_states(std::slice::from_ref(&bad_destination))
            .await
            .expect_err("a bad destination is refused")
            .verdict,
        Verdict::Other
    );
}

#[tokio::test]
async fn a_real_forgejo_404_probe_distinguishes_a_gone_issue_from_issues_off() {
    let Some(real) = real_forgejo().await else {
        return;
    };
    let tracker = tracker_at(&real.base, &real.token);

    let deleted_destination = create_repo(&real, "deleted").await;
    let created = tracker
        .create_issue(CreateIssue {
            destination: &deleted_destination,
            title: "gone",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the issue creates");
    admin_call(
        &real,
        Method::DELETE,
        &format!("/api/v1/repos/{deleted_destination}/issues/1"),
        None,
    )
    .await;
    let gone = IssueRef {
        tracker_id: 1,
        destination: deleted_destination.clone(),
        issue_id: created.issue_id,
        key: created.key,
        url: created.url,
    };
    let states = tracker
        .read_states(std::slice::from_ref(&gone))
        .await
        .expect("the deleted issue reads as 404");
    assert!(
        matches!(
            states.first(),
            Some(IssueOutcome::NotFound {
                destination_readable: true
            })
        ),
        "{states:?}"
    );

    let off_destination = create_repo(&real, "off").await;
    tracker
        .create_issue(CreateIssue {
            destination: &off_destination,
            title: "off",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the issue creates");
    admin_call(
        &real,
        Method::PATCH,
        &format!("/api/v1/repos/{off_destination}"),
        Some(json!({"has_issues": false})),
    )
    .await;
    let off = issue_ref(&off_destination, "1");
    let states = tracker
        .read_states(std::slice::from_ref(&off))
        .await
        .expect("issues-off reads as 404");
    assert!(
        matches!(
            states.first(),
            Some(IssueOutcome::NotFound {
                destination_readable: false
            })
        ),
        "{states:?}"
    );

    let missing = issue_ref(&format!("{}/missing-repo", real.owner), "1");
    let states = tracker
        .read_states(std::slice::from_ref(&missing))
        .await
        .expect("a missing repo reads as 404");
    assert!(matches!(
        states.first(),
        Some(IssueOutcome::NotFound {
            destination_readable: false
        })
    ));
}

#[tokio::test]
async fn a_real_forgejo_pull_request_is_not_an_issue() {
    let Some(real) = real_forgejo().await else {
        return;
    };
    let destination = create_repo(&real, "pulls").await;
    let tracker = tracker_at(&real.base, &real.token);
    admin_call(
        &real,
        Method::POST,
        &format!("/api/v1/repos/{destination}/branches"),
        Some(json!({"new_branch_name": "feature", "old_branch_name": "main"})),
    )
    .await;
    admin_call(
        &real,
        Method::POST,
        &format!("/api/v1/repos/{destination}/contents/feature.txt"),
        Some(json!({
            "content": "aGVsbG8=",
            "message": "add file",
            "branch": "feature"
        })),
    )
    .await;
    let pr = admin_call(
        &real,
        Method::POST,
        &format!("/api/v1/repos/{destination}/pulls"),
        Some(json!({
            "title": "PR one",
            "body": "pr body",
            "head": "feature",
            "base": "main"
        })),
    )
    .await;
    let number = pr["number"]
        .as_i64()
        .expect("the pull request has a number");
    let reference = issue_ref(&destination, &number.to_string());
    let states = tracker
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("the pull request reads");
    assert!(
        matches!(
            states.first(),
            Some(IssueOutcome::NotFound {
                destination_readable: true
            })
        ),
        "a pull request is not an issue: {states:?}"
    );
}

#[tokio::test]
async fn a_real_forgejo_label_on_a_later_page_is_found_without_duplication() {
    let Some(real) = real_forgejo().await else {
        return;
    };
    let destination = create_repo(&real, "paging").await;
    let client = reqwest::Client::new();
    for index in 0..50 {
        let reply = client
            .post(format!("{}/api/v1/repos/{destination}/labels", real.base))
            .header("Authorization", format!("Bearer {}", real.token))
            .json(&json!({"name": format!("aaa-{index:02}"), "color": "#112233"}))
            .send()
            .await
            .expect("the label request answers");
        assert!(reply.status().is_success(), "label {index} creates");
    }
    let reply = client
        .post(format!("{}/api/v1/repos/{destination}/labels", real.base))
        .header("Authorization", format!("Bearer {}", real.token))
        .json(&json!({"name": "flakeradar", "color": "#112233"}))
        .send()
        .await
        .expect("the target label request answers");
    assert!(reply.status().is_success(), "the target label creates");
    let tracker = tracker_at(&real.base, &real.token);
    let created = tracker
        .create_issue(CreateIssue {
            destination: &destination,
            title: "paged",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the issue creates with the paged label");
    let issue = admin_call(
        &real,
        Method::GET,
        &format!("/api/v1/repos/{destination}/issues/{}", created.issue_id),
        None,
    )
    .await;
    assert!(
        issue["labels"]
            .as_array()
            .expect("labels")
            .iter()
            .any(|label| label["name"] == json!("flakeradar")),
        "the paged label is attached: {issue}"
    );
    let page_one = admin_call(
        &real,
        Method::GET,
        &format!("/api/v1/repos/{destination}/labels?page=1&limit=50"),
        None,
    )
    .await;
    let page_one = page_one.as_array().expect("the first label page is a list");
    assert_eq!(page_one.len(), 50, "the first page holds the aaa labels");
    assert!(
        page_one.iter().all(|label| label["name"]
            .as_str()
            .is_some_and(|name| name.starts_with("aaa-"))),
        "the first page holds only the aaa labels: {page_one:?}"
    );
    let page_two = admin_call(
        &real,
        Method::GET,
        &format!("/api/v1/repos/{destination}/labels?page=2&limit=50"),
        None,
    )
    .await;
    let page_two = page_two
        .as_array()
        .expect("the second label page is a list");
    assert_eq!(
        page_two.len(),
        1,
        "the adapter did not add a duplicate label: {page_two:?}"
    );
    assert_eq!(
        page_two[0]["name"],
        json!("flakeradar"),
        "the target label is on page 2"
    );
    assert_eq!(
        page_one.len() + page_two.len(),
        51,
        "the repository has exactly 51 labels"
    );
}

async fn start_proxy(upstream: String, prefix: &'static str) -> String {
    use axum::body::Body;
    use axum::extract::Request as AxumRequest;
    use axum::http::HeaderValue;
    use axum::response::Response as AxumResponse;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a proxy port binds");
    let addr = listener.local_addr().expect("the proxy address");
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("the proxy client builds");
    let app = axum::Router::new().fallback(move |request: AxumRequest| {
        let upstream = upstream.clone();
        let client = client.clone();
        async move {
            let (parts, body) = request.into_parts();
            let request_path = parts.uri.path();
            let Some(rest) = request_path.strip_prefix(prefix) else {
                return AxumResponse::builder()
                    .status(404)
                    .body(Body::empty())
                    .expect("a 404 response builds");
            };
            let path_and_query = match parts.uri.query() {
                Some(query) => format!("{rest}?{query}"),
                None => rest.to_owned(),
            };
            let method =
                Method::from_bytes(parts.method.as_str().as_bytes()).expect("the method converts");
            let body = axum::body::to_bytes(body, usize::MAX)
                .await
                .expect("the body reads");
            let mut proxied = client
                .request(method, format!("{upstream}{path_and_query}"))
                .body(body);
            for (name, value) in &parts.headers {
                let name_text = name.as_str();
                if name_text == "host" {
                    continue;
                }
                let Ok(header_name) = reqwest::header::HeaderName::from_bytes(name_text.as_bytes())
                else {
                    continue;
                };
                let Ok(header_value) = HeaderValue::from_bytes(value.as_bytes()) else {
                    continue;
                };
                proxied = proxied.header(header_name, header_value);
            }
            let response = match proxied.send().await {
                Ok(response) => response,
                Err(error) => {
                    return AxumResponse::builder()
                        .status(502)
                        .body(Body::from(error.to_string()))
                        .expect("a 502 response builds");
                }
            };
            let status = response.status();
            let headers = response.headers().clone();
            let bytes = response.bytes().await.expect("the answer body reads");
            let mut builder = AxumResponse::builder().status(status);
            for (name, value) in &headers {
                let name_text = name.as_str();
                if matches!(
                    name_text,
                    "content-length" | "transfer-encoding" | "connection"
                ) {
                    continue;
                }
                if let Ok(value) = HeaderValue::from_bytes(value.as_bytes()) {
                    builder = builder.header(name_text, value);
                }
            }
            builder
                .body(Body::from(bytes))
                .expect("the proxied response builds")
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}{prefix}")
}

#[tokio::test]
async fn a_real_forgejo_address_with_a_path_works_for_every_call() {
    let Some(real) = real_forgejo().await else {
        return;
    };
    let proxied_base = start_proxy(real.base.clone(), "/forge").await;
    let destination = create_repo(&real, "subpath").await;
    let tracker = tracker_at(&proxied_base, &real.token);
    assert_eq!(
        tracker
            .check_connection()
            .await
            .expect("the check passes through the subpath"),
        "Connected"
    );
    let created = tracker
        .create_issue(CreateIssue {
            destination: &destination,
            title: "subpath",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the issue creates through the subpath");
    assert_eq!(
        created.url,
        format!("{proxied_base}/{destination}/issues/1"),
        "the fallback URL uses the Tracker's web base including its path"
    );
    let reference = IssueRef {
        tracker_id: 1,
        destination: destination.clone(),
        issue_id: created.issue_id,
        key: created.key,
        url: created.url,
    };
    tracker
        .comment(&reference, "note")
        .await
        .expect("the comment lands through the subpath");
    tracker
        .close(&reference, CloseReason::Completed)
        .await
        .expect("the close lands through the subpath");
    tracker
        .reopen(&reference)
        .await
        .expect("the reopen lands through the subpath");
    let states = tracker
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("the state reads through the subpath");
    assert!(
        matches!(states.first(), Some(IssueOutcome::Open(_))),
        "{states:?}"
    );
    let url = format!("{proxied_base}/{destination}/issues/1");
    let found = tracker
        .find_issue(&destination, None, Some(&url))
        .await
        .expect("the issue is found by URL under the subpath");
    assert_eq!(found.url, url);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one stub test covers parsing, scrubbing and every classified error shape"
)]
async fn stub_answers_scrub_credentials_and_name_every_error() {
    const TOKEN: &str = "forgejo_secret_token";
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/issues/search",
        ResponseTemplate::new(401).set_body_json(json!({"message": format!("Bad token {TOKEN}")})),
    )
    .await;
    let tracker = tracker_at(&server.uri(), TOKEN);
    let error = tracker
        .check_connection()
        .await
        .expect_err("the 401 refuses the test");
    assert_eq!(error.verdict, Verdict::Unauthorized);
    assert!(!error.detail.contains(TOKEN), "{}", error.detail);
    assert!(error.detail.contains("***"), "{}", error.detail);

    let non_json = MockServer::start().await;
    mount(
        &non_json,
        "GET",
        "/api/v1/repos/issues/search",
        ResponseTemplate::new(500).set_body_string("not json"),
    )
    .await;
    let error = tracker_at(&non_json.uri(), TOKEN)
        .check_connection()
        .await
        .expect_err("a non-JSON 500 is an error");
    assert!(error.detail.contains("non-JSON answer"), "{}", error.detail);

    let no_message = MockServer::start().await;
    mount(
        &no_message,
        "GET",
        "/api/v1/repos/issues/search",
        ResponseTemplate::new(403).set_body_json(json!({"error": "nope"})),
    )
    .await;
    let error = tracker_at(&no_message.uri(), TOKEN)
        .check_connection()
        .await
        .expect_err("a 403 with no message is refused");
    assert!(
        error.detail.contains("answer without a message"),
        "{}",
        error.detail
    );
    assert_eq!(error.verdict, Verdict::RepoDenied);

    let not_list = MockServer::start().await;
    mount(
        &not_list,
        "GET",
        "/api/v1/repos/issues/search",
        ResponseTemplate::new(200).set_body_json(json!({"unexpected": true})),
    )
    .await;
    let error = tracker_at(&not_list.uri(), TOKEN)
        .check_connection()
        .await
        .expect_err("a 200 without an issue list is refused");
    assert!(error.detail.contains("no JSON list"), "{}", error.detail);

    let other = MockServer::start().await;
    mount(
        &other,
        "GET",
        "/api/v1/repos/issues/search",
        ResponseTemplate::new(302).insert_header("location", "https://elsewhere.example/search"),
    )
    .await;
    let error = tracker_at(&other.uri(), TOKEN)
        .check_connection()
        .await
        .expect_err("a cross-origin redirect is refused");
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );

    let limited = MockServer::start().await;
    mount(
        &limited,
        "GET",
        "/api/v1/repos/issues/search",
        ResponseTemplate::new(429)
            .insert_header("retry-after", "60")
            .insert_header("x-ratelimit-remaining", format!("0 {TOKEN}"))
            .set_body_json(json!({"message": "slow down"})),
    )
    .await;
    let error = tracker_at(&limited.uri(), TOKEN)
        .check_connection()
        .await
        .expect_err("a 429 is a rate limit");
    assert_eq!(error.verdict, Verdict::RateLimited);
    assert_eq!(error.retry_after, Some(std::time::Duration::from_secs(60)));
    let remaining = error.remaining.as_deref().unwrap_or_default();
    assert!(!remaining.contains(TOKEN), "{remaining}");
    assert!(remaining.contains("***"), "{remaining}");

    let dead = tracker_at("http://127.0.0.1:1", TOKEN);
    let error = dead
        .check_connection()
        .await
        .expect_err("a closed port is unreachable");
    assert_eq!(error.verdict, Verdict::Unreachable);
    assert_eq!(error.status, None);

    let built = Api::with_client_build(Secret::new(TOKEN), "http://127.0.0.1:1", || {
        Err(anyhow::anyhow!("the TLS backend did not initialize"))
    })
    .expect_err("a failed build is an error");
    assert_eq!(
        format!("{built:#}"),
        "building the Forgejo HTTP client: the TLS backend did not initialize"
    );
    let api = Api::new(Secret::new(TOKEN), "http://127.0.0.1:1/forge/").expect("the api builds");
    assert_eq!(api.base_url(), "http://127.0.0.1:1/forge/api/v1");
    assert!(api.configured());
    assert!(!format!("{api:?}").contains(TOKEN));
    assert!(!format!("{:?}", tracker_at("http://127.0.0.1:1", TOKEN)).contains(TOKEN));
    let answer = Answer::new(
        401,
        reqwest::header::HeaderMap::new(),
        &format!("Authorization: Bearer {TOKEN}"),
    );
    assert!(!format!("{answer:?}").contains(TOKEN));
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "retry-after",
        reqwest::header::HeaderValue::from_static("soon"),
    );
    let answer = Answer::new(429, headers, "{}");
    assert_eq!(answer.retry_after(), None);
    assert_eq!(answer.remaining_text(), "unknown");
    let transport = TransportError {
        message: "gone".to_owned(),
    };
    assert_eq!(format!("{transport}"), "Forgejo request failed: gone");
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one stub test covers create labels, dropped labels, malformed answers and destination rules"
)]
async fn stub_create_and_label_answers_are_checked_after_the_fact() {
    const TOKEN: &str = "forgejo_secret_token";

    // A missing label is created first, then the issue carries it.
    let create_label = MockServer::start().await;
    mount_query(
        &create_label,
        "GET",
        "/api/v1/repos/acme/app/labels",
        "page",
        "1",
        ResponseTemplate::new(200).set_body_json(json!([])),
    )
    .await;
    mount(
        &create_label,
        "POST",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(201).set_body_json(json!({"id": 5, "name": "flakeradar"})),
    )
    .await;
    mount(
        &create_label,
        "POST",
        "/api/v1/repos/acme/app/issues",
        ResponseTemplate::new(201).set_body_json(json!({
            "number": 7,
            "state": "open",
            "html_url": "https://elsewhere.example/acme/app/issues/7",
            "labels": [{"id": 5, "name": "flakeradar"}]
        })),
    )
    .await;
    let created = tracker_at(&create_label.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the issue creates");
    assert_eq!(created.issue_id, "7");
    assert_eq!(
        created.url,
        format!("{}/acme/app/issues/7", create_label.uri()),
        "an html_url on another origin falls back to the web base"
    );

    // A full first page sends the label lookup to the second page.
    let paged = MockServer::start().await;
    let page_one: Vec<Json> = (0..50)
        .map(|id| json!({"id": id + 1, "name": format!("other-{id}")}))
        .collect();
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/app/labels"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!(page_one)))
        .mount(&paged)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/app/labels"))
        .and(query_param("page", "2"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([{"id": 60, "name": "flakeradar"}])),
        )
        .mount(&paged)
        .await;
    mount(
        &paged,
        "POST",
        "/api/v1/repos/acme/app/issues",
        ResponseTemplate::new(201).set_body_json(json!({
            "number": 8,
            "state": "open",
            "html_url": format!("{}/acme/app/issues/8", paged.uri()),
            "labels": [{"id": 60, "name": "flakeradar"}]
        })),
    )
    .await;
    let created = tracker_at(&paged.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the paged label is found");
    assert_eq!(created.issue_id, "8");

    // A dropped label is noticed and added explicitly.
    let dropped = MockServer::start().await;
    mount(
        &dropped,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!([{"id": 5, "name": "flakeradar"}])),
    )
    .await;
    mount(
        &dropped,
        "POST",
        "/api/v1/repos/acme/app/issues",
        ResponseTemplate::new(201).set_body_json(json!({
            "number": 9,
            "state": "open",
            "labels": []
        })),
    )
    .await;
    mount(
        &dropped,
        "POST",
        "/api/v1/repos/acme/app/issues/9/labels",
        ResponseTemplate::new(200).set_body_json(json!([{"id": 5, "name": "flakeradar"}])),
    )
    .await;
    let created = tracker_at(&dropped.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the dropped label is added");
    assert_eq!(created.url, format!("{}/acme/app/issues/9", dropped.uri()));

    // A label that stays missing still creates the issue.
    let still_dropped = MockServer::start().await;
    mount(
        &still_dropped,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!([{"id": 5, "name": "flakeradar"}])),
    )
    .await;
    mount(
        &still_dropped,
        "POST",
        "/api/v1/repos/acme/app/issues",
        ResponseTemplate::new(201).set_body_json(json!({
            "number": 9,
            "labels": []
        })),
    )
    .await;
    mount(
        &still_dropped,
        "POST",
        "/api/v1/repos/acme/app/issues/9/labels",
        ResponseTemplate::new(200).set_body_json(json!([])),
    )
    .await;
    let created = tracker_at(&still_dropped.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the created issue is returned even when its label stays missing");
    assert_eq!(created.issue_id, "9");
    assert_eq!(created.key, "#9");

    // A create answer with no number is refused, as is a malformed label answer.
    let no_number = MockServer::start().await;
    mount(
        &no_number,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!([{"id": 5, "name": "flakeradar"}])),
    )
    .await;
    mount(
        &no_number,
        "POST",
        "/api/v1/repos/acme/app/issues",
        ResponseTemplate::new(201).set_body_json(json!({"labels": []})),
    )
    .await;
    let error = tracker_at(&no_number.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("no number is refused");
    assert!(error.detail.contains("no issue number"), "{}", error.detail);

    let non_array = MockServer::start().await;
    mount(
        &non_array,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!({"not": "a list"})),
    )
    .await;
    let error = tracker_at(&non_array.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("a label list that is not an array is refused");
    assert!(
        error.detail.contains("not a JSON array"),
        "{}",
        error.detail
    );

    let no_id = MockServer::start().await;
    mount(
        &no_id,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!([])),
    )
    .await;
    mount(
        &no_id,
        "POST",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(201).set_body_json(json!({})),
    )
    .await;
    let error = tracker_at(&no_id.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("a label answer without an id is refused");
    assert!(error.detail.contains("no label id"), "{}", error.detail);

    let mismatched = MockServer::start().await;
    mount(
        &mismatched,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!([])),
    )
    .await;
    mount(
        &mismatched,
        "POST",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(201).set_body_json(json!({"id": 5, "name": "other"})),
    )
    .await;
    let error = tracker_at(&mismatched.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("a renamed label answer is refused");
    assert!(
        error.detail.contains("another label name"),
        "{}",
        error.detail
    );

    let failed_label = MockServer::start().await;
    mount(
        &failed_label,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(403).set_body_json(json!({"message": "no"})),
    )
    .await;
    let error = tracker_at(&failed_label.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("a refused label list is an error");
    assert_eq!(error.verdict, Verdict::RepoDenied);

    for destination in [
        "",
        "owner",
        "owner/",
        "/repo",
        "owner/repo/extra",
        "owner/..",
        "./repo",
        "owner/.",
    ] {
        let tracker = tracker_at("http://127.0.0.1:1", TOKEN);
        let error = tracker
            .create_issue(CreateIssue {
                destination,
                title: "title",
                body: "body",
                label: "flakeradar",
            })
            .await
            .expect_err("a malformed destination is refused");
        assert_eq!(error.verdict, Verdict::Other);
    }
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/we%20ird/na%23me/labels",
        ResponseTemplate::new(404).set_body_json(json!({"message": "missing"})),
    )
    .await;
    let error = tracker_at(&server.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "we ird/na#me",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("percent-encoded path finds the encoded route");
    assert_eq!(error.verdict, Verdict::NotFound);
}

#[tokio::test]
async fn stub_a_capped_label_page_does_not_end_the_lookup() {
    const TOKEN: &str = "forgejo_secret_token";
    let server = MockServer::start().await;
    for page in 1..=2 {
        let labels: Vec<Json> = (0..20)
            .map(|index| {
                let id = (page - 1) * 20 + index + 1;
                json!({"id": id, "name": format!("other-{id}")})
            })
            .collect();
        mount_query(
            &server,
            "GET",
            "/api/v1/repos/acme/app/labels",
            "page",
            &page.to_string(),
            ResponseTemplate::new(200).set_body_json(json!(labels)),
        )
        .await;
    }
    mount_query(
        &server,
        "GET",
        "/api/v1/repos/acme/app/labels",
        "page",
        "3",
        ResponseTemplate::new(200).set_body_json(json!([{"id": 45, "name": "flakeradar"}])),
    )
    .await;
    mount(
        &server,
        "POST",
        "/api/v1/repos/acme/app/issues",
        ResponseTemplate::new(201).set_body_json(json!({
            "number": 10,
            "state": "open",
            "labels": [{"id": 45, "name": "flakeradar"}]
        })),
    )
    .await;
    let created = tracker_at(&server.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("a label on the third short page is found");
    assert_eq!(created.issue_id, "10");
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one stub test covers redirects, moved issues, probes and close label cleanup"
)]
async fn stub_reads_redirects_moves_and_probes_answer_by_the_shared_rules() {
    const TOKEN: &str = "forgejo_secret_token";
    let server = MockServer::start().await;

    // A same-origin redirect is followed and the repository change moves the issue.
    mount(
        &server,
        "GET",
        "/api/v1/repos/acme/app/issues/12",
        ResponseTemplate::new(302).insert_header("location", "/api/v1/repos/acme/new/issues/12"),
    )
    .await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/acme/new/issues/12",
        ResponseTemplate::new(200).set_body_json(json!({
            "number": 12,
            "state": "open",
            "repository": {"full_name": "acme/new"}
        })),
    )
    .await;
    let tracker = tracker_at(&server.uri(), TOKEN);
    let reference = issue_ref("acme/app", "12");
    let states = tracker
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("the redirect follows");
    assert!(
        matches!(
            states.first(),
            Some(IssueOutcome::Moved {
                to,
                readable: Some(found)
            }) if to == "acme/new" && found.destination == "acme/new"
        ),
        "{states:?}"
    );

    // A cross-origin redirect keeps the link and reports an error.
    let cross = MockServer::start().await;
    mount(
        &cross,
        "GET",
        "/api/v1/repos/acme/app/issues/12",
        ResponseTemplate::new(302)
            .insert_header("location", "https://elsewhere.example/other/app/issues/1"),
    )
    .await;
    let error = tracker_at(&cross.uri(), TOKEN)
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect_err("a cross-origin redirect is an error");
    assert_eq!(error.verdict, Verdict::Other);
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );
    let error = tracker_at(&cross.uri(), TOKEN)
        .find_issue("acme/app", Some("#12"), None)
        .await
        .expect_err("a cross-origin redirect refuses the link check");
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );

    // A followed redirect that ends 404 is moved unreadable.
    let gone_redirect = MockServer::start().await;
    mount(
        &gone_redirect,
        "GET",
        "/api/v1/repos/acme/app/issues/12",
        ResponseTemplate::new(302).insert_header("location", "/api/v1/repos/acme/new/issues/12"),
    )
    .await;
    mount(
        &gone_redirect,
        "GET",
        "/api/v1/repos/acme/new/issues/12",
        ResponseTemplate::new(404).set_body_json(json!({"message": "gone"})),
    )
    .await;
    let states = tracker_at(&gone_redirect.uri(), TOKEN)
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("a redirected refusal is an outcome");
    assert!(
        matches!(
            states.first(),
            Some(IssueOutcome::Moved {
                to,
                readable: None
            }) if to == "acme/new"
        ),
        "{states:?}"
    );

    // A 404 probe accepts only 2xx arrays; 401, 403, 404 and 410 are unreadable.
    for (probe_status, body, expected) in [
        (200, json!([]), Some(true)),
        (200, json!({"not": "a list"}), Some(false)),
        (401, json!({"message": "no"}), Some(false)),
        (403, json!({"message": "no"}), Some(false)),
        (404, json!({"message": "no"}), Some(false)),
        (410, json!({"message": "gone"}), Some(false)),
        (500, json!({"message": "boom"}), None),
    ] {
        let case = MockServer::start().await;
        mount(
            &case,
            "GET",
            "/api/v1/repos/acme/app/issues/12",
            ResponseTemplate::new(404).set_body_json(json!({"message": "missing"})),
        )
        .await;
        mount(
            &case,
            "GET",
            "/api/v1/repos/acme/app/issues/pinned",
            ResponseTemplate::new(probe_status).set_body_json(body.clone()),
        )
        .await;
        let result = tracker_at(&case.uri(), TOKEN)
            .read_states(std::slice::from_ref(&reference))
            .await;
        if let Some(readable) = expected {
            match result.expect("the read answers").first() {
                Some(IssueOutcome::NotFound {
                    destination_readable,
                }) => assert_eq!(*destination_readable, readable, "{probe_status}"),
                other => panic!("expected NotFound for {probe_status}, got {other:?}"),
            }
        } else {
            let error = result.expect_err("the probe error is a Tracker error");
            assert!(error.unstamped, "{probe_status}: the row stays unstamped");
        }
    }

    // A 200 with an unusable state keeps the link unchanged.
    let unusable = MockServer::start().await;
    mount(
        &unusable,
        "GET",
        "/api/v1/repos/acme/app/issues/12",
        ResponseTemplate::new(200).set_body_json(json!({"state": "odd"})),
    )
    .await;
    let states = tracker_at(&unusable.uri(), TOKEN)
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("odd state reads");
    assert!(matches!(states.first(), Some(IssueOutcome::Unchanged(_))));

    // A 410 read is an error the policy can judge.
    let gone = MockServer::start().await;
    mount(
        &gone,
        "GET",
        "/api/v1/repos/acme/app/issues/12",
        ResponseTemplate::new(410).set_body_json(json!({"message": "gone"})),
    )
    .await;
    let error = tracker_at(&gone.uri(), TOKEN)
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect_err("410 is an error");
    assert_eq!(error.verdict, Verdict::Gone);

    // Completed close removes a declined label from the issue answer.
    let cleanup = MockServer::start().await;
    mount(
        &cleanup,
        "PATCH",
        "/api/v1/repos/acme/app/issues/12",
        ResponseTemplate::new(201).set_body_json(json!({
            "number": 12,
            "state": "closed",
            "labels": [{"id": 8, "name": "wontfix"}]
        })),
    )
    .await;
    mount(
        &cleanup,
        "DELETE",
        "/api/v1/repos/acme/app/issues/12/labels/8",
        ResponseTemplate::new(204),
    )
    .await;
    tracker_at(&cleanup.uri(), TOKEN)
        .close(&reference, CloseReason::Completed)
        .await
        .expect("the label cleanup lands");

    // A declined close adds its label and then closes.
    let declined = MockServer::start().await;
    mount(
        &declined,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!([{"id": 8, "name": "wontfix"}])),
    )
    .await;
    mount(
        &declined,
        "POST",
        "/api/v1/repos/acme/app/issues/12/labels",
        ResponseTemplate::new(200).set_body_json(json!([{"id": 8, "name": "wontfix"}])),
    )
    .await;
    mount(
        &declined,
        "PATCH",
        "/api/v1/repos/acme/app/issues/12",
        ResponseTemplate::new(201).set_body_json(json!({"number": 12, "state": "closed"})),
    )
    .await;
    tracker_at(&declined.uri(), TOKEN)
        .close(&reference, CloseReason::Declined)
        .await
        .expect("the declined close lands");

    // A failed comment, close and reopen are mapped from their answers.
    for (method_name, status, route, operation, verdict) in [
        (
            "POST",
            403,
            "/api/v1/repos/acme/app/issues/12/comments",
            "comment",
            Verdict::RepoDenied,
        ),
        (
            "PATCH",
            403,
            "/api/v1/repos/acme/app/issues/12",
            "close",
            Verdict::RepoDenied,
        ),
        (
            "POST",
            401,
            "/api/v1/repos/acme/app/issues/12/comments",
            "comment",
            Verdict::Unauthorized,
        ),
        (
            "PATCH",
            404,
            "/api/v1/repos/acme/app/issues/12",
            "reopen",
            Verdict::NotFound,
        ),
    ] {
        let case = MockServer::start().await;
        mount(
            &case,
            method_name,
            route,
            ResponseTemplate::new(status).set_body_json(json!({"message": "no"})),
        )
        .await;
        let tracker = tracker_at(&case.uri(), TOKEN);
        let error = match operation {
            "comment" => tracker.comment(&reference, "note").await.expect_err("no"),
            "close" => tracker
                .close(&reference, CloseReason::Completed)
                .await
                .expect_err("no"),
            _ => tracker.reopen(&reference).await.expect_err("no"),
        };
        assert_eq!(error.status, Some(status));
        assert_eq!(error.verdict, verdict);
    }
}

#[tokio::test]
async fn stub_an_address_ending_in_api_v1_uses_its_web_base_once() {
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!([{"id": 5, "name": "flakeradar"}])),
    )
    .await;
    mount(
        &server,
        "POST",
        "/api/v1/repos/acme/app/issues",
        ResponseTemplate::new(201).set_body_json(json!({
            "number": 7,
            "state": "open",
            "html_url": format!("{}/acme/app/issues/7", server.uri()),
            "labels": [{"id": 5, "name": "flakeradar"}]
        })),
    )
    .await;
    let address = format!("{}/api/v1", server.uri());
    let created = tracker_at(&address, "forgejo_secret_token")
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the issue creates");
    assert_eq!(created.url, format!("{}/acme/app/issues/7", server.uri()));
    let api = Api::new(
        Secret::new("token"),
        &format!("{}/forge/api/v1/", server.uri()),
    )
    .expect("the api builds");
    assert_eq!(api.base_url(), format!("{}/forge/api/v1", server.uri()));
}

#[tokio::test]
async fn a_real_forgejo_renamed_repository_moves_the_issue() {
    let Some(real) = real_forgejo().await else {
        return;
    };
    let destination = create_repo(&real, "rename").await;
    let tracker = tracker_at(&real.base, &real.token);
    let created = tracker
        .create_issue(CreateIssue {
            destination: &destination,
            title: "rename",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the issue creates");
    let reference = IssueRef {
        tracker_id: 1,
        destination: destination.clone(),
        issue_id: created.issue_id,
        key: created.key,
        url: created.url,
    };
    let new_name = format!(
        "{}-renamed",
        destination
            .split_once('/')
            .expect("the destination is owner/repo")
            .1
    );
    let renamed = admin_call(
        &real,
        Method::PATCH,
        &format!("/api/v1/repos/{destination}"),
        Some(json!({"name": new_name})),
    )
    .await;
    let new_destination = renamed["full_name"]
        .as_str()
        .expect("the renamed repository has a full name")
        .to_owned();
    assert_eq!(
        new_destination,
        format!("{}/{new_name}", real.owner),
        "the repository is renamed"
    );
    let states = tracker
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("the renamed issue reads");
    assert!(
        matches!(
            states.first(),
            Some(IssueOutcome::Moved {
                to,
                readable: Some(found)
            }) if to == &new_destination && found.destination == new_destination
        ),
        "{states:?}"
    );
}

#[tokio::test]
async fn a_real_forgejo_private_repo_is_unreadable_to_another_account() {
    let Some(real) = real_forgejo().await else {
        return;
    };
    let suffix = REPO_COUNTER.fetch_add(1, Ordering::SeqCst);
    let repo_name = format!("private-{}-{suffix}", std::process::id());
    let private = admin_call(
        &real,
        Method::POST,
        "/api/v1/user/repos",
        Some(json!({
            "name": repo_name,
            "auto_init": true,
            "default_branch": "main",
            "private": true
        })),
    )
    .await;
    let private_destination = private["full_name"]
        .as_str()
        .expect("the private repository has a full name")
        .to_owned();
    admin_call(
        &real,
        Method::POST,
        &format!("/api/v1/repos/{private_destination}/issues"),
        Some(json!({"title": "private", "body": "body"})),
    )
    .await;

    let username = format!("sec{}-{suffix}", std::process::id());
    admin_call(
        &real,
        Method::POST,
        "/api/v1/admin/users",
        Some(json!({
            "username": username,
            "email": format!("{username}@example.test"),
            "password": "Second435Password!23",
            "must_change_password": false,
            "send_notify": false
        })),
    )
    .await;
    let token_reply = admin_call(
        &real,
        Method::POST,
        &format!("/api/v1/admin/users/{username}/tokens"),
        Some(json!({"name": "writeissue", "scopes": ["write:issue"]})),
    )
    .await;
    let second_token = token_reply["sha1"]
        .as_str()
        .expect("the second account has a token")
        .to_owned();
    let tracker = tracker_at(&real.base, &second_token);
    let reference = issue_ref(&private_destination, "1");
    let states = tracker
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("the private issue reads as 404");
    assert!(
        matches!(
            states.first(),
            Some(IssueOutcome::NotFound {
                destination_readable: false
            })
        ),
        "{states:?}"
    );
}

#[tokio::test]
async fn a_real_forgejo_finds_an_issue_by_key_or_url_and_refuses_pull_requests() {
    let Some(real) = real_forgejo().await else {
        return;
    };
    let destination = create_repo(&real, "find").await;
    let tracker = tracker_at(&real.base, &real.token);
    let created = tracker
        .create_issue(CreateIssue {
            destination: &destination,
            title: "find me",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the issue creates");
    let found = tracker
        .find_issue(&destination, Some("#1"), None)
        .await
        .expect("the issue is found by key");
    assert_eq!(found.issue_id, "1");
    assert_eq!(found.key, "#1");
    assert_eq!(found.url, created.url);
    assert_eq!(found.state, IssueState::Open);
    assert_eq!(found.close_reason, CloseReason::NoReason);
    let found_url = format!("{}/{destination}/issues/1", real.base);
    let found = tracker
        .find_issue(&destination, None, Some(&found_url))
        .await
        .expect("the issue is found by URL");
    assert_eq!(found.issue_id, "1");
    let found = tracker
        .find_issue(&destination, Some("1"), Some(&found_url))
        .await
        .expect("a matching key and URL are accepted");
    assert_eq!(found.key, "#1");
    for (key, url) in [
        (Some("#2"), Some(found_url.as_str())),
        (Some("not-a-key"), None),
        (None, None),
        (None, Some("https://elsewhere.example/x/y/issues/1")),
        (None, Some("http://127.0.0.1:1/other/repo/issues/1")),
        (None, Some(&format!("{found_url}?x=1"))),
    ] {
        let error = tracker
            .find_issue(&destination, key, url)
            .await
            .expect_err("the bad key or URL is refused");
        assert_eq!(error.verdict, Verdict::NotFound, "{key:?} {url:?}");
    }

    let missing = tracker
        .find_issue(&destination, Some("#999"), None)
        .await
        .expect_err("a missing issue is refused");
    assert_eq!(missing.verdict, Verdict::NotFound);

    admin_call(
        &real,
        Method::POST,
        &format!("/api/v1/repos/{destination}/branches"),
        Some(json!({"new_branch_name": "feature", "old_branch_name": "main"})),
    )
    .await;
    admin_call(
        &real,
        Method::POST,
        &format!("/api/v1/repos/{destination}/contents/feature.txt"),
        Some(json!({
            "content": "aGVsbG8=",
            "message": "add file",
            "branch": "feature"
        })),
    )
    .await;
    let pr = admin_call(
        &real,
        Method::POST,
        &format!("/api/v1/repos/{destination}/pulls"),
        Some(json!({
            "title": "PR one",
            "body": "pr body",
            "head": "feature",
            "base": "main"
        })),
    )
    .await;
    let number = pr["number"].as_i64().expect("a pull request number");
    let error = tracker
        .find_issue(&destination, Some(&format!("#{number}")), None)
        .await
        .expect_err("a pull request is not an issue");
    assert_eq!(error.verdict, Verdict::NotFound);
    assert!(error.detail.contains("pull request"), "{}", error.detail);
}

#[test]
fn forgejo_trackers_expose_their_row_api_name_kind_and_limits() {
    let tracker = tracker_at("http://127.0.0.1:1/forge/", "token");
    assert_eq!(tracker.row().id, 1);
    assert_eq!(tracker.row().name, "Forgejo");
    assert_eq!(tracker.api().base_url(), "http://127.0.0.1:1/forge/api/v1");
    assert_eq!(tracker.name(), "Forgejo");
    assert_eq!(tracker.kind(), TrackerKind::Forgejo);
    assert_eq!(
        tracker.limits(),
        TrackerLimits {
            title_max_chars: 255,
            body_max_chars: 65_536,
            state_batch: 1,
        }
    );
}

#[test]
fn forgejo_answers_classify_and_read_typed_fields() {
    use reqwest::header::{HeaderMap, HeaderValue};

    let classify = |status: u16, success: Success| {
        Answer::new(status, HeaderMap::new(), "{}").classify(success)
    };
    assert_eq!(classify(200, Success::Created), Verdict::Other);
    assert_eq!(classify(201, Success::Ok), Verdict::Other);
    assert_eq!(classify(204, Success::Created), Verdict::Other);
    assert_eq!(classify(200, Success::Ok), Verdict::Accepted);
    assert_eq!(classify(201, Success::Created), Verdict::Accepted);
    assert_eq!(classify(204, Success::NoContent), Verdict::Accepted);
    assert_eq!(classify(500, Success::Ok), Verdict::Other);
    assert_eq!(classify(429, Success::Ok), Verdict::RateLimited);

    let named = |text: &str| Answer::new(400, HeaderMap::new(), text).repository_full_name();
    assert_eq!(
        named(r#"{"repository":{"full_name":42}}"#),
        None,
        "a non-string full_name is refused"
    );
    assert_eq!(
        named(r#"{"repository":{"full_name":"   "}}"#),
        None,
        "a blank full_name is refused"
    );
    assert_eq!(
        named(r#"{"repository":{"full_name":" acme/app "}}"#).as_deref(),
        Some("acme/app")
    );

    let message = |text: &str| Answer::new(400, HeaderMap::new(), text).error_message();
    assert_eq!(message("not json"), "non-JSON answer");
    assert_eq!(message(r#"{"message":"bad"}"#), "bad");
    assert_eq!(message(r#"{"message":"","errors":["first"]}"#), "first");
    assert_eq!(message(r#"{"errors":[""]}"#), "answer without a message");
    assert_eq!(message(r#"{"errors":[]}"#), "answer without a message");
    assert_eq!(
        message(r#"{"errors":"not a list"}"#),
        "answer without a message"
    );

    let number = |text: &str| Answer::new(201, HeaderMap::new(), text).issue_number();
    assert_eq!(number(r#"{"number":7}"#), Some(7));
    assert_eq!(number(r#"{"number":"7"}"#), None);
    assert_eq!(number(r#"{"number":0}"#), None);
    assert_eq!(number(r#"{"number":2147483648}"#), None);

    let mut headers = HeaderMap::new();
    headers.insert(
        "retry-after",
        HeaderValue::from_bytes(b"60\xff").expect("an opaque header value"),
    );
    headers.insert(
        "x-ratelimit-remaining",
        HeaderValue::from_bytes(b"9\xff").expect("an opaque header value"),
    );
    let opaque = Answer::new(429, headers, "{}");
    assert_eq!(
        opaque.retry_after(),
        None,
        "an unreadable retry time is none"
    );
    assert_eq!(opaque.remaining_text(), "unknown");
}

#[tokio::test]
async fn a_malformed_forgejo_address_is_an_unreachable_error() {
    let error = tracker_at("http://[::1", "forgejo_secret_token")
        .check_connection()
        .await
        .expect_err("the malformed base URL is refused before any request");
    assert_eq!(error.verdict, Verdict::Unreachable);
    assert_eq!(error.status, None);
    assert!(
        error.detail.contains("invalid Forgejo URL"),
        "{}",
        error.detail
    );
}

#[tokio::test]
async fn stub_html_url_must_name_the_issue_in_the_tracked_repository() {
    const TOKEN: &str = "forgejo_secret_token";
    for (html_url, accepted) in [
        (Some("{server}/forge/acme/app/issues/7/".to_owned()), true),
        (Some("{server}/forge".to_owned()), false),
        (
            Some("{server}/forge/acme/other/issues/7/".to_owned()),
            false,
        ),
        (Some("{server}/forge/acme/app/issues/8/".to_owned()), false),
        (Some("{server}/acme/app/issues/7/".to_owned()), false),
        (
            Some("{server}/forgery/acme/app/issues/7/".to_owned()),
            false,
        ),
        (Some("{server}/forge/acme/app/pulls/7/".to_owned()), false),
        (
            Some("https://elsewhere.example/forge/acme/app/issues/7".to_owned()),
            false,
        ),
        (
            Some("{server}/forge/acme/app/issues/7/?x=1".to_owned()),
            false,
        ),
        (
            Some("{server}/forge/acme/app/issues/7/#frag".to_owned()),
            false,
        ),
        (Some(String::new()), false),
        (Some("javascript:alert(1)".to_owned()), false),
        (None, false),
    ] {
        let server = MockServer::start().await;
        let base = format!("{}{}", server.uri(), "/forge");
        let rendered = html_url
            .as_ref()
            .map(|url| url.replace("{server}", &server.uri()));
        mount(
            &server,
            "GET",
            "/forge/api/v1/repos/acme/app/labels",
            ResponseTemplate::new(200).set_body_json(json!([{"id": 5, "name": "flakeradar"}])),
        )
        .await;
        let mut body = json!({
            "number": 7,
            "state": "open",
            "labels": [{"id": 5, "name": "flakeradar"}]
        });
        if let Some(url) = &rendered {
            body["html_url"] = json!(url);
        }
        mount(
            &server,
            "POST",
            "/forge/api/v1/repos/acme/app/issues",
            ResponseTemplate::new(201).set_body_json(body),
        )
        .await;
        let created = tracker_at(&base, TOKEN)
            .create_issue(CreateIssue {
                destination: "acme/app",
                title: "title",
                body: "body",
                label: "flakeradar",
            })
            .await
            .expect("the issue creates");
        assert_eq!(created.issue_id, "7", "{html_url:?}");
        assert_eq!(created.key, "#7", "{html_url:?}");
        let fallback = format!("{base}/acme/app/issues/7");
        if accepted {
            assert_eq!(
                created.url,
                rendered.expect("an accepted URL is present"),
                "a matching html_url is kept"
            );
        } else {
            assert_eq!(
                created.url, fallback,
                "hostile html_url {html_url:?} falls back to the web base"
            );
        }
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers refused label creation, create refusal, redirect and dropped label"
)]
async fn stub_create_issue_refusals_and_a_dropped_label_are_reported() {
    const TOKEN: &str = "forgejo_secret_token";

    let refused_label = MockServer::start().await;
    mount(
        &refused_label,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!([])),
    )
    .await;
    mount(
        &refused_label,
        "POST",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(403).set_body_json(json!({"message": "denied"})),
    )
    .await;
    let error = tracker_at(&refused_label.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("a refused label creation stops the create");
    assert_eq!(error.verdict, Verdict::RepoDenied);
    assert_eq!(error.status, Some(403));
    assert!(
        error.detail.contains("Forgejo answered 403: denied"),
        "{}",
        error.detail
    );
    assert_eq!(
        requested_calls(&refused_label).await,
        vec![
            ("GET".to_owned(), "/api/v1/repos/acme/app/labels".to_owned()),
            (
                "POST".to_owned(),
                "/api/v1/repos/acme/app/labels".to_owned()
            ),
        ]
    );

    let refused_create = MockServer::start().await;
    mount(
        &refused_create,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!([{"id": 5, "name": "flakeradar"}])),
    )
    .await;
    mount(
        &refused_create,
        "POST",
        "/api/v1/repos/acme/app/issues",
        ResponseTemplate::new(403).set_body_json(json!({"message": "denied"})),
    )
    .await;
    let error = tracker_at(&refused_create.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("a refused issue creation is an error");
    assert_eq!(error.verdict, Verdict::RepoDenied);
    assert_eq!(error.status, Some(403));
    assert!(
        error.detail.contains("Forgejo answered 403: denied"),
        "{}",
        error.detail
    );

    let redirected = MockServer::start().await;
    mount(
        &redirected,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!([{"id": 5, "name": "flakeradar"}])),
    )
    .await;
    mount(
        &redirected,
        "POST",
        "/api/v1/repos/acme/app/issues",
        ResponseTemplate::new(302)
            .insert_header("location", "https://elsewhere.example/acme/app/issues/7"),
    )
    .await;
    let error = tracker_at(&redirected.uri(), TOKEN)
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("a cross-origin write redirect is refused");
    assert_eq!(error.verdict, Verdict::Other);
    assert_eq!(error.status, Some(302));
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );

    let dropped = MockServer::start().await;
    mount(
        &dropped,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!([{"id": 5, "name": "flakeradar"}])),
    )
    .await;
    mount(
        &dropped,
        "POST",
        "/api/v1/repos/acme/app/issues",
        ResponseTemplate::new(201).set_body_json(json!({
            "number": 7,
            "state": "open",
            "labels": []
        })),
    )
    .await;
    mount(
        &dropped,
        "POST",
        "/api/v1/repos/acme/app/issues/7/labels",
        ResponseTemplate::new(403).set_body_json(json!({"message": "denied"})),
    )
    .await;
    let (result, logged) =
        CapturedLog::during_call(tracker_at(&dropped.uri(), TOKEN).create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        }))
        .await;
    let created = result.expect("the issue still creates when its label is refused");
    assert_eq!(created.issue_id, "7");
    assert_eq!(created.url, format!("{}/acme/app/issues/7", dropped.uri()));
    let warnings = logged
        .lines()
        .filter(|line| line.contains("Forgejo created the issue without its label"))
        .collect::<Vec<_>>();
    assert_eq!(warnings.len(), 1, "{logged}");
    assert!(warnings[0].contains("acme/app"), "{logged}");
    assert!(warnings[0].contains("number=7"), "{logged}");
    assert!(warnings[0].contains("label=flakeradar"), "{logged}");
    assert!(warnings[0].contains("denied"), "{logged}");
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers key and URL parsing, agreement and destination refusal"
)]
async fn stub_find_issue_checks_keys_urls_and_destinations() {
    const TOKEN: &str = "forgejo_secret_token";
    let server = MockServer::start().await;
    let good_url = format!("{}/acme/app/issues/7", server.uri());
    mount(
        &server,
        "GET",
        "/api/v1/repos/acme/app/issues/7",
        ResponseTemplate::new(200).set_body_json(json!({
            "number": 7,
            "state": "open",
            "html_url": good_url
        })),
    )
    .await;
    let tracker = tracker_at(&server.uri(), TOKEN);
    let found = tracker
        .find_issue("acme/app", Some(" 7 "), None)
        .await
        .expect("whitespace around a key is ignored");
    assert_eq!(found.issue_id, "7");
    assert_eq!(found.key, "#7");
    assert_eq!(found.url, good_url);
    let found = tracker
        .find_issue("acme/app", None, Some(&good_url))
        .await
        .expect("the URL finds the issue");
    assert_eq!(found.issue_id, "7");
    let found = tracker
        .find_issue("acme/app", Some("#7"), Some(&good_url))
        .await
        .expect("agreeing key and URL are accepted");
    assert_eq!(found.key, "#7");

    let before = server.received_requests().await.expect("record").len();
    let mismatch = tracker
        .find_issue("acme/app", Some("8"), Some(&good_url))
        .await
        .expect_err("disagreeing key and URL are refused");
    assert_eq!(mismatch.verdict, Verdict::NotFound);
    assert_eq!(
        mismatch.detail,
        "the key and url name different Forgejo issues"
    );
    assert_eq!(
        server.received_requests().await.expect("record").len(),
        before,
        "a mismatch sends no request"
    );

    for (key, url, expected) in [
        (
            Some("not-a-key"),
            None,
            "the issue key is not a Forgejo issue number",
        ),
        (
            Some("0"),
            None,
            "the issue key is not a Forgejo issue number",
        ),
        (None, None, "a key or a url is required"),
        (
            None,
            Some(String::new()),
            "url must be an issue in acme/app",
        ),
        (
            None,
            Some("javascript:alert(1)".to_owned()),
            "url must be an issue in acme/app",
        ),
        (
            None,
            Some("https://elsewhere.example/acme/app/issues/7".to_owned()),
            "url must be an issue in acme/app",
        ),
        (
            None,
            Some(format!("{}/acme/app/issues/7?x=1", server.uri())),
            "url must be an issue in acme/app",
        ),
        (
            None,
            Some(format!("{}/acme/app/issues/7#frag", server.uri())),
            "url must be an issue in acme/app",
        ),
        (
            None,
            Some(format!("{}/acme/app/issues/0", server.uri())),
            "url must be an issue in acme/app",
        ),
        (
            None,
            Some(format!("{}/acme/app/issues/2147483648", server.uri())),
            "url must be an issue in acme/app",
        ),
        (
            None,
            Some(format!("{}/acme/app/pulls/7", server.uri())),
            "url must be an issue in acme/app",
        ),
        (
            None,
            Some(format!("{}/acme/7", server.uri())),
            "url must be an issue in acme/app",
        ),
        (
            None,
            Some(format!("{}/other/repo/issues/7", server.uri())),
            "url must be an issue in acme/app",
        ),
    ] {
        let error = tracker
            .find_issue("acme/app", key, url.as_deref())
            .await
            .expect_err("the bad key or URL is refused");
        assert_eq!(error.verdict, Verdict::NotFound, "{key:?} {url:?}");
        assert_eq!(error.status, None, "{key:?} {url:?}");
        assert!(
            error.detail.contains(expected),
            "{key:?} {url:?}: {}",
            error.detail
        );
    }
    assert_eq!(
        server.received_requests().await.expect("record").len(),
        before,
        "a refused key or URL sends no request"
    );

    let subpath_server = MockServer::start().await;
    mount(
        &subpath_server,
        "GET",
        "/forge/api/v1/repos/acme/app/issues/7",
        ResponseTemplate::new(200).set_body_json(json!({
            "number": 7,
            "state": "open",
            "html_url": format!("{}/forge/acme/app/issues/7", subpath_server.uri())
        })),
    )
    .await;
    let subpath = tracker_at(&format!("{}/forge", subpath_server.uri()), TOKEN);
    let error = subpath
        .find_issue(
            "acme/app",
            None,
            Some(&format!(
                "{}/forgery/acme/app/issues/7",
                subpath_server.uri()
            )),
        )
        .await
        .expect_err("a path with a base-prefix lookalike is refused");
    assert_eq!(error.verdict, Verdict::NotFound);
    let found = subpath
        .find_issue(
            "acme/app",
            None,
            Some(&format!("{}/forge/acme/app/issues/7", subpath_server.uri())),
        )
        .await
        .expect("a URL under the tracker's base path is accepted");
    assert_eq!(found.issue_id, "7");
    let error = subpath
        .find_issue(
            "acme/app",
            None,
            Some(&format!("{}/forge", subpath_server.uri())),
        )
        .await
        .expect_err("the base path alone is not an issue URL");
    assert_eq!(error.verdict, Verdict::NotFound);
    assert!(error.detail.starts_with("url must be an issue in acme/app"));

    let pull = MockServer::start().await;
    mount(
        &pull,
        "GET",
        "/api/v1/repos/acme/app/issues/9",
        ResponseTemplate::new(200).set_body_json(json!({
            "number": 9,
            "state": "open",
            "pull_request": {"url": "https://example.test/pulls/9"}
        })),
    )
    .await;
    let error = tracker_at(&pull.uri(), TOKEN)
        .find_issue("acme/app", Some("9"), None)
        .await
        .expect_err("a pull request is not an issue");
    assert_eq!(error.verdict, Verdict::NotFound);
    assert_eq!(error.status, Some(200));
    assert!(error.detail.contains("pull request"), "{}", error.detail);
}

async fn moved_to(base_suffix: &str, final_path: &str, location: Option<&str>, want_to: &str) {
    let server = MockServer::start().await;
    let base = format!("{}{}", server.uri(), base_suffix);
    let initial = format!("{base_suffix}/api/v1/repos/acme/app/issues/12");
    mount(
        &server,
        "GET",
        &initial,
        ResponseTemplate::new(302).insert_header("location", final_path),
    )
    .await;
    let resolved = location.map(|value| value.replace("{base}", &server.uri()));
    let mut response = ResponseTemplate::new(404).set_body_json(json!({"message": "missing"}));
    if let Some(location) = &resolved {
        response = response.insert_header("location", location.as_str());
    }
    mount(&server, "GET", final_path, response).await;
    let reference = issue_ref("acme/app", "12");
    let outcomes = tracker_at(&base, TOKEN_MOVED)
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("the redirected 404 is an outcome, not an error");
    assert!(
        matches!(
            outcomes.first(),
            Some(IssueOutcome::Moved {
                to,
                readable: None
            }) if to == want_to
        ),
        "{base_suffix} {final_path} {location:?}: {outcomes:?}"
    );
}

const TOKEN_MOVED: &str = "forgejo_secret_token";

#[tokio::test]
async fn stub_moved_destinations_come_from_location_or_final_url() {
    moved_to("", "/health", Some("/health"), "acme/app").await;
    moved_to("/forge", "/health", Some("{base}/not-a-repo"), "acme/app").await;
    moved_to("/forge", "/forge", None, "acme/app").await;
    moved_to(
        "/forge",
        "/forge/acme/new/issues/12",
        Some("{base}/forge/api/v1/repos/acme/new/issues/12"),
        "acme/new",
    )
    .await;
    moved_to(
        "/forge",
        "/forge/acme/new/issues/12",
        Some("{base}/forge/repos/acme/new/issues/12"),
        "acme/new",
    )
    .await;
    moved_to(
        "/forge",
        "/forge/acme/new/issues/12",
        Some("{base}/forge/acme/new/pulls/12"),
        "acme/new",
    )
    .await;
    moved_to(
        "/forge",
        "/health",
        Some("/forge/acme/new/issues/12"),
        "acme/new",
    )
    .await;
    moved_to(
        "/forge",
        "/health",
        Some("{base}/forgery/acme/new/issues/12"),
        "acme/app",
    )
    .await;
    moved_to("/forge", "/forge/acme/new/issues/12", None, "acme/new").await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one table covers issue html_url validation, states and pull-request refusal"
)]
async fn stub_read_states_checks_html_urls_states_and_pull_requests() {
    const TOKEN: &str = "forgejo_secret_token";
    const STORED: &str = "https://stored.example/acme/app/issues/12";
    let reference = IssueRef {
        tracker_id: 1,
        destination: "acme/app".to_owned(),
        issue_id: "12".to_owned(),
        key: "#12".to_owned(),
        url: STORED.to_owned(),
    };
    for (html_url, kept) in [
        (Some("{server}/acme/app/issues/12/".to_owned()), true),
        (Some("{server}/acme/other/issues/12/".to_owned()), false),
        (Some("{server}/acme/app/issues/13/".to_owned()), false),
        (
            Some("https://elsewhere.example/acme/app/issues/12".to_owned()),
            false,
        ),
        (Some("{server}/acme/app/issues/12/?x=1".to_owned()), false),
        (Some("{server}/acme/app/issues/12/#frag".to_owned()), false),
        (Some("javascript:alert(1)".to_owned()), false),
        (Some(String::new()), false),
        (None, false),
    ] {
        let server = MockServer::start().await;
        let rendered = html_url
            .as_ref()
            .map(|url| url.replace("{server}", &server.uri()));
        let mut body = json!({"number": 12, "state": "open"});
        if let Some(url) = rendered.as_ref() {
            body["html_url"] = if url == "42" { json!(42) } else { json!(url) };
        } else {
            body["html_url"] = json!(42);
        }
        mount(
            &server,
            "GET",
            "/api/v1/repos/acme/app/issues/12",
            ResponseTemplate::new(200).set_body_json(body),
        )
        .await;
        let outcomes = tracker_at(&server.uri(), TOKEN)
            .read_states(std::slice::from_ref(&reference))
            .await
            .expect("the issue reads");
        let expected = if kept {
            rendered.expect("a kept URL is present")
        } else {
            STORED.to_owned()
        };
        assert!(
            matches!(
                outcomes.first(),
                Some(IssueOutcome::Open(found)) if found.url == expected && found.state == IssueState::Open
            ),
            "{html_url:?}: {outcomes:?}"
        );
    }

    for (body, expected_reason, expected_state) in [
        (
            json!({"number": 12, "state": "closed", "labels": []}),
            CloseReason::Completed,
            IssueState::Open,
        ),
        (
            json!({
                "number": 12,
                "state": "closed",
                "labels": [{"id": 7, "name": "wontfix"}]
            }),
            CloseReason::Declined,
            IssueState::Declined,
        ),
    ] {
        let server = MockServer::start().await;
        mount(
            &server,
            "GET",
            "/api/v1/repos/acme/app/issues/12",
            ResponseTemplate::new(200).set_body_json(body.clone()),
        )
        .await;
        let outcomes = tracker_at(&server.uri(), TOKEN)
            .read_states(std::slice::from_ref(&reference))
            .await
            .expect("the closed issue reads");
        assert!(
            matches!(
                outcomes.first(),
                Some(IssueOutcome::Closed { issue, reason })
                    if *reason == expected_reason && issue.state == expected_state
            ),
            "{body}: {outcomes:?}"
        );
    }

    let unknown = MockServer::start().await;
    mount(
        &unknown,
        "GET",
        "/api/v1/repos/acme/app/issues/12",
        ResponseTemplate::new(200).set_body_json(json!({
            "number": 12,
            "state": "draft",
            "html_url": format!("{}/acme/app/issues/12", unknown.uri())
        })),
    )
    .await;
    let outcomes = tracker_at(&unknown.uri(), TOKEN)
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("an unknown state reads as unchanged");
    assert!(
        matches!(
            outcomes.first(),
            Some(IssueOutcome::Unchanged(found))
                if found.url == format!("{}/acme/app/issues/12", unknown.uri())
        ),
        "{outcomes:?}"
    );

    for pull_request in [json!({"url": "https://example.test/pulls/12"}), Json::Null] {
        let server = MockServer::start().await;
        mount(
            &server,
            "GET",
            "/api/v1/repos/acme/app/issues/12",
            ResponseTemplate::new(200).set_body_json(json!({
                "number": 12,
                "state": "open",
                "pull_request": pull_request
            })),
        )
        .await;
        let outcomes = tracker_at(&server.uri(), TOKEN)
            .read_states(std::slice::from_ref(&reference))
            .await
            .expect("the issue reads");
        if pull_request.is_null() {
            assert!(
                matches!(outcomes.first(), Some(IssueOutcome::Open(_))),
                "a null pull_request is an issue: {outcomes:?}"
            );
        } else {
            assert!(
                matches!(
                    outcomes.first(),
                    Some(IssueOutcome::NotFound {
                        destination_readable: true
                    })
                ),
                "a pull request is not an issue: {outcomes:?}"
            );
            assert_eq!(
                requested_calls(&server).await,
                vec![(
                    "GET".to_owned(),
                    "/api/v1/repos/acme/app/issues/12".to_owned()
                )],
                "no probe is sent for a pull request"
            );
        }
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers cleanup failure statuses, malformed labels and a refused declined label"
)]
async fn stub_close_label_cleanup_and_declined_label_failures_are_reported() {
    const TOKEN: &str = "forgejo_secret_token";
    let reference = issue_ref("acme/app", "12");

    for (status, verdict, message) in [
        (200, Verdict::Other, "answer without a message"),
        (403, Verdict::RepoDenied, "denied"),
    ] {
        let server = MockServer::start().await;
        mount(
            &server,
            "PATCH",
            "/api/v1/repos/acme/app/issues/12",
            ResponseTemplate::new(201).set_body_json(json!({
                "number": 12,
                "state": "closed",
                "labels": [{"id": 8, "name": "wontfix"}]
            })),
        )
        .await;
        let response = if status == 403 {
            ResponseTemplate::new(403).set_body_json(json!({"message": message}))
        } else {
            ResponseTemplate::new(200).set_body_json(json!({}))
        };
        mount(
            &server,
            "DELETE",
            "/api/v1/repos/acme/app/issues/12/labels/8",
            response,
        )
        .await;
        let error = tracker_at(&server.uri(), TOKEN)
            .close(&reference, CloseReason::Completed)
            .await
            .expect_err("a refused label delete fails the close");
        assert_eq!(error.verdict, verdict, "{status}");
        assert_eq!(error.status, Some(status), "{status}");
        assert!(
            error.detail.contains(&format!("Forgejo answered {status}")),
            "{status}: {}",
            error.detail
        );
        if status == 403 {
            assert!(error.detail.contains("denied"), "{}", error.detail);
        } else {
            assert!(error.detail.contains(message), "{}", error.detail);
        }
    }

    let bad_labels = MockServer::start().await;
    mount(
        &bad_labels,
        "PATCH",
        "/api/v1/repos/acme/app/issues/12",
        ResponseTemplate::new(201).set_body_json(json!({
            "number": 12,
            "state": "closed",
            "labels": [
                null,
                "not an object",
                {"id": "8", "name": "wontfix"},
                {"id": -1, "name": "wontfix"},
                {"id": 8, "name": "other"}
            ]
        })),
    )
    .await;
    tracker_at(&bad_labels.uri(), TOKEN)
        .close(&reference, CloseReason::Completed)
        .await
        .expect("malformed label entries are ignored");
    assert_eq!(
        requested_calls(&bad_labels).await,
        vec![(
            "PATCH".to_owned(),
            "/api/v1/repos/acme/app/issues/12".to_owned()
        )],
        "no delete is sent for a malformed label entry"
    );

    let refused_declined = MockServer::start().await;
    mount(
        &refused_declined,
        "GET",
        "/api/v1/repos/acme/app/labels",
        ResponseTemplate::new(200).set_body_json(json!([{"id": 8, "name": "wontfix"}])),
    )
    .await;
    mount(
        &refused_declined,
        "POST",
        "/api/v1/repos/acme/app/issues/12/labels",
        ResponseTemplate::new(403).set_body_json(json!({"message": "denied"})),
    )
    .await;
    let error = tracker_at(&refused_declined.uri(), TOKEN)
        .close(&reference, CloseReason::Declined)
        .await
        .expect_err("a refused declined label stops the close");
    assert_eq!(error.verdict, Verdict::RepoDenied);
    assert_eq!(error.status, Some(403));
    assert_eq!(
        requested_calls(&refused_declined).await,
        vec![
            ("GET".to_owned(), "/api/v1/repos/acme/app/labels".to_owned()),
            (
                "POST".to_owned(),
                "/api/v1/repos/acme/app/issues/12/labels".to_owned()
            ),
        ],
        "the issue is not closed after its label was refused"
    );
}

async fn requested_calls(server: &MockServer) -> Vec<(String, String)> {
    server
        .received_requests()
        .await
        .expect("the stub records requests")
        .iter()
        .map(|request| {
            (
                request.method.as_str().to_owned(),
                request.url.path().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn stub_an_unusable_stored_issue_id_is_refused_and_reads_unchanged() {
    let tracker = tracker_at("http://127.0.0.1:1", "forgejo_secret_token");
    for id in ["not-a-number", "0", "-1", "2147483648"] {
        let bad = IssueRef {
            tracker_id: 1,
            destination: "acme/app".to_owned(),
            issue_id: id.to_owned(),
            key: format!("#{id}"),
            url: "https://stored.example/acme/app/issues/12".to_owned(),
        };
        let error = tracker
            .comment(&bad, "note")
            .await
            .expect_err("a bad comment id is refused");
        assert_eq!(error.verdict, Verdict::Other, "{id}");
        assert_eq!(error.status, None, "{id}");
        assert_eq!(
            error.detail, "the stored issue id is not a Forgejo issue number",
            "{id}"
        );
        let error = tracker
            .close(&bad, CloseReason::Completed)
            .await
            .expect_err("a bad close id is refused");
        assert_eq!(error.verdict, Verdict::Other, "{id}");
        assert_eq!(error.status, None, "{id}");
        let error = tracker
            .reopen(&bad)
            .await
            .expect_err("a bad reopen id is not found");
        assert_eq!(error.verdict, Verdict::NotFound, "{id}");
        assert_eq!(error.status, None, "{id}");
        let outcomes = tracker
            .read_states(std::slice::from_ref(&bad))
            .await
            .expect("a bad read id is unchanged");
        assert!(
            matches!(
                outcomes.first(),
                Some(IssueOutcome::Unchanged(found))
                    if found.issue_id == bad.issue_id
                        && found.key == bad.key
                        && found.url == bad.url
                        && found.destination == bad.destination
                        && found.state == IssueState::Open
                        && found.close_reason == CloseReason::NoReason
            ),
            "{id}: {outcomes:?}"
        );
    }
}

#[tokio::test]
async fn stub_find_issue_surfaces_a_failed_issue_answer() {
    for (status, body, verdict, message) in [
        (
            403,
            json!({"message": "denied"}),
            Verdict::RepoDenied,
            "Forgejo answered 403: denied",
        ),
        (
            500,
            json!({"unexpected": true}),
            Verdict::Other,
            "Forgejo answered 500: answer without a message",
        ),
    ] {
        let server = MockServer::start().await;
        mount(
            &server,
            "GET",
            "/api/v1/repos/acme/app/issues/7",
            ResponseTemplate::new(status).set_body_json(body),
        )
        .await;
        let error = tracker_at(&server.uri(), "forgejo_secret_token")
            .find_issue("acme/app", Some("7"), None)
            .await
            .expect_err("a non-success find answer is an error");
        assert_eq!(error.verdict, verdict, "{status}");
        assert_eq!(error.status, Some(status), "{status}");
        assert_eq!(error.detail, message, "{status}");
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers check, comment, close, reopen, a case-only rename and a missing number"
)]
async fn stub_success_paths_and_a_repository_renamed_only_in_case() {
    const TOKEN: &str = "forgejo_secret_token";
    let server = MockServer::start().await;
    mount(
        &server,
        "GET",
        "/api/v1/repos/issues/search",
        ResponseTemplate::new(200).set_body_json(json!([])),
    )
    .await;
    mount(
        &server,
        "POST",
        "/api/v1/repos/acme/app/issues/12/comments",
        ResponseTemplate::new(201).set_body_json(json!({"id": 1})),
    )
    .await;
    mount(
        &server,
        "PATCH",
        "/api/v1/repos/acme/app/issues/12",
        ResponseTemplate::new(201).set_body_json(json!({
            "number": 12,
            "state": "closed",
            "labels": []
        })),
    )
    .await;
    let tracker = tracker_at(&server.uri(), TOKEN);
    assert_eq!(
        tracker
            .check_connection()
            .await
            .expect("a JSON array answer is connected"),
        "Connected"
    );
    let reference = issue_ref("acme/app", "12");
    tracker
        .comment(&reference, "note")
        .await
        .expect("a comment 201 is accepted");
    tracker
        .close(&reference, CloseReason::Completed)
        .await
        .expect("a close without the declined label succeeds");
    tracker
        .reopen(&reference)
        .await
        .expect("a reopen 201 is accepted");
    assert_eq!(
        requested_calls(&server).await,
        vec![
            ("GET".to_owned(), "/api/v1/repos/issues/search".to_owned()),
            (
                "POST".to_owned(),
                "/api/v1/repos/acme/app/issues/12/comments".to_owned()
            ),
            (
                "PATCH".to_owned(),
                "/api/v1/repos/acme/app/issues/12".to_owned()
            ),
            (
                "PATCH".to_owned(),
                "/api/v1/repos/acme/app/issues/12".to_owned()
            ),
        ]
    );

    let same = MockServer::start().await;
    mount(
        &same,
        "GET",
        "/api/v1/repos/acme/app/issues/12",
        ResponseTemplate::new(200).set_body_json(json!({
            "number": 12,
            "state": "open",
            "repository": {"full_name": "ACME/APP"},
            "html_url": format!("{}/acme/app/issues/12", same.uri())
        })),
    )
    .await;
    let outcomes = tracker_at(&same.uri(), TOKEN)
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("a case-only repository name stays in place");
    assert!(
        matches!(
            outcomes.first(),
            Some(IssueOutcome::Open(found)) if found.destination == "acme/app"
        ),
        "{outcomes:?}"
    );

    let missing = MockServer::start().await;
    let good = format!("{}/acme/app/issues/12/", missing.uri());
    mount(
        &missing,
        "GET",
        "/api/v1/repos/acme/app/issues/12",
        ResponseTemplate::new(200).set_body_json(json!({
            "state": "open",
            "html_url": good
        })),
    )
    .await;
    let outcomes = tracker_at(&missing.uri(), TOKEN)
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("an answer without a number keeps the stored id");
    assert!(
        matches!(
            outcomes.first(),
            Some(IssueOutcome::Open(found))
                if found.issue_id == "12" && found.key == "12" && found.url == good
        ),
        "{outcomes:?}"
    );
}
