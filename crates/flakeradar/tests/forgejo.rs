//! Forgejo adapter tests against a real container and documented stub answers.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a stub, container or assertion failure is the test failing loudly"
)]

use std::sync::atomic::{AtomicUsize, Ordering};

use flakeradar::settings::Secret;
use flakeradar::trackers::forgejo::{Answer, Api, ForgejoTracker, TransportError};
use flakeradar::trackers::http::Http;
use flakeradar::trackers::policy::Verdict;
use flakeradar::trackers::{
    CloseReason, CreateIssue, IssueOutcome, IssueRef, Tracker, TrackerLimits,
};
use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::trackers::TrackerRow;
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
