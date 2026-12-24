//! GitHub behind the shared Tracker interface and credential registry.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a fixture or outcome failure is the test failing loudly"
)]

use crate::support::github_fixture;
use crate::support::unstopped;
use flakeradar::settings::Secret;
use flakeradar::totp_key::TotpKeys;
use flakeradar::trackers::Api;
use flakeradar::trackers::http::Http;
use flakeradar::trackers::registry::{self, TrackerState};
use flakeradar_test_support::{
    CapturedLog, TEST_KEY, TestDb, make_project, make_test_case, make_tracker, settings,
    system_clock,
};
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "ghs_adapter_secret_token";

fn keys() -> TotpKeys {
    settings(&[("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY)]).totp_keys
}

fn other_keys() -> TotpKeys {
    let map = [
        (
            "FLAKERADAR_ENCRYPTION_KEY",
            "MjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjI=",
        ),
        (
            "FLAKERADAR_ENCRYPTION_KEY_PREVIOUS",
            "MTExMTExMTExMTExMTExMTExMTExMTExMTExMTExMTE=",
        ),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect();
    TotpKeys::from_map(&map).expect("the other keys")
}

#[tokio::test]
async fn registry_states_distinguish_ready_missing_and_unreadable_credentials() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let ready_row = make_tracker()
        .address(&server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    let none_row = make_tracker()
        .name("None")
        .is_default(false)
        .create(&db)
        .await;
    let empty_row = make_tracker()
        .name("Empty")
        .is_default(false)
        .credential("")
        .create(&db)
        .await;
    let off_row = make_tracker()
        .name("Off")
        .is_default(false)
        .credential(TOKEN)
        .create(&db)
        .await;
    flakeradar_db::trackers::set_tracker_enabled(
        db.connection(),
        off_row.id,
        false,
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("disables")
    .expect("exists");
    let http = Http::new().expect("http");
    let loaded = registry::load(db.connection(), &keys(), &http)
        .await
        .expect("the registry loads");
    let state = |id: i32| {
        loaded
            .iter()
            .find(|item| item.tracker.id == id)
            .map(|item| item.state)
    };
    assert_eq!(state(ready_row.id), Some(TrackerState::Ready));
    assert_eq!(state(none_row.id), Some(TrackerState::NoCredential));
    assert_eq!(state(empty_row.id), Some(TrackerState::NoCredential));
    assert_eq!(state(off_row.id), Some(TrackerState::Disabled));
    for id in [none_row.id, empty_row.id, off_row.id] {
        assert!(
            loaded
                .iter()
                .find(|item| item.tracker.id == id)
                .is_some_and(|item| item.ready().is_none()),
            "a non-ready Tracker builds no client"
        );
    }
    let unreadable = registry::load_one(db.connection(), &other_keys(), &http, ready_row.id)
        .await
        .expect("the registry answers")
        .expect("the Tracker exists");
    assert_eq!(unreadable.state, TrackerState::UnreadableCredential);
    assert!(
        !format!("{unreadable:?} {loaded:?}").contains(TOKEN),
        "Debug never prints the token"
    );
}

#[tokio::test]
async fn an_echoing_stub_never_puts_the_token_into_a_detail_or_log() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "message": format!("Bad header {TOKEN}")
        })))
        .mount(&server)
        .await;
    let tracker = make_tracker()
        .address(&server.uri())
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
    let (result, logged) =
        CapturedLog::during_call(async { client.check_connection().await }).await;
    let error = result.expect_err("a 401 refuses the test");
    assert!(error.detail.contains("401"), "{}", error.detail);
    assert!(!error.detail.contains(TOKEN), "{}", error.detail);
    assert!(!logged.contains(TOKEN), "{logged}");
}

#[tokio::test]
async fn check_connection_names_a_login_and_refuses_a_cross_origin_redirect() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"login": "octocat"})))
        .mount(&server)
        .await;
    let tracker = make_tracker()
        .address(&server.uri())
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
    let detail = loaded
        .ready()
        .expect("ready")
        .check_connection()
        .await
        .expect("the login answers");
    assert_eq!(detail, "Signed in as octocat");

    let other = MockServer::start().await;
    let redirect_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/final", other.uri()).as_str()),
        )
        .mount(&redirect_server)
        .await;
    let redirect_row = make_tracker()
        .name("Redirect")
        .is_default(false)
        .address(&redirect_server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    let redirect = registry::load_one(
        db.connection(),
        &keys(),
        &Http::new().expect("http"),
        redirect_row.id,
    )
    .await
    .expect("loads")
    .expect("exists");
    let error = redirect
        .ready()
        .expect("ready")
        .check_connection()
        .await
        .expect_err("a cross-origin redirect with a credential stops");
    assert_eq!(
        error.detail,
        "Redirected to another origin without the credential. Set the address to the final URL."
    );
}

#[tokio::test]
async fn create_issue_builds_urls_from_html_url_or_the_web_base_and_scrubs_errors() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "number": 7,
            "html_url": format!("{}/acme/app/issues/7", server.uri())
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/other/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "number": 9,
            "html_url": "https://elsewhere.example/acme/other/issues/9"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues/8"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 8,
            "state": "open",
            "html_url": ""
        })))
        .mount(&server)
        .await;
    let tracker = make_tracker()
        .address(&server.uri())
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
        .create_issue(flakeradar::trackers::CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the issue creates");
    assert_eq!(created.key, "7");
    assert_eq!(created.url, format!("{}/acme/app/issues/7", server.uri()));
    let fallback = client
        .create_issue(flakeradar::trackers::CreateIssue {
            destination: "acme/other",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the create answer parses");
    assert_eq!(
        fallback.url,
        format!("{}/acme/other/issues/9", server.uri()),
        "an html_url on another origin is refused"
    );

    let issue = flakeradar::trackers::IssueRef {
        tracker_id: tracker.id,
        destination: "acme/app".to_owned(),
        issue_id: "8".to_owned(),
        key: "8".to_owned(),
        url: "https://github.com/acme/app/issues/8".to_owned(),
    };
    let outcomes = client
        .read_states(std::slice::from_ref(&issue))
        .await
        .expect("reads");
    match outcomes.first() {
        Some(flakeradar::trackers::IssueOutcome::Open(found)) => {
            assert_eq!(found.url, "https://github.com/acme/app/issues/8");
        }
        other => panic!("expected an open outcome, got {other:?}"),
    }
    // The raw Api used by legacy tests also exposes the same token redaction.
    let api = Api::new(Secret::new(TOKEN), &server.uri()).expect("api");
    assert!(!format!("{api:?}").contains(TOKEN));
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers the four documented GitHub answers end to end"
)]
async fn full_documented_answers_parse_from_the_whole_body() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/octocat/Hello-World/issues"))
        .respond_with(
            ResponseTemplate::new(201).set_body_string(github_fixture("create_issue.json")),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/octocat/Hello-World/issues/1347"))
        .respond_with(ResponseTemplate::new(200).set_body_string(github_fixture("get_issue.json")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/octocat/Hello-World/issues/99"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/octocat/Hello-World"))
        .respond_with(ResponseTemplate::new(200).set_body_string(github_fixture("get_repo.json")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(github_fixture("get_authenticated_user.json")),
        )
        .mount(&server)
        .await;
    let tracker = make_tracker()
        .address(&server.uri())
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
    assert_eq!(
        client.check_connection().await.expect("the login parses"),
        "Signed in as octocat"
    );
    let created = client
        .create_issue(flakeradar::trackers::CreateIssue {
            destination: "octocat/Hello-World",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the create answer parses");
    assert_eq!(created.key, "1347");
    assert_eq!(
        created.url,
        format!("{}/octocat/Hello-World/issues/1347", server.uri()),
        "a github.com html_url is another origin than the stub, so the web base builds it"
    );
    let issue = flakeradar::trackers::IssueRef {
        tracker_id: tracker.id,
        destination: "octocat/Hello-World".to_owned(),
        issue_id: "1347".to_owned(),
        key: "1347".to_owned(),
        url: "https://github.com/octocat/Hello-World/issues/1347".to_owned(),
    };
    let outcomes = client
        .read_states(std::slice::from_ref(&issue))
        .await
        .expect("the get-issue answer parses");
    match outcomes.first() {
        Some(flakeradar::trackers::IssueOutcome::Open(found)) => {
            assert_eq!(found.key, "1347");
            assert_eq!(
                found.url,
                "https://github.com/octocat/Hello-World/issues/1347"
            );
        }
        other => panic!("expected an open outcome, got {other:?}"),
    }
    let missing = flakeradar::trackers::IssueRef {
        issue_id: "99".to_owned(),
        key: "99".to_owned(),
        ..issue
    };
    let outcomes = client
        .read_states(std::slice::from_ref(&missing))
        .await
        .expect("the 404 probes the repo");
    assert!(matches!(
        outcomes.first(),
        Some(flakeradar::trackers::IssueOutcome::NotFound {
            destination_readable: true
        })
    ));
}

#[tokio::test]
async fn a_no_credential_tracker_files_nothing_and_sends_no_request() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let project = make_project()
        .repo("acme/app")
        .project("default")
        .create(&db)
        .await;
    let test = make_test_case(&project)
        .flakiness_score(0.5)
        .confirmed_flake_count(2)
        .create(&db)
        .await;
    make_tracker().address(&server.uri()).create(&db).await;
    let loaded = registry::load(db.connection(), &keys(), &Http::new().expect("http"))
        .await
        .expect("loads");
    assert_eq!(
        loaded.first().map(|item| item.state),
        Some(TrackerState::NoCredential)
    );
    let report = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        flakeradar_core::model::EntityKind::Test,
        &[test.id],
        &settings(&[("FLAKERADAR_ISSUE_MIN_SCORE", "0.3")]),
        &loaded,
        &system_clock(),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(report.linked.is_empty());
    assert!(server.received_requests().await.expect("record").is_empty());
}

#[tokio::test]
async fn a_json_escaped_token_never_reaches_a_detail_log_last_error_or_debug() {
    const ESCAPED_TOKEN: &str = "ghs_super_secret_token";
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/app")
        .project("default")
        .create(&db)
        .await;
    let test = make_test_case(&project)
        .flakiness_score(0.5)
        .confirmed_flake_count(2)
        .create(&db)
        .await;
    let server = MockServer::start().await;
    let escaped = ESCAPED_TOKEN.replace('_', "\\u005F");
    let body = format!("{{\"message\":\"Bad header {escaped}\"}}");
    for (verb, route) in [
        (method("GET"), "/user".to_owned()),
        (method("POST"), "/repos/acme/app/issues".to_owned()),
    ] {
        Mock::given(verb)
            .and(path(route))
            .respond_with(ResponseTemplate::new(401).set_body_string(body.clone()))
            .mount(&server)
            .await;
    }
    let tracker = make_tracker()
        .address(&server.uri())
        .credential(ESCAPED_TOKEN)
        .create(&db)
        .await;
    let row = flakeradar_db::trackers::tracker_row(db.connection(), tracker.id)
        .await
        .expect("reads")
        .expect("exists");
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
    let (result, logged) =
        CapturedLog::during_call(async { client.check_connection().await }).await;
    let error = result.expect_err("the 401 refuses");
    assert!(!error.detail.contains(ESCAPED_TOKEN), "{}", error.detail);
    assert!(error.detail.contains("***"), "{}", error.detail);
    assert!(!logged.contains(ESCAPED_TOKEN), "{logged}");
    assert!(!format!("{loaded:?} {row:?}").contains(ESCAPED_TOKEN));
    let github = flakeradar::trackers::GithubTracker::new(
        row,
        Secret::new(ESCAPED_TOKEN),
        Http::new().expect("http"),
    )
    .expect("the tracker builds");
    assert!(!format!("{github:?}").contains(ESCAPED_TOKEN));

    let settings = settings(&[
        ("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY),
        ("FLAKERADAR_ISSUE_MIN_SCORE", "0.3"),
    ]);
    let (_report, logged) =
        CapturedLog::during_call(flakeradar::trackers::filing::file_for_clients(
            db.connection(),
            flakeradar_core::model::EntityKind::Test,
            &[test.id],
            &settings,
            std::slice::from_ref(&loaded),
            &system_clock(),
            &unstopped(),
        ))
        .await;
    assert!(!logged.contains(ESCAPED_TOKEN), "{logged}");
    let row = flakeradar_db::trackers::tracker_row(db.connection(), tracker.id)
        .await
        .expect("reads")
        .expect("exists");
    let last_error = row.last_error.as_deref().unwrap_or_default();
    assert!(!last_error.contains(ESCAPED_TOKEN), "{last_error}");
    assert!(last_error.contains("***"), "{last_error}");
}

#[tokio::test]
async fn a_rate_limit_header_and_a_long_message_are_scrubbed_and_capped() {
    const SECRET: &str = "ghs_ratelimit_secret_token";
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("x-ratelimit-remaining", SECRET)
                .set_body_json(json!({"message": "slow down"})),
        )
        .mount(&server)
        .await;
    let tracker = make_tracker()
        .address(&server.uri())
        .credential(SECRET)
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
    let error = loaded
        .ready()
        .expect("ready")
        .create_issue(flakeradar::trackers::CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("the 429 refuses");
    let remaining = error.remaining.as_deref().unwrap_or_default();
    assert!(!remaining.contains(SECRET), "{remaining}");
    assert_eq!(remaining, "***");

    let other = MockServer::start().await;
    let long = "m".repeat(1000);
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"message": long})))
        .mount(&other)
        .await;
    let long_tracker = make_tracker()
        .name("Long")
        .is_default(false)
        .address(&other.uri())
        .credential(SECRET)
        .create(&db)
        .await;
    let loaded_long = registry::load_one(
        db.connection(),
        &keys(),
        &Http::new().expect("http"),
        long_tracker.id,
    )
    .await
    .expect("loads")
    .expect("exists");
    let error = loaded_long
        .ready()
        .expect("ready")
        .create_issue(flakeradar::trackers::CreateIssue {
            destination: "acme/app",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("the 403 refuses");
    assert!(
        error.detail.chars().count() <= 300,
        "detail is capped: {}",
        error.detail.chars().count()
    );
    assert!(!error.detail.contains(&"m".repeat(301)), "{}", error.detail);
}

#[tokio::test]
async fn a_json_error_without_a_message_is_named_as_such() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"error": "nope"})))
        .mount(&server)
        .await;
    let tracker = make_tracker()
        .address(&server.uri())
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
    let error = loaded
        .ready()
        .expect("ready")
        .check_connection()
        .await
        .expect_err("the 403 refuses");
    assert!(
        error.detail.contains("answer without a message"),
        "{}",
        error.detail
    );
    assert!(!error.detail.contains("non-JSON"), "{}", error.detail);
}

#[tokio::test]
async fn a_not_found_issue_probes_the_repo_for_readable_issues() {
    let cases = [
        (200, json!({"has_issues": true}), Some(true)),
        (200, json!({"has_issues": false}), Some(false)),
        (401, json!({"message": "no"}), Some(false)),
        (403, json!({"message": "forbidden"}), Some(false)),
        (404, json!({"message": "missing"}), Some(false)),
        (410, json!({"message": "gone"}), None),
        (500, json!({"message": "boom"}), None),
    ];
    for (probe_status, probe_body, wanted) in cases {
        let db = TestDb::new().await.expect("a test database");
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repos/acme/app/issues/8"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "no"})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/acme/app"))
            .respond_with(ResponseTemplate::new(probe_status).set_body_json(probe_body.clone()))
            .mount(&server)
            .await;
        let tracker = make_tracker()
            .address(&server.uri())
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
        let issue = flakeradar::trackers::IssueRef {
            tracker_id: tracker.id,
            destination: "acme/app".to_owned(),
            issue_id: "8".to_owned(),
            key: "8".to_owned(),
            url: "https://github.com/acme/app/issues/8".to_owned(),
        };
        let result = client.read_states(std::slice::from_ref(&issue)).await;
        match wanted {
            Some(readable) => match result.expect("the read answers").first() {
                Some(flakeradar::trackers::IssueOutcome::NotFound {
                    destination_readable,
                }) => assert_eq!(
                    *destination_readable, readable,
                    "probe status {probe_status}"
                ),
                other => panic!("expected NotFound for {probe_status}, got {other:?}"),
            },
            None => assert!(result.is_err(), "probe status {probe_status} is an error"),
        }
    }
}

#[tokio::test]
async fn a_redirect_that_answers_not_found_is_moved_without_a_new_place() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues/8"))
        .respond_with(
            ResponseTemplate::new(301).insert_header("location", "/repos/acme/app/issues/9"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues/9"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "no"})))
        .mount(&server)
        .await;
    let tracker = make_tracker()
        .address(&server.uri())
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
    let issue = flakeradar::trackers::IssueRef {
        tracker_id: tracker.id,
        destination: "acme/app".to_owned(),
        issue_id: "8".to_owned(),
        key: "8".to_owned(),
        url: "https://github.com/acme/app/issues/8".to_owned(),
    };
    let outcomes = loaded
        .ready()
        .expect("ready")
        .read_states(std::slice::from_ref(&issue))
        .await
        .expect("the redirected read answers");
    assert!(
        matches!(
            outcomes.first(),
            Some(flakeradar::trackers::IssueOutcome::Moved { readable: None, .. })
        ),
        "{outcomes:?}"
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one adapter scenario covers login, close-reason and bad-id branches"
)]
async fn login_validation_and_close_reasons_and_unusable_issue_ids_answer() {
    use flakeradar::trackers::{CloseReason, IssueRef};
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let logins = std::sync::Arc::new(std::sync::Mutex::new(vec![
        String::new(),
        "x".repeat(101),
        "bad\u{1}login".to_owned(),
        "octocat".to_owned(),
    ]));
    let logins_for_stub = std::sync::Arc::clone(&logins);
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(move |_request: &wiremock::Request| {
            let login = logins_for_stub
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(0);
            ResponseTemplate::new(200).set_body_json(json!({"login": login}))
        })
        .mount(&server)
        .await;
    for (index, expected) in [
        "Connected",
        "Connected",
        "Connected",
        "Signed in as octocat",
    ]
    .into_iter()
    .enumerate()
    {
        let tracker = make_tracker()
            .name(&format!("Login{index}"))
            .address(&server.uri())
            .credential(TOKEN)
            .is_default(false)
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
        assert_eq!(
            loaded
                .ready()
                .expect("ready")
                .check_connection()
                .await
                .expect("answers"),
            expected
        );
    }
    let public = make_tracker()
        .name("PublicGitHub")
        .address("https://github.com/")
        .is_default(false)
        .create(&db)
        .await;
    let row = flakeradar_db::trackers::tracker_row(db.connection(), public.id)
        .await
        .expect("reads")
        .expect("exists");
    let tracker = flakeradar::trackers::GithubTracker::new(
        row,
        Secret::new(TOKEN),
        Http::new().expect("http"),
    )
    .expect("builds");
    assert!(format!("{tracker:?}").contains("https://api.github.com"));

    let closes = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path("/repos/acme/app/issues/12"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&closes)
        .await;
    let tracker = make_tracker()
        .name("Closes")
        .address(&closes.uri())
        .credential(TOKEN)
        .is_default(false)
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
    let issue = IssueRef {
        tracker_id: tracker.id,
        destination: "acme/app".to_owned(),
        issue_id: "12".to_owned(),
        key: "12".to_owned(),
        url: String::new(),
    };
    for reason in [
        CloseReason::Completed,
        CloseReason::Declined,
        CloseReason::NoReason,
    ] {
        client
            .close(&issue, reason)
            .await
            .expect("the close answers");
    }
    let bad = IssueRef {
        issue_id: "not-a-number".to_owned(),
        ..issue.clone()
    };
    assert!(client.comment(&bad, "body").await.is_err());
    assert!(client.close(&bad, CloseReason::NoReason).await.is_err());
    assert!(client.reopen(&bad).await.is_err());
    let requests = closes.received_requests().await.expect("record");
    assert_eq!(requests.len(), 3);
    let reasons: Vec<String> = requests
        .iter()
        .map(|request| {
            serde_json::from_slice::<serde_json::Value>(&request.body)
                .expect("JSON body")
                .get("state_reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("none")
                .to_owned()
        })
        .collect();
    assert_eq!(reasons, vec!["completed", "not_planned", "none"]);
}

#[tokio::test]
async fn find_issue_reads_by_key_or_url_and_refuses_outside_the_destination() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let body = json!({
        "number": 1347,
        "state": "open",
        "html_url": format!("{}/octocat/Hello-World/issues/1347", server.uri())
    });
    Mock::given(method("GET"))
        .and(path("/repos/octocat/Hello-World/issues/1347"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let tracker = make_tracker()
        .address(&server.uri())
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
    let by_key = client
        .find_issue("octocat/Hello-World", Some("#1347"), None)
        .await
        .expect("the issue is found by key");
    assert_eq!(by_key.issue_id, "1347");
    assert_eq!(by_key.key, "1347");
    assert_eq!(
        by_key.url,
        format!("{}/octocat/Hello-World/issues/1347", server.uri())
    );
    let by_url = client
        .find_issue(
            "octocat/Hello-World",
            None,
            Some(&format!("{}/octocat/Hello-World/issues/1347", server.uri())),
        )
        .await
        .expect("the issue is found by url");
    assert_eq!(by_url.issue_id, "1347");
    let before = server.received_requests().await.expect("record").len();
    let outside = client
        .find_issue(
            "octocat/Hello-World",
            Some("1347"),
            Some(&format!("{}/other/repo/issues/1347", server.uri())),
        )
        .await
        .expect_err("a url outside the destination is refused");
    assert_eq!(outside.verdict, flakeradar::trackers::Verdict::NotFound);
    assert_eq!(
        server.received_requests().await.expect("record").len(),
        before,
        "a refused url sends no request"
    );
}

#[tokio::test]
async fn a_destination_with_dot_parts_never_reaches_a_tracker_and_parts_are_encoded() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let tracker = make_tracker()
        .address(&server.uri())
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

    for destination in ["../..", "owner/../repo", "owner/./repo"] {
        let refused = client
            .create_issue(flakeradar::trackers::CreateIssue {
                destination,
                title: "title",
                body: "body",
                label: "flakeradar",
            })
            .await
            .expect_err("a dot part is refused before any request");
        assert!(
            refused.detail.contains("not a valid Repo path"),
            "{destination}: {}",
            refused.detail
        );
    }
    let stored = flakeradar::trackers::IssueRef {
        tracker_id: tracker.id,
        destination: "owner/../repo".to_owned(),
        issue_id: "8".to_owned(),
        key: "8".to_owned(),
        url: "https://github.com/owner/repo/issues/8".to_owned(),
    };
    assert!(
        client
            .read_states(std::slice::from_ref(&stored))
            .await
            .is_err(),
        "a stored Destination with a dot part is refused before any request"
    );
    assert!(
        server
            .received_requests()
            .await
            .expect("a record")
            .is_empty(),
        "no request carried the credential to the refused destinations"
    );

    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 7})))
        .mount(&server)
        .await;
    client
        .create_issue(flakeradar::trackers::CreateIssue {
            destination: "acme/a#b?c%d",
            title: "title",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("the encoded destination creates an issue");
    let requests = server.received_requests().await.expect("a record");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.path(), "/repos/acme/a%23b%3Fc%25d/issues");
    assert!(requests[0].url.query().is_none());
    assert!(requests[0].url.fragment().is_none());
}

#[tokio::test]
async fn default_keyed_methods_delegate_to_the_plain_write() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 7})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues/7/comments"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({})))
        .mount(&server)
        .await;
    let tracker = make_tracker()
        .address(&server.uri())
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
    let key = flakeradar_db::tracker_write_keys::IdempotencyKey::generate();
    let created = client
        .create_issue_with_key(
            flakeradar::trackers::CreateIssue {
                destination: "acme/app",
                title: "title",
                body: "body",
                label: "flakeradar",
            },
            &key,
        )
        .await
        .expect("the issue creates through the default keyed method");
    assert_eq!(created.key, "7");
    let issue = flakeradar::trackers::IssueRef {
        tracker_id: tracker.id,
        destination: "acme/app".to_owned(),
        issue_id: "7".to_owned(),
        key: "7".to_owned(),
        url: format!("{}/acme/app/issues/7", server.uri()),
    };
    client
        .comment_with_key(&issue, "note", &key)
        .await
        .expect("the comment posts through the default keyed method");
    let requests = server.received_requests().await.expect("a record");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url.path(), "/repos/acme/app/issues");
    assert_eq!(requests[1].url.path(), "/repos/acme/app/issues/7/comments");
    assert!(
        requests
            .iter()
            .all(|request| request.headers.get("idempotency-key").is_none()),
        "a non-keyed Tracker sends no idempotency key"
    );
}
