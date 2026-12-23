//! GitLab adapter details beyond the shared suite: encoding, mapping, limits.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a fixture or assertion failure is the test failing loudly"
)]

use flakeradar::trackers::http::Http;
use flakeradar::trackers::registry;
use flakeradar::trackers::{CloseReason, CreateIssue, IssueOutcome, IssueRef};
use flakeradar_core::tracker::TrackerKind;
use flakeradar_test_support::{TEST_KEY, TestDb, make_tracker, settings};
use serde_json::{Value as Json, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const TOKEN: &str = "glpat_secret_token_value";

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
    assert_eq!(error.verdict, flakeradar::trackers::Verdict::RateLimited);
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
    assert_eq!(outside.verdict, flakeradar::trackers::Verdict::NotFound);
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
    assert_eq!(error.verdict, flakeradar::trackers::Verdict::Other);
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
    assert_eq!(error.verdict, flakeradar::trackers::Verdict::Other);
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
