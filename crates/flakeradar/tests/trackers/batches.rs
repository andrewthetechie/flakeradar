//! Shared per-Tracker batches: isolation, health and disabled filtering.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a fixture failure is the test failing loudly"
)]

use flakeradar::settings::Settings;
use flakeradar::totp_key::TotpKeys;
use flakeradar::trackers::http::Http;
use flakeradar::trackers::registry::{self, LoadedTracker};
use flakeradar_db::trackers::{self, RepoAssignmentChoice};
use flakeradar_test_support::{
    FIXTURE_INSTANT, TEST_KEY, TestDb, make_project, make_test_case, make_tracker, system_clock,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "ghs_batch_secret_token";

fn settings() -> Settings {
    let map = [
        ("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY),
        ("FLAKERADAR_GITHUB_ISSUE_MIN_SCORE", "0.3"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect();
    Settings::from_map(&map).expect("the test settings")
}

fn keys() -> TotpKeys {
    settings().totp_keys
}

async fn flaky_test_in(db: &TestDb, repo: &str) -> i32 {
    let project = make_project()
        .repo(repo)
        .project("default")
        .create(db)
        .await;
    make_test_case(&project)
        .flakiness_score(0.5)
        .confirmed_flake_count(2)
        .create(db)
        .await
        .id
}

#[tokio::test]
async fn one_failing_tracker_leaves_another_trackers_filing_and_health_alone() {
    let db = TestDb::new().await.expect("a test database");
    let a_server = MockServer::start().await;
    let b_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/a/issues"))
        .respond_with(ResponseTemplate::new(500).set_body_string("exploded"))
        .mount(&a_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/b/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 7})))
        .mount(&b_server)
        .await;
    let a = make_tracker()
        .name("A")
        .address(&a_server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    let b = make_tracker()
        .name("B")
        .is_default(false)
        .address(&b_server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    let a_test = flaky_test_in(&db, "acme/a").await;
    let b_test = flaky_test_in(&db, "acme/b").await;
    trackers::assign_repo(
        db.connection(),
        "acme/b",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(b.id),
            destination: None,
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the Repo assignment stores");
    let loaded: Vec<LoadedTracker> =
        registry::load(db.connection(), &keys(), &Http::new().expect("http"))
            .await
            .expect("loads");
    assert_eq!(loaded.len(), 2);
    let settings = settings();
    let report = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        flakeradar_core::model::EntityKind::Test,
        &[a_test, b_test],
        &settings,
        &loaded,
        &system_clock(),
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(report.linked, std::collections::BTreeSet::from([b_test]));
    assert_eq!(
        flakeradar_test_support::link_of(&db, flakeradar_core::model::EntityKind::Test, b_test)
            .await
            .number,
        Some(7)
    );
    assert_eq!(
        flakeradar_test_support::link_of(&db, flakeradar_core::model::EntityKind::Test, a_test)
            .await
            .number,
        None
    );
    let a_row = trackers::tracker_row(db.connection(), a.id)
        .await
        .expect("reads")
        .expect("exists");
    let b_row = trackers::tracker_row(db.connection(), b.id)
        .await
        .expect("reads")
        .expect("exists");
    assert!(a_row.last_error.is_some());
    assert!(a_row.last_success_at.is_none());
    assert!(
        a_row
            .last_error
            .as_deref()
            .is_some_and(|text| text.contains("500"))
    );
    assert!(b_row.last_success_at.is_some());
    assert!(b_row.last_error.is_none());
}

#[tokio::test]
async fn a_disabled_tracker_files_nothing_and_keeps_its_links() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let tracker = make_tracker()
        .address(&server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    trackers::set_tracker_enabled(db.connection(), tracker.id, false, FIXTURE_INSTANT)
        .await
        .expect("disables")
        .expect("exists");
    let test = flaky_test_in(&db, "acme/a").await;
    let loaded = registry::load(db.connection(), &keys(), &Http::new().expect("http"))
        .await
        .expect("loads");
    let report = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        flakeradar_core::model::EntityKind::Test,
        &[test],
        &settings(),
        &loaded,
        &system_clock(),
        &CancellationToken::new(),
    )
    .await;
    assert!(report.linked.is_empty());
    assert!(server.received_requests().await.expect("record").is_empty());
    assert_eq!(
        flakeradar_test_support::link_of(&db, flakeradar_core::model::EntityKind::Test, test)
            .await
            .number,
        None
    );
}

#[tokio::test]
async fn post_delete_close_invokes_each_issues_own_tracker() {
    let db = TestDb::new().await.expect("a test database");
    let a_server = MockServer::start().await;
    let b_server = MockServer::start().await;
    for (server, path_prefix) in [
        (&a_server, "/repos/acme/a/issues/11"),
        (&b_server, "/repos/acme/b/issues/22"),
    ] {
        Mock::given(method("POST"))
            .and(path(format!("{path_prefix}/comments")))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("PATCH"))
            .and(path(path_prefix))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(server)
            .await;
    }
    let a = make_tracker()
        .name("A")
        .address(&a_server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    let b = make_tracker()
        .name("B")
        .is_default(false)
        .address(&b_server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    let a_test = flaky_test_in(&db, "acme/a").await;
    let b_test = flaky_test_in(&db, "acme/b").await;
    for (test, tracker_id, destination, number) in [
        (a_test, a.id, "acme/a", "11"),
        (b_test, b.id, "acme/b", "22"),
    ] {
        flakeradar_db::issue_links::store_filed_link(
            db.connection(),
            flakeradar_db::issue_links::IssueTarget {
                entity: flakeradar_core::model::EntityKind::Test,
                entity_id: test,
            },
            flakeradar_db::issue_links::NewFiledLink {
                tracker_id: Some(tracker_id),
                destination: Some(destination.to_owned()),
                issue_id: number.to_owned(),
                key: number.to_owned(),
                url: format!("https://github.com/{destination}/issues/{number}"),
            },
            FIXTURE_INSTANT,
        )
        .await
        .expect("the link stores");
    }
    let filed = vec![
        flakeradar_db::FiledIssue {
            tracker_id: a.id,
            destination: "acme/a".to_owned(),
            issue_id: "11".to_owned(),
        },
        flakeradar_db::FiledIssue {
            tracker_id: b.id,
            destination: "acme/b".to_owned(),
            issue_id: "22".to_owned(),
        },
    ];
    let http = Http::new().expect("http");
    flakeradar::trackers::sync::close_filed_for_trackers(db.connection(), &keys(), &http, &filed)
        .await;
    assert_eq!(a_server.received_requests().await.expect("record").len(), 2);
    assert_eq!(b_server.received_requests().await.expect("record").len(), 2);
}
