//! GitLab adapter details beyond the shared suite: encoding, mapping, limits.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a fixture or assertion failure is the test failing loudly"
)]

use flakeradar::settings::Secret;
use flakeradar::trackers::gitlab::{Api, GitLabTracker};
use flakeradar::trackers::http::Http;
use flakeradar::trackers::registry;
use flakeradar::trackers::{
    CloseReason, CreateIssue, FoundIssue, IssueOutcome, IssueRef, Tracker, Verdict,
};
use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::trackers::TrackerRow;
use flakeradar_test_support::{TEST_KEY, TestDb, make_tracker, settings};
use serde_json::{Value as Json, json};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const TOKEN: &str = "glpat_secret_token_value";

type WebUrlBuilder = fn(&str) -> Option<Json>;

fn direct_tracker(address: &str) -> GitLabTracker {
    let row = TrackerRow {
        id: 7,
        name: "GitLab".to_owned(),
        kind: TrackerKind::GitLab,
        address: address.to_owned(),
        issue_label: "flakeradar".to_owned(),
        declined_label: "wontfix".to_owned(),
        default_destination: None,
        enabled: true,
        is_default: false,
        last_success_at: None,
        last_error_at: None,
        last_error: None,
    };
    GitLabTracker::new(
        row,
        Secret::new(TOKEN),
        Http::new().expect("the HTTP client builds"),
    )
    .expect("the GitLab Tracker builds")
}

fn issue_ref(destination: &str, issue_id: &str, key: &str, url: &str) -> IssueRef {
    IssueRef {
        tracker_id: 7,
        destination: destination.to_owned(),
        issue_id: issue_id.to_owned(),
        key: key.to_owned(),
        url: url.to_owned(),
    }
}

fn keys() -> flakeradar::totp_key::TotpKeys {
    settings(&[("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY)]).totp_keys
}

async fn client(
    db: &TestDb,
    server: &MockServer,
) -> (
    flakeradar_db::entities::trackers::Model,
    registry::LoadedTracker,
) {
    let tracker = make_tracker()
        .name("GitLab")
        .kind("gitlab")
        .address(&server.uri())
        .credential(TOKEN)
        .create(db)
        .await;
    let loaded = registry::load_one(
        db.connection(),
        &keys(),
        &Http::new().expect("http"),
        tracker.id,
    )
    .await
    .expect("loads")
    .expect("exists");
    (tracker, loaded)
}

fn issue_json(iid: i64, state: &str, labels: &[&str], moved_to: Option<i64>, url: &str) -> Json {
    json!({
        "id": 10_000 + iid,
        "iid": iid,
        "project_id": 4,
        "title": "issue",
        "description": "body",
        "state": state,
        "labels": labels,
        "moved_to_id": moved_to,
        "web_url": url,
        "references": {"short": format!("#{iid}")},
        "type": "ISSUE",
    })
}

fn create_payload(request: &Request) -> Json {
    serde_json::from_slice(&request.body).expect("JSON body")
}

/// Answers a list call with one opened issue for every requested iid.
struct IssueListResponder;

impl Respond for IssueListResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut items = Vec::new();
        for (key, value) in form_urlencoded::parse(request.url.query().unwrap_or("").as_bytes()) {
            if key == "iids[]"
                && let Ok(iid) = value.parse::<i64>()
            {
                let url = format!("https://kept.example/acme/app/-/issues/{iid}");
                items.push(issue_json(iid, "opened", &[], None, &url));
            }
        }
        ResponseTemplate::new(200).set_body_json(Json::Array(items))
    }
}

#[tokio::test]
async fn a_nested_group_path_is_url_encoded_in_every_request() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let destination = "group/sub/app";
    let encoded = "/api/v4/projects/group%2Fsub%2Fapp";
    Mock::given(method("POST"))
        .and(path(format!("{encoded}/issues")))
        .respond_with(ResponseTemplate::new(201).set_body_json(issue_json(
            14,
            "opened",
            &[],
            None,
            &format!("{}/group/sub/app/-/issues/14", server.uri()),
        )))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("{encoded}/issues/14")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"iid": 14})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{encoded}/issues/14")))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue_json(
            14,
            "opened",
            &[],
            None,
            &format!("{}/group/sub/app/-/issues/14", server.uri()),
        )))
        .mount(&server)
        .await;
    let (_tracker, loaded) = client(&db, &server).await;
    let client = loaded.ready().expect("ready");
    assert_eq!(client.kind(), TrackerKind::GitLab);
    let created = client
        .create_issue(CreateIssue {
            destination,
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the issue creates");
    assert_eq!(created.issue_id, "14");
    assert_eq!(created.key, "#14");
    assert_eq!(
        created.url,
        format!("{}/group/sub/app/-/issues/14", server.uri())
    );
    let issue = IssueRef {
        tracker_id: 1,
        destination: destination.to_owned(),
        issue_id: "14".to_owned(),
        key: "#14".to_owned(),
        url: created.url.clone(),
    };
    client
        .close(&issue, CloseReason::Declined)
        .await
        .expect("closes");
    let outcomes = client
        .read_states(std::slice::from_ref(&issue))
        .await
        .expect("reads");
    assert!(matches!(outcomes.first(), Some(IssueOutcome::Open(_))));
    let requests = server.received_requests().await.expect("record");
    let paths: Vec<&str> = requests.iter().map(|request| request.url.path()).collect();
    assert_eq!(
        paths,
        vec![
            format!("{encoded}/issues"),
            format!("{encoded}/issues/14"),
            format!("{encoded}/issues/14"),
        ]
    );
    let payload = create_payload(&requests[0]);
    assert_eq!(payload["title"], json!("title"));
    assert_eq!(payload["description"], json!("body"));
    assert_eq!(payload["labels"], json!("flakeradar"));
    let close_payload = create_payload(&requests[1]);
    assert_eq!(close_payload["state_event"], json!("close"));
    assert_eq!(close_payload["add_labels"], json!("wontfix"));
}

#[tokio::test]
async fn a_completed_close_removes_a_leftover_declined_label() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let url = format!("{}/acme/app/-/issues/12", server.uri());
    Mock::given(method("PUT"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue_json(
            12,
            "closed",
            &[],
            None,
            &url,
        )))
        .mount(&server)
        .await;
    let (_tracker, loaded) = client(&db, &server).await;
    let client = loaded.ready().expect("ready");
    let issue = IssueRef {
        tracker_id: 1,
        destination: "acme/app".to_owned(),
        issue_id: "12".to_owned(),
        key: "#12".to_owned(),
        url,
    };
    client
        .close(&issue, CloseReason::Completed)
        .await
        .expect("closes");
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 1);
    let payload = create_payload(&requests[0]);
    assert_eq!(payload["state_event"], json!("close"));
    assert_eq!(payload["remove_labels"], json!("wontfix"));
    assert!(payload.get("add_labels").is_none());
}

#[tokio::test]
async fn moved_to_id_wins_over_a_closed_declined_label() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let url = format!("{}/acme/app/-/issues/12", server.uri());
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue_json(
            12,
            "closed",
            &["wontfix"],
            Some(92),
            &url,
        )))
        .mount(&server)
        .await;
    let (_tracker, loaded) = client(&db, &server).await;
    let client = loaded.ready().expect("ready");
    let issue = IssueRef {
        tracker_id: 1,
        destination: "acme/app".to_owned(),
        issue_id: "12".to_owned(),
        key: "#12".to_owned(),
        url,
    };
    let outcomes = client
        .read_states(std::slice::from_ref(&issue))
        .await
        .expect("reads");
    assert!(matches!(
        outcomes.first(),
        Some(IssueOutcome::Moved { readable: None, .. })
    ));
}

#[tokio::test]
async fn closed_issues_are_declined_only_with_the_declined_label() {
    for (labels, expected) in [
        (&["wontfix"][..], "declined"),
        (&["flakeradar"][..], "completed"),
        (&[][..], "completed"),
    ] {
        let db = TestDb::new().await.expect("a test database");
        let server = MockServer::start().await;
        let url = format!("{}/acme/app/-/issues/12", server.uri());
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(issue_json(12, "closed", labels, None, &url)),
            )
            .mount(&server)
            .await;
        let (_tracker, loaded) = client(&db, &server).await;
        let client = loaded.ready().expect("ready");
        let issue = IssueRef {
            tracker_id: 1,
            destination: "acme/app".to_owned(),
            issue_id: "12".to_owned(),
            key: "#12".to_owned(),
            url,
        };
        let outcomes = client
            .read_states(std::slice::from_ref(&issue))
            .await
            .expect("reads");
        match outcomes.first() {
            Some(IssueOutcome::Closed { reason, .. }) if expected == "declined" => {
                assert_eq!(*reason, CloseReason::Declined);
            }
            Some(IssueOutcome::Closed { reason, .. }) => {
                assert_eq!(*reason, CloseReason::Completed);
            }
            other => panic!("expected a closed outcome, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_429_carries_retry_after_and_remaining_and_scrubs_the_token() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "60")
                .insert_header("ratelimit-remaining", "0")
                .set_body_json(json!({"message": format!("slow down {TOKEN}")})),
        )
        .mount(&server)
        .await;
    let (_tracker, loaded) = client(&db, &server).await;
    let client = loaded.ready().expect("ready");
    let error = client
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("a 429 is refused");
    assert_eq!(error.verdict, Verdict::RateLimited);
    assert_eq!(error.retry_after, Some(std::time::Duration::from_secs(60)));
    assert_eq!(error.remaining.as_deref(), Some("0"));
    assert!(error.detail.contains("429"), "{}", error.detail);
    assert!(!error.detail.contains(TOKEN), "{}", error.detail);
}

#[tokio::test]
async fn a_disabled_issues_project_is_not_readable() {
    for body in [
        json!({"issues_access_level": "disabled"}),
        json!({"issues_enabled": false}),
    ] {
        let db = TestDb::new().await.expect("a test database");
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let (_tracker, loaded) = client(&db, &server).await;
        let client = loaded.ready().expect("ready");
        let issue = IssueRef {
            tracker_id: 1,
            destination: "acme/app".to_owned(),
            issue_id: "12".to_owned(),
            key: "#12".to_owned(),
            url: String::new(),
        };
        let outcomes = client
            .read_states(std::slice::from_ref(&issue))
            .await
            .expect("reads");
        assert!(matches!(
            outcomes.first(),
            Some(IssueOutcome::NotFound {
                destination_readable: false
            })
        ));
    }
}

#[tokio::test]
async fn a_state_batch_reads_many_iids_in_one_list_call_and_reports_limits() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let url = format!("{}/acme/app/-/issues/12", server.uri());
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            issue_json(12, "opened", &[], None, &url),
            issue_json(13, "closed", &["wontfix"], None, &url),
        ])))
        .mount(&server)
        .await;
    let (_tracker, loaded) = client(&db, &server).await;
    let client = loaded.ready().expect("ready");
    let limits = client.limits();
    assert_eq!(limits.state_batch, 100);
    assert_eq!(limits.body_max_chars, 1_048_576);
    let issues = [
        IssueRef {
            tracker_id: 1,
            destination: "acme/app".to_owned(),
            issue_id: "12".to_owned(),
            key: "#12".to_owned(),
            url: url.clone(),
        },
        IssueRef {
            tracker_id: 1,
            destination: "acme/app".to_owned(),
            issue_id: "13".to_owned(),
            key: "#13".to_owned(),
            url: url.clone(),
        },
    ];
    let outcomes = client.read_states(&issues).await.expect("reads");
    assert_eq!(outcomes.len(), 2);
    assert!(matches!(outcomes.first(), Some(IssueOutcome::Open(_))));
    assert!(matches!(
        outcomes.get(1),
        Some(IssueOutcome::Closed {
            reason: CloseReason::Declined,
            ..
        })
    ));
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 1, "one list call reads the batch");
    let query = requests[0].url.query().unwrap_or_default();
    assert!(query.contains("12"), "{query}");
    assert!(query.contains("13"), "{query}");
    assert!(query.contains("per_page=100"), "{query}");
}

#[tokio::test]
async fn self_managed_paths_and_api_suffixes_build_the_same_web_base() {
    use flakeradar::trackers::gitlab::rest_base;
    assert_eq!(
        rest_base("https://gitlab.example.com/gitlab"),
        "https://gitlab.example.com/gitlab/api/v4"
    );
    assert_eq!(
        rest_base("https://gitlab.example.com/gitlab/api/v4/"),
        "https://gitlab.example.com/gitlab/api/v4"
    );
    for (address_suffix, expected_request_path) in [
        ("/gitlab", "/gitlab/api/v4/projects/acme%2Fapp/issues"),
        (
            "/gitlab/api/v4",
            "/gitlab/api/v4/projects/acme%2Fapp/issues",
        ),
    ] {
        let db = TestDb::new().await.expect("a test database");
        let server = MockServer::start().await;
        let address = format!("{}{address_suffix}", server.uri());
        Mock::given(method("POST"))
            .and(path(expected_request_path))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"iid": 7})))
            .mount(&server)
            .await;
        let tracker = make_tracker()
            .name("Self-hosted")
            .kind("gitlab")
            .address(&address)
            .credential(TOKEN)
            .create(&db)
            .await;
        let loaded = registry::load_one(
            db.connection(),
            &keys(),
            &Http::new().expect("http"),
            tracker.id,
        )
        .await
        .expect("loads")
        .expect("exists");
        let client = loaded.ready().expect("ready");
        let created = client
            .create_issue(CreateIssue {
                destination: "acme/app",
                title: "title",
                body: "body",
                label: "flakeradar",
            })
            .await
            .expect("creates");
        let web_base = if address.ends_with("/api/v4") {
            format!("{}/gitlab", server.uri())
        } else {
            address.clone()
        };
        assert_eq!(created.url, format!("{web_base}/acme/app/-/issues/7"));
        assert_eq!(
            server.received_requests().await.expect("record")[0]
                .url
                .path(),
            expected_request_path
        );
    }
}

#[tokio::test]
async fn check_connection_names_the_username_and_refuses_a_redirect() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"username": "root", "id": 1})),
        )
        .mount(&server)
        .await;
    let (_tracker, loaded) = client(&db, &server).await;
    let detail = loaded
        .ready()
        .expect("ready")
        .check_connection()
        .await
        .expect("connects");
    assert_eq!(detail, "Signed in as root");

    let other = MockServer::start().await;
    let redirect_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/final", other.uri()).as_str()),
        )
        .mount(&redirect_server)
        .await;
    let row = make_tracker()
        .name("Redirect")
        .kind("gitlab")
        .address(&redirect_server.uri())
        .credential(TOKEN)
        .is_default(false)
        .create(&db)
        .await;
    let loaded = registry::load_one(
        db.connection(),
        &keys(),
        &Http::new().expect("http"),
        row.id,
    )
    .await
    .expect("loads")
    .expect("exists");
    let error = loaded
        .ready()
        .expect("ready")
        .check_connection()
        .await
        .expect_err("a cross-origin redirect stops");
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );
}

#[tokio::test]
async fn an_echoing_error_and_debug_never_print_the_token() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(json!({"message": format!("bad token {TOKEN}")})),
        )
        .mount(&server)
        .await;
    let (_tracker, loaded) = client(&db, &server).await;
    assert!(!format!("{loaded:?}").contains(TOKEN));
    let client = loaded.ready().expect("ready");
    let issue = IssueRef {
        tracker_id: 1,
        destination: "acme/app".to_owned(),
        issue_id: "12".to_owned(),
        key: "#12".to_owned(),
        url: String::new(),
    };
    let error = client
        .read_states(std::slice::from_ref(&issue))
        .await
        .expect_err("a 401 is refused");
    assert!(error.detail.contains("401"), "{}", error.detail);
    assert!(!error.detail.contains(TOKEN), "{}", error.detail);
}

#[tokio::test]
async fn find_issue_reads_by_key_or_work_item_url() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let url = format!("{}/group/sub/app/-/work_items/21", server.uri());
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/group%2Fsub%2Fapp/issues/21"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue_json(
            21,
            "opened",
            &[],
            None,
            &url,
        )))
        .mount(&server)
        .await;
    let (_tracker, loaded) = client(&db, &server).await;
    let client = loaded.ready().expect("ready");
    let found = client
        .find_issue("group/sub/app", Some("#21"), None)
        .await
        .expect("found by key");
    assert_eq!(found.issue_id, "21");
    assert_eq!(found.key, "#21");
    assert_eq!(found.url, url);
    let found = client
        .find_issue("group/sub/app", None, Some(&url))
        .await
        .expect("found by work item url");
    assert_eq!(found.issue_id, "21");
    let before = server.received_requests().await.expect("record").len();
    let outside = client
        .find_issue(
            "group/sub/app",
            None,
            Some(&format!("{}/other/project/-/issues/21", server.uri())),
        )
        .await
        .expect_err("outside destination refused");
    assert_eq!(outside.verdict, Verdict::NotFound);
    assert_eq!(
        server.received_requests().await.expect("record").len(),
        before
    );
}

#[tokio::test]
async fn a_cross_origin_redirect_on_a_read_is_a_tracker_error_not_a_move() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let other = MockServer::start().await;
    let url = format!("{}/acme/app/-/issues/12", server.uri());
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/elsewhere", other.uri()).as_str()),
        )
        .mount(&server)
        .await;
    let (_tracker, loaded) = client(&db, &server).await;
    let client = loaded.ready().expect("ready");
    let issue = IssueRef {
        tracker_id: 1,
        destination: "acme/app".to_owned(),
        issue_id: "12".to_owned(),
        key: "#12".to_owned(),
        url,
    };
    let error = client
        .read_states(std::slice::from_ref(&issue))
        .await
        .expect_err("a cross-origin redirect is a Tracker error");
    assert_eq!(error.verdict, Verdict::Other);
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );
    assert_eq!(error.status, Some(302));
}

#[tokio::test]
async fn a_same_origin_redirect_to_a_gone_issue_keeps_the_link_and_reports_the_lost_access() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let base = server.uri();
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            format!("{base}/api/v4/projects/987/issues/12").as_str(),
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/987/issues/12"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{base}/api/v4/projects/987").as_str()),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/987"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    let (_tracker, loaded) = client(&db, &server).await;
    let client = loaded.ready().expect("ready");
    let issue = IssueRef {
        tracker_id: 1,
        destination: "acme/app".to_owned(),
        issue_id: "12".to_owned(),
        key: "#12".to_owned(),
        url: format!("{base}/acme/app/-/issues/12"),
    };
    let outcomes = client
        .read_states(std::slice::from_ref(&issue))
        .await
        .expect("a 404 after a same-origin redirect is a missing issue");
    assert!(matches!(
        outcomes.first(),
        Some(IssueOutcome::NotFound {
            destination_readable: false
        })
    ));
}

#[tokio::test]
async fn a_cross_origin_redirect_on_create_is_a_tracker_error() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let other = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/elsewhere", other.uri()).as_str()),
        )
        .mount(&server)
        .await;
    let (_tracker, loaded) = client(&db, &server).await;
    let error = loaded
        .ready()
        .expect("ready")
        .create_issue(CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("a cross-origin redirect is refused");
    assert_eq!(error.verdict, Verdict::Other);
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );
}

#[tokio::test]
async fn a_batch_answer_that_is_not_an_array_keeps_every_link() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"message": "not a list"})))
        .mount(&server)
        .await;
    let (_tracker, loaded) = client(&db, &server).await;
    let client = loaded.ready().expect("ready");
    let issues = [
        IssueRef {
            tracker_id: 1,
            destination: "acme/app".to_owned(),
            issue_id: "12".to_owned(),
            key: "#12".to_owned(),
            url: String::new(),
        },
        IssueRef {
            tracker_id: 1,
            destination: "acme/app".to_owned(),
            issue_id: "13".to_owned(),
            key: "#13".to_owned(),
            url: String::new(),
        },
    ];
    let outcomes = client.read_states(&issues).await.expect("reads");
    assert!(
        outcomes
            .iter()
            .all(|outcome| matches!(outcome, IssueOutcome::Unchanged(_))),
        "{outcomes:?}"
    );
    assert_eq!(
        server.received_requests().await.expect("record").len(),
        1,
        "an untrusted list makes no proof read"
    );
}

#[tokio::test]
async fn scope_and_expiry_error_shapes_name_their_description() {
    for (status, body, expected) in [
        (
            403,
            json!({
                "error": "insufficient_scope",
                "error_description": "The request requires higher privileges than provided by the access token.",
                "scope": "ai_workflows mcp api",
            }),
            "higher privileges",
        ),
        (
            401,
            json!({
                "error": "invalid_token",
                "error_description": "Token is expired. You can either do re-authorization or token refresh.",
            }),
            "Token is expired",
        ),
    ] {
        let db = TestDb::new().await.expect("a test database");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v4/projects/acme%2Fapp/issues"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
        let (_tracker, loaded) = client(&db, &server).await;
        let error = loaded
            .ready()
            .expect("ready")
            .create_issue(CreateIssue {
                destination: "acme/app",
                title: "title",
                body: "body",
                label: "flakeradar",
            })
            .await
            .expect_err("refused");
        assert!(error.detail.contains(expected), "{}", error.detail);
        assert!(
            error.detail.contains(&status.to_string()),
            "{}",
            error.detail
        );
        assert!(!error.detail.contains(TOKEN), "{}", error.detail);
    }
}

#[test]
fn tracker_identity_debug_and_api_accessors_omit_the_token() {
    let tracker = direct_tracker("https://gitlab.example.com/gitlab");
    assert_eq!(tracker.name(), "GitLab");
    assert_eq!(tracker.kind(), TrackerKind::GitLab);
    assert_eq!(tracker.row().id, 7);
    assert_eq!(tracker.row().name, "GitLab");
    assert_eq!(
        tracker.api().base_url(),
        "https://gitlab.example.com/gitlab/api/v4"
    );
    let limits = tracker.limits();
    assert_eq!(limits.title_max_chars, 255);
    assert_eq!(limits.body_max_chars, 1_048_576);
    assert_eq!(limits.state_batch, 100);
    let debug = format!("{tracker:?}");
    assert!(debug.contains("GitLabTracker"), "{debug}");
    assert!(
        debug.contains("https://gitlab.example.com/gitlab/api/v4"),
        "{debug}"
    );
    assert!(!debug.contains(TOKEN), "{debug}");
}

#[test]
fn api_builders_expose_the_base_and_contextualize_a_build_failure() {
    let api =
        Api::new(Secret::new(TOKEN), "https://gitlab.example.com/gitlab/").expect("the API builds");
    assert_eq!(api.base_url(), "https://gitlab.example.com/gitlab/api/v4");
    let debug = format!("{api:?}");
    assert!(
        debug.contains("https://gitlab.example.com/gitlab/api/v4"),
        "{debug}"
    );
    assert!(!debug.contains(TOKEN), "{debug}");
    assert_eq!(
        Api::production(Secret::new(TOKEN))
            .expect("production builds")
            .base_url(),
        "https://gitlab.com/api/v4"
    );
    let error = Api::with_client_build(Secret::new(TOKEN), "https://gitlab.example.com", || {
        Err(anyhow::anyhow!("TLS backend failed"))
    })
    .expect_err("a failed build is an error");
    assert_eq!(
        format!("{error:#}"),
        "building the GitLab HTTP client: TLS backend failed"
    );
    let built = Api::with_client_build(Secret::new(TOKEN), "https://gitlab.example.com", || {
        Ok(reqwest::Client::new())
    })
    .expect("the injected client builds");
    assert_eq!(built.base_url(), "https://gitlab.example.com/api/v4");
}

#[tokio::test]
async fn an_invalid_gitlab_url_is_unreachable_without_exposing_the_token() {
    let tracker = direct_tracker("not a URL");
    let error = tracker
        .check_connection()
        .await
        .expect_err("an invalid URL never reaches GitLab");
    assert_eq!(error.verdict, Verdict::Unreachable);
    assert_eq!(error.status, None);
    assert_eq!(error.detail, "invalid GitLab URL: not a URL");
    assert_eq!(error.retry_after, None);
    assert_eq!(error.remaining, None);
    assert!(!error.unstamped);
    assert!(!error.detail.contains(TOKEN));
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one table asserts every failure verdict, status, retry and text shape"
)]
async fn a_failed_create_reports_the_verdict_status_retry_and_text() {
    let cases = [
        (
            429,
            vec![("retry-after", "60"), ("ratelimit-remaining", "0")],
            format!(r#"{{"message":"slow down {TOKEN}"}}"#),
            Verdict::RateLimited,
            Some(60),
            Some("0"),
            vec!["429", "slow down ***"],
        ),
        (
            401,
            vec![],
            r#"{"error":"invalid_token","error_description":"Token is expired."}"#.to_owned(),
            Verdict::Unauthorized,
            None,
            None,
            vec!["401", "Token is expired."],
        ),
        (
            403,
            vec![],
            r#"{"error_description":"higher privileges needed"}"#.to_owned(),
            Verdict::RepoDenied,
            None,
            None,
            vec!["403", "higher privileges needed"],
        ),
        (
            404,
            vec![],
            r#"{"error":"project not found"}"#.to_owned(),
            Verdict::NotFound,
            None,
            None,
            vec!["404", "project not found"],
        ),
        (
            410,
            vec![],
            "{}".to_owned(),
            Verdict::Gone,
            None,
            None,
            vec!["410", "answer without a message"],
        ),
        (
            500,
            vec![],
            format!("upstream exploded {TOKEN}"),
            Verdict::Other,
            None,
            None,
            vec!["500", "non-JSON answer"],
        ),
        (
            503,
            vec![("retry-after", "60"), ("ratelimit-remaining", "9")],
            r#"{"message":42}"#.to_owned(),
            Verdict::Other,
            None,
            None,
            vec!["503", "42"],
        ),
        (
            200,
            vec![],
            r#"{"message":"unexpected success"}"#.to_owned(),
            Verdict::Other,
            None,
            None,
            vec!["200", "unexpected success"],
        ),
        (
            429,
            vec![],
            "{}".to_owned(),
            Verdict::RateLimited,
            None,
            Some("unknown"),
            vec!["429", "answer without a message"],
        ),
    ];
    for (status, headers, body, verdict, retry, remaining, parts) in cases {
        let server = MockServer::start().await;
        let mut response = ResponseTemplate::new(status).set_body_string(body.clone());
        for (name, value) in headers {
            response = response.insert_header(name, value);
        }
        Mock::given(method("POST"))
            .and(path("/api/v4/projects/acme%2Fapp/issues"))
            .respond_with(response)
            .mount(&server)
            .await;
        let error = direct_tracker(&server.uri())
            .create_issue(CreateIssue {
                destination: "acme/app",
                title: "title",
                body: "body",
                label: "flakeradar",
            })
            .await
            .expect_err("the answer is refused");
        assert_eq!(error.verdict, verdict, "{status} {body}");
        assert_eq!(error.status, Some(status), "{status} {body}");
        assert_eq!(
            error.retry_after,
            retry.map(std::time::Duration::from_secs),
            "{status} {body}"
        );
        assert_eq!(error.remaining.as_deref(), remaining, "{status} {body}");
        assert!(!error.unstamped, "{status} {body}");
        assert!(!error.detail.contains(TOKEN), "{status} {body}");
        assert!(
            !error.detail.contains("upstream exploded"),
            "{status} {body}"
        );
        for part in parts {
            assert!(
                error.detail.contains(part),
                "{status} {body}: {} lacks {part}",
                error.detail
            );
        }
    }
}

#[tokio::test]
async fn a_201_create_without_a_usable_iid_is_an_error() {
    let bodies = [
        "[]".to_owned(),
        "created".to_owned(),
        r#"{"web_url":"https://gitlab.example/acme/app/-/issues/7"}"#.to_owned(),
        r#"{"iid":0}"#.to_owned(),
        r#"{"iid":-1}"#.to_owned(),
        r#"{"iid":2147483648}"#.to_owned(),
        r#"{"iid":"12"}"#.to_owned(),
        r#"{"iid":null}"#.to_owned(),
    ];
    for body in bodies {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v4/projects/acme%2Fapp/issues"))
            .respond_with(ResponseTemplate::new(201).set_body_string(body.clone()))
            .mount(&server)
            .await;
        let error = direct_tracker(&server.uri())
            .create_issue(CreateIssue {
                destination: "acme/app",
                title: "title",
                body: "body",
                label: "flakeradar",
            })
            .await
            .expect_err("no iid is refused");
        assert_eq!(error.verdict, Verdict::Other, "{body}");
        assert_eq!(error.status, Some(201), "{body}");
        assert_eq!(
            error.detail, "GitLab issue creation returned 201 with no issue iid",
            "{body}"
        );
        assert_eq!(error.retry_after, None, "{body}");
        assert_eq!(error.remaining, None, "{body}");
        assert!(!error.unstamped, "{body}");
    }
}

#[tokio::test]
async fn create_issue_trusts_only_a_web_url_for_its_own_project_and_iid() {
    let cases: Vec<(&str, WebUrlBuilder, bool)> = vec![
        (
            "dash issues path",
            |base| Some(json!(format!("{base}/acme/app/-/issues/7"))),
            true,
        ),
        (
            "issue path",
            |base| Some(json!(format!("{base}/acme/app/issues/7"))),
            true,
        ),
        (
            "work item path",
            |base| Some(json!(format!("{base}/acme/app/-/work_items/7"))),
            true,
        ),
        ("missing url", |_| None, false),
        ("blank url", |_| Some(json!("   ")), false),
        ("non-string url", |_| Some(json!(7)), false),
        (
            "another host",
            |_| Some(json!("https://elsewhere.example/acme/app/-/issues/7")),
            false,
        ),
        (
            "another scheme",
            |base| {
                Some(json!(
                    base.replacen("http://", "https://", 1) + "/acme/app/-/issues/7"
                ))
            },
            false,
        ),
        (
            "another project",
            |base| Some(json!(format!("{base}/other/app/-/issues/7"))),
            false,
        ),
        (
            "a project nested under the destination",
            |base| Some(json!(format!("{base}/acme/app/other/-/issues/7"))),
            false,
        ),
        (
            "another issue number",
            |base| Some(json!(format!("{base}/acme/app/-/issues/8"))),
            false,
        ),
        (
            "a query string",
            |base| Some(json!(format!("{base}/acme/app/-/issues/7?x=1"))),
            false,
        ),
        (
            "a fragment",
            |base| Some(json!(format!("{base}/acme/app/-/issues/7#note"))),
            false,
        ),
        (
            "another path kind",
            |base| Some(json!(format!("{base}/acme/app/-/merge_requests/7"))),
            false,
        ),
    ];
    for (label, make_url, trusted) in cases {
        let server = MockServer::start().await;
        let base = server.uri();
        let mut body = json!({
            "iid": 7,
            "state": "opened",
            "references": {"short": "#7"},
        });
        if let Some(url) = make_url(&base) {
            body["web_url"] = url;
        }
        Mock::given(method("POST"))
            .and(path("/api/v4/projects/acme%2Fapp/issues"))
            .respond_with(ResponseTemplate::new(201).set_body_json(body))
            .mount(&server)
            .await;
        let created = direct_tracker(&base)
            .create_issue(CreateIssue {
                destination: "acme/app",
                title: "title",
                body: "body",
                label: "flakeradar",
            })
            .await
            .expect("creates");
        assert_eq!(created.issue_id, "7", "{label}");
        let expected = if trusted {
            make_url(&base)
                .and_then(|value| value.as_str().map(str::to_owned))
                .expect("a trusted url")
        } else {
            format!("{base}/acme/app/-/issues/7")
        };
        assert_eq!(created.url, expected, "{label}");
        assert_eq!(created.key, "#7", "{label}");
    }
}

#[tokio::test]
async fn create_issue_displays_only_a_matching_short_reference() {
    let cases = [
        (Some(json!({"short": "#7"})), "#7"),
        (Some(json!({"short": "7"})), "#7"),
        (Some(json!({"short": "#8"})), "#7"),
        (Some(json!({"short": 42})), "#7"),
        (Some(json!({"short": "#007"})), "#007"),
        (Some(json!({})), "#7"),
        (Some(json!({"short": "#7-extra"})), "#7"),
        (None, "#7"),
    ];
    for (references, expected_key) in cases {
        let server = MockServer::start().await;
        let mut body = json!({"iid": 7, "state": "opened"});
        if let Some(references) = references {
            body["references"] = references;
        }
        Mock::given(method("POST"))
            .and(path("/api/v4/projects/acme%2Fapp/issues"))
            .respond_with(ResponseTemplate::new(201).set_body_json(body))
            .mount(&server)
            .await;
        let created = direct_tracker(&server.uri())
            .create_issue(CreateIssue {
                destination: "acme/app",
                title: "title",
                body: "body",
                label: "flakeradar",
            })
            .await
            .expect("creates");
        assert_eq!(created.key, expected_key);
        assert_eq!(created.issue_id, "7");
    }
}

#[tokio::test]
async fn comment_reports_a_bad_id_and_both_created_and_refused_answers() {
    let server = MockServer::start().await;
    let issue = issue_ref("acme/app", "not-a-number", "#12", "");
    let error = direct_tracker(&server.uri())
        .comment(&issue, "hello")
        .await
        .expect_err("a bad stored id is refused");
    assert_eq!(error.verdict, Verdict::Other);
    assert_eq!(error.status, None);
    assert_eq!(
        error.detail,
        "the stored issue id is not a GitLab issue iid"
    );
    assert!(server.received_requests().await.expect("record").is_empty());

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12/notes"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 1})))
        .mount(&server)
        .await;
    let issue = issue_ref("acme/app", "12", "#12", "");
    direct_tracker(&server.uri())
        .comment(&issue, "hello")
        .await
        .expect("the note creates");
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 1);
    assert_eq!(create_payload(&requests[0]), json!({"body": "hello"}));

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12/notes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"message": "refused"})))
        .mount(&server)
        .await;
    let error = direct_tracker(&server.uri())
        .comment(&issue, "hello")
        .await
        .expect_err("a non-201 note is refused");
    assert_eq!(error.verdict, Verdict::Other);
    assert_eq!(error.status, Some(200));
    assert_eq!(error.detail, "GitLab answered 200: refused");
}

#[tokio::test]
async fn close_reports_a_bad_id_and_both_fetched_and_refused_answers() {
    let server = MockServer::start().await;
    let issue = issue_ref("acme/app", "not-a-number", "#12", "");
    let error = direct_tracker(&server.uri())
        .close(&issue, CloseReason::Completed)
        .await
        .expect_err("a bad stored id is refused");
    assert_eq!(error.verdict, Verdict::Other);
    assert_eq!(error.status, None);
    assert_eq!(
        error.detail,
        "the stored issue id is not a GitLab issue iid"
    );
    assert!(server.received_requests().await.expect("record").is_empty());

    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"iid": 12})))
        .mount(&server)
        .await;
    let issue = issue_ref("acme/app", "12", "#12", "");
    direct_tracker(&server.uri())
        .close(&issue, CloseReason::Completed)
        .await
        .expect("closes");
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 1);
    assert_eq!(
        create_payload(&requests[0]),
        json!({"state_event": "close", "remove_labels": "wontfix"})
    );

    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"message": "forbidden"})))
        .mount(&server)
        .await;
    let error = direct_tracker(&server.uri())
        .close(&issue, CloseReason::Completed)
        .await
        .expect_err("a 403 close is refused");
    assert_eq!(error.verdict, Verdict::RepoDenied);
    assert_eq!(error.status, Some(403));
    assert_eq!(error.detail, "GitLab answered 403: forbidden");
}

#[tokio::test]
async fn reopen_reports_a_bad_id_and_both_fetched_and_refused_answers() {
    let server = MockServer::start().await;
    let issue = issue_ref("acme/app", "not-a-number", "#12", "");
    let error = direct_tracker(&server.uri())
        .reopen(&issue)
        .await
        .expect_err("a bad stored id is refused");
    assert_eq!(error.verdict, Verdict::NotFound);
    assert_eq!(error.status, None);
    assert_eq!(
        error.detail,
        "the stored issue id is not a GitLab issue iid"
    );
    assert!(server.received_requests().await.expect("record").is_empty());

    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"iid": 12})))
        .mount(&server)
        .await;
    let issue = issue_ref("acme/app", "12", "#12", "");
    direct_tracker(&server.uri())
        .reopen(&issue)
        .await
        .expect("reopens");
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 1);
    assert_eq!(
        create_payload(&requests[0]),
        json!({"state_event": "reopen"})
    );

    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "missing"})))
        .mount(&server)
        .await;
    let error = direct_tracker(&server.uri())
        .reopen(&issue)
        .await
        .expect_err("a 404 reopen is refused");
    assert_eq!(error.verdict, Verdict::NotFound);
    assert_eq!(error.status, Some(404));
    assert_eq!(error.detail, "GitLab answered 404: missing");
}

#[tokio::test]
async fn find_issue_rejects_unusable_keys_and_urls_before_any_request() {
    let server = MockServer::start().await;
    let base = server.uri();
    let url_cases = [
        String::new(),
        "   ".to_owned(),
        "not a url".to_owned(),
        "ftp://elsewhere.example/acme/app/-/issues/12".to_owned(),
        "https://other.example/acme/app/-/issues/12".to_owned(),
        format!("{base}/acme/app/-/issues/12?x=1"),
        format!("{base}/acme/app/-/issues/12#note"),
        format!("{base}/other/app/-/issues/12"),
        format!("{base}/acme/app/-/merge_requests/12"),
        format!("{base}/acme/app/-/issues/12/notes"),
        format!("{base}/acme/app/-/issues/abc"),
        format!("{base}/acme/app/-/issues/0"),
        format!("{base}/acme/app/-/issues/2147483648"),
    ];
    let tracker = direct_tracker(&base);
    for key in ["abc", "0", "-1", "2147483648", "#2147483648", "", "12abc"] {
        let error = tracker
            .find_issue("acme/app", Some(key), None)
            .await
            .expect_err("an unusable key is refused");
        assert_eq!(error.verdict, Verdict::NotFound, "{key}");
        assert_eq!(error.detail, "the issue key is not a GitLab issue iid");
        assert_eq!(error.status, None);
        assert_eq!(error.retry_after, None);
        assert_eq!(error.remaining, None);
    }
    for url in url_cases {
        let error = tracker
            .find_issue("acme/app", None, Some(&url))
            .await
            .expect_err("an unusable url is refused");
        assert_eq!(error.verdict, Verdict::NotFound, "{url}");
        assert_eq!(
            error.detail,
            "url must be an issue in acme/app: the issue must be on the Repo's Tracker"
        );
        assert_eq!(error.status, None);
        assert_eq!(error.retry_after, None);
        assert_eq!(error.remaining, None);
    }
    let error = tracker
        .find_issue("acme/app", None, None)
        .await
        .expect_err("neither key nor url is refused");
    assert_eq!(error.detail, "a key or a url is required");
    let error = tracker
        .find_issue(
            "acme/app",
            Some("#12"),
            Some(&format!("{base}/acme/app/-/issues/13")),
        )
        .await
        .expect_err("a disagreement is refused");
    assert_eq!(error.detail, "the key and url name different GitLab issues");
    assert_eq!(error.verdict, Verdict::NotFound);
    assert_eq!(error.status, None);
    assert!(server.received_requests().await.expect("record").is_empty());
}

#[tokio::test]
async fn find_issue_accepts_keys_urls_and_agreeing_pairs() {
    let base_forms = [
        (Some("12"), None),
        (Some("#12"), None),
        (None, Some("/-/issues/12")),
        (None, Some("/-/work_items/12")),
        (Some("#12"), Some("/-/issues/12")),
        (Some("12"), Some("/-/work_items/12")),
    ];
    for (key, url_suffix) in base_forms {
        let server = MockServer::start().await;
        let url = format!("{}/acme/app/-/issues/12", server.uri());
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
            .respond_with(ResponseTemplate::new(200).set_body_json(issue_json(
                12,
                "closed",
                &["WONTFIX"],
                None,
                &url,
            )))
            .mount(&server)
            .await;
        let url = url_suffix.map(|suffix| format!("{}/acme/app{suffix}", server.uri()));
        let found = direct_tracker(&server.uri())
            .find_issue("acme/app", key, url.as_deref())
            .await
            .expect("finds");
        assert_eq!(found.issue_id, "12");
        assert_eq!(found.key, "#12");
        assert_eq!(found.url, format!("{}/acme/app/-/issues/12", server.uri()));
        assert_eq!(found.destination, "acme/app");
        assert_eq!(found.state, IssueState::Declined);
        assert_eq!(found.close_reason, CloseReason::Declined);
        let requests = server.received_requests().await.expect("record");
        assert_eq!(requests.len(), 1);
    }
}

#[tokio::test]
async fn find_issue_on_a_self_managed_path_uses_that_web_base() {
    let server = MockServer::start().await;
    let base = format!("{}/gitlab", server.uri());
    Mock::given(method("GET"))
        .and(path("/gitlab/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue_json(
            12,
            "opened",
            &[],
            None,
            &format!("{base}/acme/app/issues/12"),
        )))
        .mount(&server)
        .await;
    let tracker = direct_tracker(&base);
    let url = format!("{base}/acme/app/-/issues/12");
    let found = tracker
        .find_issue("acme/app", None, Some(&url))
        .await
        .expect("finds");
    assert_eq!(found.url, format!("{base}/acme/app/issues/12"));
    assert_eq!(
        server.received_requests().await.expect("record")[0]
            .url
            .path(),
        "/gitlab/api/v4/projects/acme%2Fapp/issues/12"
    );
    let outside = tracker
        .find_issue(
            "acme/app",
            None,
            Some(&format!("{}/acme/app/-/issues/12", server.uri())),
        )
        .await
        .expect_err("a URL without the self-managed path is refused");
    assert_eq!(
        outside.detail,
        "url must be an issue in acme/app: the issue must be on the Repo's Tracker"
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one table asserts every malformed issue answer and redirect"
)]
async fn find_issue_refuses_unusable_answers_and_reports_errors() {
    let other = MockServer::start().await;
    let cases = [
        (
            200,
            "[]".to_owned(),
            Verdict::Other,
            Some(200),
            "GitLab issue answer has no JSON object",
            None,
        ),
        (
            200,
            r#"{"state":"opened"}"#.to_owned(),
            Verdict::Other,
            Some(200),
            "GitLab issue answer carries no usable iid",
            None,
        ),
        (
            200,
            r#"{"iid":0,"state":"opened"}"#.to_owned(),
            Verdict::Other,
            Some(200),
            "GitLab issue answer carries no usable iid",
            None,
        ),
        (
            200,
            r#"{"iid":"12","state":"opened"}"#.to_owned(),
            Verdict::Other,
            Some(200),
            "GitLab issue answer carries no usable iid",
            None,
        ),
        (
            200,
            r#"{"iid":12,"state":"closed","moved_to_id":9}"#.to_owned(),
            Verdict::Gone,
            Some(200),
            "the issue moved to another GitLab project",
            None,
        ),
        (
            404,
            r#"{"message":"missing"}"#.to_owned(),
            Verdict::NotFound,
            Some(404),
            "GitLab answered 404: missing",
            None,
        ),
        (
            429,
            r#"{"message":"slow"}"#.to_owned(),
            Verdict::RateLimited,
            Some(429),
            "GitLab answered 429: slow",
            Some(30),
        ),
    ];
    for (status, body, verdict, expected_status, detail, retry) in cases {
        let server = MockServer::start().await;
        let mut response = ResponseTemplate::new(status).set_body_string(body.clone());
        if retry.is_some() {
            response = response.insert_header("retry-after", "30");
        }
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
            .respond_with(response)
            .mount(&server)
            .await;
        let error = direct_tracker(&server.uri())
            .find_issue("acme/app", Some("#12"), None)
            .await
            .expect_err("the answer is refused");
        assert_eq!(error.verdict, verdict, "{body}");
        assert_eq!(error.status, expected_status, "{body}");
        assert_eq!(error.detail, detail, "{body}");
        assert_eq!(
            error.retry_after,
            retry.map(std::time::Duration::from_secs),
            "{body}"
        );
    }

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            format!("{}/other/app/issues/12", other.uri()).as_str(),
        ))
        .mount(&server)
        .await;
    let error = direct_tracker(&server.uri())
        .find_issue("acme/app", Some("#12"), None)
        .await
        .expect_err("a cross-origin redirect is refused");
    assert_eq!(error.verdict, Verdict::Other);
    assert_eq!(error.status, Some(302));
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );
}

#[tokio::test]
async fn read_states_single_issue_keeps_links_for_unusable_answers() {
    let server = MockServer::start().await;
    let tracker = direct_tracker(&server.uri());
    let original = issue_ref("acme/app", "12", "#12", "https://kept.example/issue/12");
    let outcome = tracker
        .read_states(std::slice::from_ref(&IssueRef {
            issue_id: "not-a-number".to_owned(),
            ..original.clone()
        }))
        .await
        .expect("reads");
    assert_eq!(outcome.len(), 1);
    assert!(server.received_requests().await.expect("record").is_empty());
    match outcome.first() {
        Some(IssueOutcome::Unchanged(found)) => {
            assert_eq!(found.issue_id, "not-a-number");
            assert_eq!(found.key, "#12");
            assert_eq!(found.url, original.url);
        }
        other => panic!("expected unchanged, got {other:?}"),
    }

    let bodies = [
        ("not json", None),
        ("[]", None),
        (r#"{"state":"opened"}"#, None),
        (
            r##"{"iid":12,"state":"opened","references":{"short":"#12"}}"##,
            Some(IssueOutcome::Open(FoundIssue {
                issue_id: "12".to_owned(),
                key: "#12".to_owned(),
                url: original.url.clone(),
                destination: "acme/app".to_owned(),
                state: IssueState::Open,
                close_reason: CloseReason::NoReason,
            })),
        ),
        (
            r##"{"iid":12,"state":"reopened","references":{"short":"#12"}}"##,
            Some(IssueOutcome::Unchanged(FoundIssue {
                issue_id: "12".to_owned(),
                key: "#12".to_owned(),
                url: original.url.clone(),
                destination: "acme/app".to_owned(),
                state: IssueState::Open,
                close_reason: CloseReason::NoReason,
            })),
        ),
        (
            r#"{"iid":12,"state":"opened","web_url":"https://elsewhere.example/acme/app/-/issues/12"}"#,
            Some(IssueOutcome::Open(FoundIssue {
                issue_id: "12".to_owned(),
                key: "#12".to_owned(),
                url: original.url.clone(),
                destination: "acme/app".to_owned(),
                state: IssueState::Open,
                close_reason: CloseReason::NoReason,
            })),
        ),
    ];
    for (body, expected) in bodies {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        let outcomes = direct_tracker(&server.uri())
            .read_states(std::slice::from_ref(&original))
            .await
            .expect("reads");
        match expected {
            Some(expected) => assert_eq!(outcomes.first(), Some(&expected), "{body}"),
            None => match outcomes.first() {
                Some(IssueOutcome::Unchanged(found)) => {
                    assert_eq!(found.issue_id, "12", "{body}");
                    assert_eq!(found.key, "#12", "{body}");
                    assert_eq!(found.url, original.url, "{body}");
                }
                other => panic!("expected unchanged for {body}, got {other:?}"),
            },
        }
    }
}

#[tokio::test]
async fn read_states_batch_maps_found_missing_and_malformed_entries() {
    let server = MockServer::start().await;
    let url = format!("{}/acme/app/-/issues/12", server.uri());
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            issue_json(12, "opened", &[], None, &url),
            {"iid": "bad"},
            {"iid": 0},
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"issues_access_level": "enabled"})),
        )
        .mount(&server)
        .await;
    let issues = [
        issue_ref("acme/app", "12", "#12", &url),
        issue_ref("acme/app", "13", "#13", &url),
    ];
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("reads");
    assert_eq!(outcomes.len(), 2);
    assert!(matches!(
        outcomes.first(),
        Some(IssueOutcome::Open(found)) if found.issue_id == "12"
    ));
    assert!(matches!(
        outcomes.get(1),
        Some(IssueOutcome::Unchanged(found)) if found.issue_id == "13"
    ));
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.path(), "/api/v4/projects/acme%2Fapp/issues");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("reads");
    assert!(outcomes.iter().all(|outcome| matches!(
        outcome,
        IssueOutcome::NotFound {
            destination_readable: false
        }
    )));

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            issue_json(12, "opened", &[], None, &url),
            issue_json(13, "closed", &["wontfix"], None, &url),
        ])))
        .mount(&server)
        .await;
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("reads");
    assert_eq!(outcomes.len(), 2);
    assert!(
        outcomes
            .iter()
            .all(|outcome| !matches!(outcome, IssueOutcome::Unchanged(_)))
    );
    assert_eq!(
        server.received_requests().await.expect("record").len(),
        1,
        "a complete batch makes no readability check"
    );
}

#[tokio::test]
async fn read_states_batch_reports_not_found_redirect_and_error_answers() {
    let other = MockServer::start().await;
    let issues = [
        issue_ref("acme/app", "12", "#12", ""),
        issue_ref("acme/app", "13", "#13", ""),
    ];

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "missing"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "path_with_namespace": "acme/app",
            "issues_enabled": false,
        })))
        .mount(&server)
        .await;
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("reads");
    assert!(outcomes.iter().all(|outcome| matches!(
        outcome,
        IssueOutcome::NotFound {
            destination_readable: false
        }
    )));
    let requests = server.received_requests().await.expect("record");
    let paths: Vec<&str> = requests.iter().map(|request| request.url.path()).collect();
    assert_eq!(
        paths,
        vec![
            "/api/v4/projects/acme%2Fapp/issues",
            "/api/v4/projects/acme%2Fapp/issues/12",
            "/api/v4/projects/acme%2Fapp",
        ],
        "the list 404 proves the first issue and the unreadable project decides the rest"
    );

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            format!("{}/acme/app/issues", other.uri()).as_str(),
        ))
        .mount(&server)
        .await;
    let error = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect_err("a cross-origin batch redirect is refused");
    assert_eq!(error.verdict, Verdict::Other);
    assert_eq!(error.status, Some(302));
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"message": "broken"})))
        .mount(&server)
        .await;
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("a 500 list answers per row");
    assert_eq!(outcomes.len(), 2);
    for outcome in outcomes {
        let IssueOutcome::Failed(error) = outcome else {
            panic!("expected a per-row failure, got {outcome:?}");
        };
        assert_eq!(error.verdict, Verdict::Other);
        assert_eq!(error.status, Some(500));
        assert_eq!(error.detail, "GitLab answered 500: broken");
    }
}

#[tokio::test]
async fn a_missing_issue_checks_whether_the_project_still_reads_issues() {
    let cases = [
        (
            200,
            r#"{"issues_access_level":"enabled"}"#,
            Some(true),
            None,
        ),
        (200, r#"{"issues_enabled":true}"#, Some(true), None),
        (200, "{}", Some(true), None),
        (200, "[]", Some(false), None),
        (
            200,
            r#"{"issues_access_level":"disabled"}"#,
            Some(false),
            None,
        ),
        (200, r#"{"issues_enabled":false}"#, Some(false), None),
        (401, r#"{"message":"no"}"#, Some(false), None),
        (403, r#"{"message":"denied"}"#, Some(false), None),
        (404, r#"{"message":"missing"}"#, Some(false), None),
        (500, "not json", None, Some((Verdict::Other, 500, None))),
        (
            429,
            r#"{"message":"slow"}"#,
            None,
            Some((Verdict::RateLimited, 429, Some(15))),
        ),
    ];
    for (status, body, readable, error_case) in cases {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "missing"})))
            .mount(&server)
            .await;
        let mut project = ResponseTemplate::new(status).set_body_string(body);
        if status == 429 {
            project = project.insert_header("retry-after", "15");
        }
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp"))
            .respond_with(project)
            .mount(&server)
            .await;
        let issue = issue_ref("acme/app", "12", "#12", "");
        let result = direct_tracker(&server.uri())
            .read_states(std::slice::from_ref(&issue))
            .await;
        if let Some((verdict, expected_status, retry)) = error_case {
            let error = result.expect_err("the project check fails");
            assert_eq!(error.verdict, verdict, "{status} {body}");
            assert_eq!(error.status, Some(expected_status), "{status} {body}");
            assert_eq!(
                error.retry_after,
                retry.map(std::time::Duration::from_secs),
                "{status} {body}"
            );
            assert!(error.unstamped, "{status} {body}");
            assert!(
                error
                    .detail
                    .starts_with(&format!("GitLab answered {expected_status}:")),
                "{status} {body}: {}",
                error.detail
            );
        } else {
            let outcomes = result.expect("reads");
            assert!(
                matches!(
                    outcomes.first(),
                    Some(IssueOutcome::NotFound {
                        destination_readable
                    }) if *destination_readable == readable.unwrap_or(false)
                ),
                "{status} {body}: {outcomes:?}"
            );
        }
    }
}

#[tokio::test]
async fn check_connection_only_names_a_safe_username() {
    let long = "a".repeat(101);
    let hundred = "a".repeat(100);
    let cases = [
        (json!({"username": "root"}), "Signed in as root".to_owned()),
        (
            json!({"username": hundred}),
            format!("Signed in as {}", "a".repeat(100)),
        ),
        (json!({"username": long}), "Connected".to_owned()),
        (json!({"username": ""}), "Connected".to_owned()),
        (json!({"username": "bad\u{7}name"}), "Connected".to_owned()),
        (json!({"username": 42}), "Connected".to_owned()),
        (json!({"id": 1}), "Connected".to_owned()),
        (json!([]), "Connected".to_owned()),
        (
            json!({"username": format!("user-{TOKEN}")}),
            "Signed in as user-***".to_owned(),
        ),
    ];
    for (body, expected) in cases {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v4/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let detail = direct_tracker(&server.uri())
            .check_connection()
            .await
            .expect("the answer is accepted");
        assert_eq!(detail, expected);
        assert!(!detail.contains(TOKEN), "{detail}");
    }
}

#[tokio::test]
async fn a_batch_list_error_maps_each_status_and_keeps_the_status() {
    let cases = [
        (401, Verdict::Unauthorized, None),
        (403, Verdict::RepoDenied, None),
        (429, Verdict::RateLimited, Some(30)),
        (500, Verdict::Other, None),
    ];
    for (status, verdict, retry_after) in cases {
        let server = MockServer::start().await;
        let mut answer = ResponseTemplate::new(status).set_body_json(json!({
            "message": format!("status {status}")
        }));
        if status == 429 {
            answer = answer.insert_header("retry-after", "30");
        }
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues"))
            .respond_with(answer)
            .mount(&server)
            .await;
        let issues = [
            issue_ref("acme/app", "12", "#12", ""),
            issue_ref("acme/app", "13", "#13", ""),
        ];
        let result = direct_tracker(&server.uri()).read_states(&issues).await;
        if matches!(status, 401 | 429) {
            let error = result.expect_err("a token-wide list failure is a Tracker error");
            assert_eq!(error.verdict, verdict, "{status}");
            assert_eq!(error.status, Some(status));
            assert_eq!(
                error.retry_after,
                retry_after.map(std::time::Duration::from_secs),
                "{status}"
            );
            assert!(!error.unstamped, "{status}");
            assert!(
                error
                    .detail
                    .starts_with(&format!("GitLab answered {status}:")),
                "{status}: {}",
                error.detail
            );
        } else {
            let outcomes = result.expect("a Destination failure answers per row");
            assert_eq!(outcomes.len(), 2, "{status}");
            for outcome in outcomes {
                let IssueOutcome::Failed(error) = outcome else {
                    panic!("{status}: expected a per-row failure, got {outcome:?}");
                };
                assert_eq!(error.verdict, verdict, "{status}");
                assert_eq!(error.status, Some(status));
                assert!(!error.unstamped, "{status}");
                assert!(
                    error
                        .detail
                        .starts_with(&format!("GitLab answered {status}:")),
                    "{status}: {}",
                    error.detail
                );
            }
        }
    }
}

#[tokio::test]
async fn a_batch_missing_issue_whose_readability_probe_fails_stays_unstamped() {
    let cases = [
        (429, Verdict::RateLimited, Some(15)),
        (500, Verdict::Other, None),
    ];
    for (status, verdict, retry_after) in cases {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        let mut probe = ResponseTemplate::new(status).set_body_json(json!({
            "message": format!("status {status}")
        }));
        if status == 429 {
            probe = probe.insert_header("retry-after", "15");
        }
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp"))
            .respond_with(probe)
            .mount(&server)
            .await;
        let issues = [
            issue_ref("acme/app", "12", "#12", ""),
            issue_ref("acme/app", "13", "#13", ""),
        ];
        let result = direct_tracker(&server.uri()).read_states(&issues).await;
        if status == 429 {
            let error = result.expect_err("a 429 probe stops the read");
            assert_eq!(error.verdict, verdict, "{status}");
            assert_eq!(error.status, Some(status));
            assert_eq!(
                error.retry_after,
                retry_after.map(std::time::Duration::from_secs)
            );
            assert!(error.unstamped, "{status}");
            assert!(
                error
                    .detail
                    .starts_with(&format!("GitLab answered {status}:")),
                "{status}: {}",
                error.detail
            );
        } else {
            let outcomes = result.expect("a failed probe leaves only its rows unresolved");
            assert_eq!(outcomes.len(), 2, "{status}");
            for outcome in outcomes {
                let IssueOutcome::Failed(error) = outcome else {
                    panic!("{status}: expected a per-row failure, got {outcome:?}");
                };
                assert_eq!(error.verdict, verdict, "{status}");
                assert_eq!(error.status, Some(status));
                assert!(error.unstamped, "{status}");
                assert!(
                    error
                        .detail
                        .starts_with(&format!("GitLab answered {status}:")),
                    "{status}: {}",
                    error.detail
                );
            }
        }
    }
}

#[tokio::test]
async fn a_batch_query_pins_all_states_and_the_documented_page_size() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(IssueListResponder)
        .mount(&server)
        .await;
    let issues: Vec<IssueRef> = (1..=100)
        .map(|iid| issue_ref("acme/app", &iid.to_string(), &format!("#{iid}"), ""))
        .collect();
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the batch reads");
    assert_eq!(outcomes.len(), 100);
    assert!(
        outcomes
            .iter()
            .all(|outcome| matches!(outcome, IssueOutcome::Open(_)))
    );
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 1, "one list call answers all 100 issues");
    let query = requests[0].url.query().expect("a query string");
    let parts: Vec<&str> = query.split('&').collect();
    assert!(parts.contains(&"per_page=100"), "{query}");
    assert!(parts.contains(&"state=all"), "{query}");
    assert_eq!(
        parts.iter().filter(|part| part.starts_with("iids")).count(),
        100,
        "one page carries all 100 iids"
    );
}

#[tokio::test]
async fn a_state_read_larger_than_the_batch_limit_splits_into_ordered_list_calls() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(IssueListResponder)
        .mount(&server)
        .await;
    let issues: Vec<IssueRef> = (1..=102)
        .map(|iid| issue_ref("acme/app", &iid.to_string(), &format!("#{iid}"), ""))
        .collect();
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("both batches read");
    assert_eq!(outcomes.len(), 102);
    assert!(
        outcomes
            .iter()
            .all(|outcome| matches!(outcome, IssueOutcome::Open(_)))
    );
    let requests = server.received_requests().await.expect("record");
    let lists: Vec<_> = requests
        .iter()
        .filter(|request| request.url.path() == "/api/v4/projects/acme%2Fapp/issues")
        .collect();
    assert_eq!(lists.len(), 2, "the limit splits the read into two calls");
    for (request, expected) in lists.iter().zip([100_usize, 2]) {
        let query = request.url.query().expect("a query string");
        assert_eq!(
            query
                .split('&')
                .filter(|part| part.starts_with("iids"))
                .count(),
            expected,
            "{query}"
        );
    }
}

#[tokio::test]
async fn a_batch_list_with_a_bad_extra_or_foreign_entry_answers_unchanged() {
    let url = "https://kept.example/acme/app/-/issues/12";
    let cases = vec![
        (
            vec!["12", "13"],
            2,
            vec![
                issue_json(12, "opened", &[], None, url),
                json!({"iid": "bad"}),
            ],
            vec!["open", "unchanged"],
        ),
        (
            vec!["12", "13", "14"],
            3,
            vec![
                issue_json(12, "opened", &[], None, url),
                issue_json(13, "opened", &[], None, url),
                issue_json(13, "opened", &[], None, url),
                issue_json(13, "opened", &[], None, url),
            ],
            vec!["open", "open", "unchanged"],
        ),
        (
            vec!["12", "13"],
            2,
            vec![
                issue_json(12, "opened", &[], None, url),
                issue_json(99, "opened", &[], None, url),
            ],
            vec!["open", "unchanged"],
        ),
    ];
    for (index, (ids, requested, items, expected)) in cases.into_iter().enumerate() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues"))
            .respond_with(ResponseTemplate::new(200).set_body_json(Json::Array(items)))
            .mount(&server)
            .await;
        let issues: Vec<IssueRef> = ids
            .iter()
            .map(|id| issue_ref("acme/app", id, &format!("#{id}"), url))
            .collect();
        let outcomes = direct_tracker(&server.uri())
            .read_states(&issues)
            .await
            .expect("the untrusted batch reads");
        assert_eq!(outcomes.len(), requested, "case {index}");
        for (outcome, expected) in outcomes.iter().zip(expected) {
            match expected {
                "open" => assert!(
                    matches!(outcome, IssueOutcome::Open(_)),
                    "case {index}: {outcome:?}"
                ),
                "unchanged" => assert!(
                    matches!(outcome, IssueOutcome::Unchanged(_)),
                    "case {index}: {outcome:?}"
                ),
                other => panic!("unexpected expectation {other}"),
            }
        }
        assert_eq!(
            server.received_requests().await.expect("record").len(),
            1,
            "case {index}: an untrusted list makes no proof read"
        );
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers the single-read proof outcomes"
)]
async fn a_trusted_list_missing_iid_is_proved_by_the_single_read() {
    let list_url = "https://kept.example/acme/app/-/issues/12";
    let issues = [
        issue_ref("acme/app", "12", "#12", list_url),
        issue_ref("acme/app", "13", "#13", list_url),
    ];

    // The list missed #13 but the single read finds it still open.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue_json(
            12,
            "opened",
            &[],
            None,
            list_url
        )])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/13"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue_json(
            13,
            "opened",
            &[],
            None,
            list_url,
        )))
        .mount(&server)
        .await;
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the trusted list reads");
    assert!(matches!(outcomes.first(), Some(IssueOutcome::Open(found)) if found.issue_id == "12"));
    assert!(matches!(outcomes.get(1), Some(IssueOutcome::Open(found)) if found.issue_id == "13"));
    let requests = server.received_requests().await.expect("record");
    assert_eq!(
        requests.len(),
        2,
        "the rare single read proves the missing iid"
    );
    assert_eq!(
        requests[1].url.path(),
        "/api/v4/projects/acme%2Fapp/issues/13"
    );

    // The single read confirms 404 and the readable project decides NotFound.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue_json(
            12,
            "opened",
            &[],
            None,
            list_url
        )])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/13"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 4,
            "path_with_namespace": "acme/app",
            "issues_access_level": "enabled",
        })))
        .mount(&server)
        .await;
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the trusted list reads");
    assert!(matches!(outcomes.first(), Some(IssueOutcome::Open(_))));
    assert!(matches!(
        outcomes.get(1),
        Some(IssueOutcome::NotFound {
            destination_readable: true
        })
    ));
    assert_eq!(server.received_requests().await.expect("record").len(), 3);

    // A failed single read keeps the answered row and leaves only its own row failed.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue_json(
            12,
            "opened",
            &[],
            None,
            list_url
        )])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/13"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"message": "broken"})))
        .mount(&server)
        .await;
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the trusted list reads");
    assert!(matches!(outcomes.first(), Some(IssueOutcome::Open(_))));
    assert!(matches!(
        outcomes.get(1),
        Some(IssueOutcome::Failed(error)) if error.status == Some(500)
    ));
}

#[tokio::test]
async fn several_missing_iids_share_one_readability_probe_and_unusable_single_answers_keep() {
    let list_url = "https://kept.example/acme/app/-/issues/12";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue_json(
            12,
            "opened",
            &[],
            None,
            list_url
        )])))
        .mount(&server)
        .await;
    for missing in [13, 14] {
        Mock::given(method("GET"))
            .and(path(format!(
                "/api/v4/projects/acme%2Fapp/issues/{missing}"
            )))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "path_with_namespace": "acme/app",
            "issues_enabled": true,
        })))
        .mount(&server)
        .await;
    let issues = [
        issue_ref("acme/app", "12", "#12", list_url),
        issue_ref("acme/app", "13", "#13", list_url),
        issue_ref("acme/app", "14", "#14", list_url),
    ];
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the batch reads");
    assert!(matches!(outcomes.first(), Some(IssueOutcome::Open(_))));
    for outcome in outcomes.iter().skip(1) {
        assert!(matches!(
            outcome,
            IssueOutcome::NotFound {
                destination_readable: true
            }
        ));
    }
    let requests = server.received_requests().await.expect("record");
    assert_eq!(
        requests.len(),
        4,
        "one list, two single reads and one probe"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.url.path() == "/api/v4/projects/acme%2Fapp")
            .count(),
        1,
        "the readability probe is cached for the Destination"
    );

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue_json(
            12,
            "opened",
            &[],
            None,
            list_url
        )])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/13"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues[..2])
        .await
        .expect("the batch reads");
    assert!(matches!(outcomes.first(), Some(IssueOutcome::Open(_))));
    assert!(matches!(outcomes.get(1), Some(IssueOutcome::Unchanged(_))));
    assert_eq!(server.received_requests().await.expect("record").len(), 2);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers project identity and issue visibility answers"
)]
async fn a_batch_project_probe_must_match_the_requested_project_and_say_issues_are_on() {
    let list_url = "https://kept.example/acme/app/-/issues/12";
    let cases = [
        (
            json!({"id": 4, "path_with_namespace": "acme/app", "issues_access_level": "enabled"}),
            Some(true),
        ),
        (
            json!({"id": 9, "path_with_namespace": "other/app", "issues_access_level": "enabled"}),
            None,
        ),
        (
            json!({"id": 4, "path_with_namespace": "acme/app", "issues_access_level": "disabled"}),
            Some(false),
        ),
        (
            json!({"id": 4, "path_with_namespace": "acme/app"}),
            Some(true),
        ),
        (json!([]), Some(false)),
    ];
    for (body, expected) in cases {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue_json(
                12,
                "opened",
                &[],
                None,
                list_url
            )])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues/13"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()))
            .mount(&server)
            .await;
        let issues = [
            issue_ref("acme/app", "12", "#12", list_url),
            issue_ref("acme/app", "13", "#13", list_url),
        ];
        let outcomes = direct_tracker(&server.uri())
            .read_states(&issues)
            .await
            .expect("the batch reads");
        assert!(
            matches!(outcomes.first(), Some(IssueOutcome::Open(_))),
            "{body}"
        );
        match expected {
            Some(readable) => assert!(
                matches!(
                    outcomes.get(1),
                    Some(IssueOutcome::NotFound {
                        destination_readable
                    }) if *destination_readable == readable
                ),
                "{body}: {outcomes:?}"
            ),
            None => assert!(
                matches!(
                    outcomes.get(1),
                    Some(IssueOutcome::Failed(error))
                        if error.verdict == Verdict::Other
                            && error.status == Some(200)
                            && !error.unstamped
                            && error.detail == "GitLab project answer does not identify acme/app"
                ),
                "{body}: {outcomes:?}"
            ),
        }
    }

    // A numeric destination matches the project id.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/4/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue_json(
            12,
            "opened",
            &[],
            None,
            list_url
        )])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/4/issues/13"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/4"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 4,
            "issues_access_level": "enabled",
        })))
        .mount(&server)
        .await;
    let issues = [
        issue_ref("4", "12", "#12", list_url),
        issue_ref("4", "13", "#13", list_url),
    ];
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the batch reads");
    assert!(matches!(
        outcomes.get(1),
        Some(IssueOutcome::NotFound {
            destination_readable: true
        })
    ));

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/4/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue_json(
            12,
            "opened",
            &[],
            None,
            list_url
        )])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/4/issues/13"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/4"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 9,
            "issues_access_level": "enabled",
        })))
        .mount(&server)
        .await;
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the batch reads");
    assert!(matches!(
        outcomes.get(1),
        Some(IssueOutcome::Failed(error))
            if error.verdict == Verdict::Other
                && error.status == Some(200)
                && !error.unstamped
                && error.detail == "GitLab project answer does not identify 4"
    ));
}

#[tokio::test]
async fn a_single_issue_destination_in_a_batch_uses_the_single_read() {
    let list_url = "https://kept.example/acme/a/-/issues/11";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fa/issues/11"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue_json(
            11,
            "opened",
            &[],
            None,
            list_url,
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fb/issues"))
        .respond_with(IssueListResponder)
        .mount(&server)
        .await;
    let issues = [
        issue_ref("acme/a", "11", "#11", list_url),
        issue_ref("acme/b", "21", "#21", ""),
        issue_ref("acme/b", "22", "#22", ""),
    ];
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the batch reads");
    assert!(
        outcomes
            .iter()
            .all(|outcome| matches!(outcome, IssueOutcome::Open(_)))
    );
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 2, "one single read and one list call");
    assert_eq!(
        requests[0].url.path(),
        "/api/v4/projects/acme%2Fa/issues/11"
    );
    assert_eq!(requests[1].url.path(), "/api/v4/projects/acme%2Fb/issues");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fa/issues/11"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"message": "denied"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fb/issues"))
        .respond_with(IssueListResponder)
        .mount(&server)
        .await;
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the batch reads");
    assert!(matches!(
        outcomes.first(),
        Some(IssueOutcome::Failed(error)) if error.verdict == Verdict::RepoDenied
    ));
    assert!(
        outcomes
            .iter()
            .skip(1)
            .all(|outcome| matches!(outcome, IssueOutcome::Open(_)))
    );

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fa/issues/11"))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({"message": "slow"})))
        .mount(&server)
        .await;
    let error = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect_err("a token-wide single read stops the call");
    assert_eq!(error.verdict, Verdict::RateLimited);
    assert_eq!(error.status, Some(429));
}

#[tokio::test]
async fn one_destinations_error_does_not_hide_another_destinations_rows() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fa/issues"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"message": "issues off"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fb/issues"))
        .respond_with(IssueListResponder)
        .mount(&server)
        .await;
    let issues = [
        issue_ref("acme/a", "11", "#11", ""),
        issue_ref("acme/a", "12", "#12", ""),
        issue_ref("acme/b", "21", "#21", ""),
        issue_ref("acme/b", "22", "#22", ""),
    ];
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the batch reads");
    assert_eq!(outcomes.len(), 4);
    for outcome in outcomes.iter().take(2) {
        let IssueOutcome::Failed(error) = outcome else {
            panic!("expected a per-row failure, got {outcome:?}");
        };
        assert_eq!(error.verdict, Verdict::RepoDenied);
        assert_eq!(error.status, Some(403));
    }
    for outcome in outcomes.iter().skip(2) {
        assert!(matches!(outcome, IssueOutcome::Open(_)), "{outcome:?}");
    }
    assert_eq!(server.received_requests().await.expect("record").len(), 2);
}

#[tokio::test]
async fn a_failed_probe_keeps_the_rows_the_list_answered() {
    let list_url = "https://kept.example/acme/app/-/issues/12";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue_json(
            12,
            "opened",
            &[],
            None,
            list_url
        )])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/13"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"message": "broken"})))
        .mount(&server)
        .await;
    let issues = [
        issue_ref("acme/app", "12", "#12", list_url),
        issue_ref("acme/app", "13", "#13", list_url),
    ];
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the batch reads");
    assert!(matches!(outcomes.first(), Some(IssueOutcome::Open(_))));
    let Some(IssueOutcome::Failed(error)) = outcomes.get(1) else {
        panic!("expected a failed row, got {outcomes:?}");
    };
    assert_eq!(error.verdict, Verdict::Other);
    assert_eq!(error.status, Some(500));
    assert!(error.unstamped);
    assert_eq!(server.received_requests().await.expect("record").len(), 3);
}

#[tokio::test]
async fn a_list_404_probe_error_is_token_wide_or_leaves_only_its_rows_failed() {
    let issues = [
        issue_ref("acme/app", "12", "#12", ""),
        issue_ref("acme/app", "13", "#13", ""),
    ];
    for status in [429, 500] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "missing"})))
            .mount(&server)
            .await;
        let probe = ResponseTemplate::new(status)
            .set_body_json(json!({"message": format!("probe {status}")}));
        let probe = if status == 429 {
            probe.insert_header("retry-after", "15")
        } else {
            probe
        };
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp"))
            .respond_with(probe)
            .mount(&server)
            .await;
        let result = direct_tracker(&server.uri()).read_states(&issues).await;
        if status == 429 {
            let error = result.expect_err("a 429 probe is token-wide");
            assert_eq!(error.verdict, Verdict::RateLimited);
            assert_eq!(error.status, Some(429));
            assert!(error.unstamped);
        } else {
            let outcomes = result.expect("a 500 probe fails its rows");
            assert_eq!(outcomes.len(), 2);
            for outcome in outcomes {
                let IssueOutcome::Failed(error) = outcome else {
                    panic!("expected a failed row, got {outcome:?}");
                };
                assert_eq!(error.verdict, Verdict::Other);
                assert_eq!(error.status, Some(500));
                assert!(error.unstamped);
            }
        }
    }
}

#[tokio::test]
async fn a_missing_iids_single_read_error_is_token_wide_or_keeps_answered_rows() {
    let list_url = "https://kept.example/acme/app/-/issues/12";
    let issues = [
        issue_ref("acme/app", "12", "#12", list_url),
        issue_ref("acme/app", "13", "#13", list_url),
    ];
    for status in [401, 500] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue_json(
                12,
                "opened",
                &[],
                None,
                list_url
            )])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/acme%2Fapp/issues/13"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({"message": format!("single {status}")})),
            )
            .mount(&server)
            .await;
        let result = direct_tracker(&server.uri()).read_states(&issues).await;
        if status == 401 {
            let error = result.expect_err("a 401 single read is token-wide");
            assert_eq!(error.verdict, Verdict::Unauthorized);
            assert_eq!(error.status, Some(401));
        } else {
            let outcomes = result.expect("a 500 single read fails its row");
            assert!(matches!(outcomes.first(), Some(IssueOutcome::Open(_))));
            assert!(matches!(
                outcomes.get(1),
                Some(IssueOutcome::Failed(error)) if error.status == Some(500)
            ));
        }
    }

    let other = MockServer::start().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue_json(
            12,
            "opened",
            &[],
            None,
            list_url
        )])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/13"))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            format!("{}/acme/app/issues/13", other.uri()).as_str(),
        ))
        .mount(&server)
        .await;
    let error = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect_err("a cross-origin single read is token-wide");
    assert_eq!(error.status, Some(302));
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );
}

#[tokio::test]
async fn a_list_404_proves_each_iid_through_the_single_read() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "missing"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "iid": 12,
            "state": "opened",
            "references": {"short": "#12"},
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/13"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "path_with_namespace": "acme/app",
            "issues_enabled": true,
        })))
        .mount(&server)
        .await;
    let issues = [
        issue_ref("acme/app", "12", "#12", ""),
        issue_ref("acme/app", "13", "#13", ""),
    ];
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the list 404 falls back to single reads");
    assert!(matches!(
        outcomes.first(),
        Some(IssueOutcome::Open(found)) if found.issue_id == "12"
    ));
    assert!(matches!(
        outcomes.get(1),
        Some(IssueOutcome::NotFound {
            destination_readable: true
        })
    ));
    let requests = server.received_requests().await.expect("record");
    let paths: Vec<&str> = requests.iter().map(|request| request.url.path()).collect();
    assert_eq!(
        paths,
        vec![
            "/api/v4/projects/acme%2Fapp/issues",
            "/api/v4/projects/acme%2Fapp/issues/12",
            "/api/v4/projects/acme%2Fapp/issues/13",
            "/api/v4/projects/acme%2Fapp",
        ]
    );
}

#[tokio::test]
async fn a_list_404_with_a_gone_project_skips_the_remaining_issue_reads() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "missing"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/api/v4/projects/acme%2Fapp/issues/[0-9]+$"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "missing"})))
        .mount(&server)
        .await;
    let issues: Vec<IssueRef> = (1..=100)
        .map(|iid| issue_ref("acme/app", &iid.to_string(), &format!("#{iid}"), ""))
        .collect();
    let outcomes = direct_tracker(&server.uri())
        .read_states(&issues)
        .await
        .expect("the list 404 falls back to one single read");
    assert_eq!(outcomes.len(), 100);
    assert!(outcomes.iter().all(|outcome| matches!(
        outcome,
        IssueOutcome::NotFound {
            destination_readable: false
        }
    )));
    let requests = server.received_requests().await.expect("record");
    let paths: Vec<&str> = requests.iter().map(|request| request.url.path()).collect();
    assert_eq!(
        paths,
        vec![
            "/api/v4/projects/acme%2Fapp/issues",
            "/api/v4/projects/acme%2Fapp/issues/1",
            "/api/v4/projects/acme%2Fapp",
        ],
        "one single read and one project probe decide all 100 missing issues"
    );
}
