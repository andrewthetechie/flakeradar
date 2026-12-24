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
use flakeradar::trackers::sync_closed_issues_for_clients;
use flakeradar_core::model::EntityKind;
use flakeradar_db::issue_links::{self, IssueTarget, NewFiledLink};
use flakeradar_db::trackers::{self, RepoAssignmentChoice};
use flakeradar_test_support::{
    FIXTURE_INSTANT, TEST_KEY, TestDb, make_project, make_test_case, make_tracker, system_clock,
};
use sea_orm::ConnectionTrait as _;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "ghs_batch_secret_token";

fn settings() -> Settings {
    let map = [
        ("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY),
        ("FLAKERADAR_ISSUE_MIN_SCORE", "0.3"),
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
        EntityKind::Test,
        &[a_test, b_test],
        &settings,
        &loaded,
        &system_clock(),
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(report.linked, std::collections::BTreeSet::from([b_test]));
    assert_eq!(
        flakeradar_test_support::link_of(&db, EntityKind::Test, b_test)
            .await
            .number,
        Some(7)
    );
    assert_eq!(
        flakeradar_test_support::link_of(&db, EntityKind::Test, a_test)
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
async fn a_failing_forgejo_tracker_leaves_a_github_trackers_filing_and_health_alone() {
    let db = TestDb::new().await.expect("a test database");
    let a_server = MockServer::start().await;
    let b_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/a/labels"))
        .respond_with(ResponseTemplate::new(500).set_body_string("exploded"))
        .mount(&a_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/b/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 7})))
        .mount(&b_server)
        .await;
    let a = make_tracker()
        .name("Forgejo")
        .kind("forgejo")
        .address(&a_server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    let b = make_tracker()
        .name("GitHub")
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
        EntityKind::Test,
        &[a_test, b_test],
        &settings,
        &loaded,
        &system_clock(),
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(report.linked, std::collections::BTreeSet::from([b_test]));
    assert_eq!(
        flakeradar_test_support::link_of(&db, EntityKind::Test, b_test)
            .await
            .number,
        Some(7)
    );
    assert_eq!(
        flakeradar_test_support::link_of(&db, EntityKind::Test, a_test)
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
    assert!(
        a_row
            .last_error
            .as_deref()
            .is_some_and(|text| text.contains("500")),
        "{:?}",
        a_row.last_error
    );
    assert!(a_row.last_success_at.is_none());
    assert!(b_row.last_success_at.is_some());
    assert!(b_row.last_error.is_none());
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test checks GitLab failure isolation and Forgejo filing and health"
)]
async fn a_failing_gitlab_tracker_leaves_a_forgejo_trackers_filing_and_health_alone() {
    let db = TestDb::new().await.expect("a test database");
    let a_server = MockServer::start().await;
    let b_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/projects/acme%2Fa/issues"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"message": "exploded"})))
        .mount(&a_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/acme/b/labels"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([{"id": 1, "name": "flakeradar"}])),
        )
        .mount(&b_server)
        .await;
    let url = format!("{}/acme/b/issues/7", b_server.uri());
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/acme/b/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "number": 7,
            "state": "open",
            "html_url": url,
            "labels": [{"id": 1, "name": "flakeradar"}],
        })))
        .mount(&b_server)
        .await;
    let a = make_tracker()
        .name("GitLab")
        .kind("gitlab")
        .address(&a_server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    let b = make_tracker()
        .name("Forgejo")
        .kind("forgejo")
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
        EntityKind::Test,
        &[a_test, b_test],
        &settings,
        &loaded,
        &system_clock(),
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(report.linked, std::collections::BTreeSet::from([b_test]));
    assert_eq!(
        flakeradar_test_support::link_of(&db, EntityKind::Test, b_test)
            .await
            .url,
        Some(url)
    );
    assert_eq!(
        flakeradar_test_support::link_of(&db, EntityKind::Test, a_test)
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
    assert!(
        a_row
            .last_error
            .as_deref()
            .is_some_and(|text| text.contains("500")),
        "{:?}",
        a_row.last_error
    );
    assert!(a_row.last_success_at.is_none());
    assert!(b_row.last_success_at.is_some());
    assert!(b_row.last_error.is_none());
}

#[tokio::test]
async fn a_disabled_tracker_files_checks_and_notes_nothing_and_keeps_its_links() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let tracker = make_tracker()
        .address(&server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    let test = flaky_test_in(&db, "acme/a").await;
    let link_test = flaky_test_in(&db, "acme/b").await;
    flakeradar_test_support::stamp_link(
        &db,
        EntityKind::Test,
        link_test,
        flakeradar_test_support::stamp().number(12),
    )
    .await;
    let before = flakeradar_test_support::link_of(&db, EntityKind::Test, link_test).await;
    trackers::set_tracker_enabled(db.connection(), tracker.id, false, FIXTURE_INSTANT)
        .await
        .expect("disables")
        .expect("exists");
    let loaded = registry::load(db.connection(), &keys(), &Http::new().expect("http"))
        .await
        .expect("loads");
    let settings = settings();
    let clock = system_clock();
    let stop = CancellationToken::new();
    let report = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert!(report.linked.is_empty());
    let sync_report =
        sync_closed_issues_for_clients(db.connection(), &settings, &loaded, &clock, &stop).await;
    assert_eq!(sync_report.stopped, None);
    let note_report = flakeradar::trackers::note_fixed_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert!(note_report.linked.is_empty());
    assert!(server.received_requests().await.expect("record").is_empty());
    assert_eq!(
        flakeradar_test_support::link_of(&db, EntityKind::Test, test)
            .await
            .number,
        None
    );
    let after = flakeradar_test_support::link_of(&db, EntityKind::Test, link_test).await;
    assert_eq!(
        after, before,
        "a disabled Tracker leaves its link untouched"
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers the stop rule for filing and fixed notes with two Trackers"
)]
async fn two_stopping_trackers_keep_the_stop_and_file_and_note_nothing() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    let a = make_tracker()
        .name("A")
        .address(&server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    let b = make_tracker()
        .name("B")
        .is_default(false)
        .address(&server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    let a_file = flaky_test_in(&db, "acme/a").await;
    let b_file = flaky_test_in(&db, "acme/b").await;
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
    let disabled = make_tracker()
        .name("Disabled")
        .is_default(false)
        .address(&server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    trackers::set_tracker_enabled(db.connection(), disabled.id, false, FIXTURE_INSTANT)
        .await
        .expect("disables")
        .expect("exists");
    let loaded: Vec<LoadedTracker> =
        registry::load(db.connection(), &keys(), &Http::new().expect("http"))
            .await
            .expect("loads");
    assert_eq!(loaded.len(), 3);

    let stop = CancellationToken::new();
    let clock = system_clock();
    let filed = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[a_file, b_file],
        &settings(),
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert!(filed.linked.is_empty());
    assert_eq!(
        filed.stopped,
        Some(flakeradar::trackers::BatchStop::RateLimited)
    );

    let (a_note, b_note) = (a_file, b_file);
    for (test, tracker, destination, number) in [
        (a_note, a.id, "acme/a", "71"),
        (b_note, b.id, "acme/b", "72"),
    ] {
        issue_links::store_filed_link(
            db.connection(),
            IssueTarget {
                entity: EntityKind::Test,
                entity_id: test,
            },
            NewFiledLink {
                tracker_id: Some(tracker),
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
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE test_cases SET clean_streak = 3 WHERE id IN ({a_note}, {b_note})"
        ))
        .await
        .expect("the streaks write");
    let mut note_settings = settings();
    note_settings.fixed_streak = 3;
    let noted = flakeradar::trackers::note_fixed_for_clients(
        db.connection(),
        EntityKind::Test,
        &[a_note, b_note],
        &note_settings,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert!(noted.linked.is_empty());
    assert_eq!(
        noted.stopped,
        Some(flakeradar::trackers::BatchStop::RateLimited)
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
        issue_links::store_filed_link(
            db.connection(),
            IssueTarget {
                entity: EntityKind::Test,
                entity_id: test,
            },
            NewFiledLink {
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

#[tokio::test]
async fn post_delete_close_skips_a_missing_tracker_and_one_without_a_credential() {
    let db = TestDb::new().await.expect("a test database");
    let plain = make_tracker()
        .name("Plain")
        .is_default(false)
        .create(&db)
        .await;
    let filed = [
        flakeradar_db::FiledIssue {
            tracker_id: 999_999,
            destination: "acme/app".to_owned(),
            issue_id: "11".to_owned(),
        },
        flakeradar_db::FiledIssue {
            tracker_id: plain.id,
            destination: "acme/app".to_owned(),
            issue_id: "22".to_owned(),
        },
    ];
    let http = Http::new().expect("http");
    flakeradar::trackers::sync::close_filed_for_trackers(db.connection(), &keys(), &http, &filed)
        .await;
}

#[tokio::test]
async fn after_the_default_tracker_is_deleted_a_flaky_repo_files_nothing() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let tracker = make_tracker()
        .address(&server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    trackers::delete_tracker(db.connection(), tracker.id)
        .await
        .expect("the delete answers")
        .expect("the Tracker exists");
    let test = flaky_test_in(&db, "acme/app").await;
    let loaded = registry::load(db.connection(), &keys(), &Http::new().expect("http"))
        .await
        .expect("loads");
    assert!(loaded.is_empty(), "no Tracker is created implicitly");
    let report = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings(),
        &loaded,
        &system_clock(),
        &CancellationToken::new(),
    )
    .await;
    assert!(report.linked.is_empty());
    assert!(server.received_requests().await.expect("record").is_empty());
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) AS value FROM trackers".to_owned(),
        ))
        .await
        .expect("the count reads")
        .expect("a count row");
    let count: i64 = sea_orm::TryGetable::try_get(&row, "", "value").expect("a count");
    assert_eq!(count, 0, "the filing creates no Tracker");
}

#[tokio::test]
async fn an_unreadable_credential_tracker_files_checks_and_notes_nothing() {
    let db = TestDb::new().await.expect("a test database");
    let server = MockServer::start().await;
    let tracker = make_tracker()
        .address(&server.uri())
        .credential(TOKEN)
        .create(&db)
        .await;
    let test = flaky_test_in(&db, "acme/a").await;
    let link_test = flaky_test_in(&db, "acme/b").await;
    flakeradar_test_support::stamp_link(
        &db,
        EntityKind::Test,
        link_test,
        flakeradar_test_support::stamp().number(12),
    )
    .await;
    let before = flakeradar_test_support::link_of(&db, EntityKind::Test, link_test).await;
    let other = Settings::from_map(
        &[
            (
                "FLAKERADAR_ENCRYPTION_KEY".to_owned(),
                "MjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjI=".to_owned(),
            ),
            ("FLAKERADAR_ISSUE_MIN_SCORE".to_owned(), "0.3".to_owned()),
        ]
        .into_iter()
        .collect(),
    )
    .expect("the other settings");
    let loaded = registry::load(
        db.connection(),
        &other.totp_keys,
        &Http::new().expect("http"),
    )
    .await
    .expect("loads");
    assert_eq!(
        loaded
            .iter()
            .find(|item| item.tracker.id == tracker.id)
            .map(|item| item.state),
        Some(registry::TrackerState::UnreadableCredential)
    );
    let clock = system_clock();
    let stop = CancellationToken::new();
    let report = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &other,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert!(report.linked.is_empty());
    let sync_report =
        sync_closed_issues_for_clients(db.connection(), &other, &loaded, &clock, &stop).await;
    assert_eq!(sync_report.stopped, None);
    let note_report = flakeradar::trackers::note_fixed_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &other,
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert!(note_report.linked.is_empty());
    assert!(server.received_requests().await.expect("record").is_empty());
    assert_eq!(
        flakeradar_test_support::link_of(&db, EntityKind::Test, link_test).await,
        before,
        "its link stays live and untouched"
    );
}

#[tokio::test]
async fn one_trackers_sync_stop_leaves_another_trackers_links_checked() {
    let db = TestDb::new().await.expect("a test database");
    let a_server = MockServer::start().await;
    let b_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/a/issues/11"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "60"))
        .mount(&a_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/b/issues/22"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"state": "open"})))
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
    for (test, tracker, destination, number) in [
        (a_test, a.id, "acme/a", "11"),
        (b_test, b.id, "acme/b", "22"),
    ] {
        issue_links::store_filed_link(
            db.connection(),
            IssueTarget {
                entity: EntityKind::Test,
                entity_id: test,
            },
            NewFiledLink {
                tracker_id: Some(tracker),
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
    let loaded = registry::load(db.connection(), &keys(), &Http::new().expect("http"))
        .await
        .expect("loads");
    let report = sync_closed_issues_for_clients(
        db.connection(),
        &settings(),
        &loaded,
        &system_clock(),
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(
        report.stopped,
        Some(flakeradar::trackers::BatchStop::RateLimited)
    );
    assert!(
        flakeradar_test_support::link_of(&db, EntityKind::Test, b_test)
            .await
            .checked(),
        "the other Tracker still syncs"
    );
    assert!(
        !flakeradar_test_support::link_of(&db, EntityKind::Test, a_test)
            .await
            .checked(),
        "the rate-limited row stays unstamped"
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test stages a move and a new filing across two Trackers"
)]
async fn reassigning_a_repo_keeps_the_old_link_and_files_new_flakes_on_the_new_tracker() {
    let db = TestDb::new().await.expect("a test database");
    let a_server = MockServer::start().await;
    let b_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 7})))
        .up_to_n_times(1)
        .mount(&a_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 7,
            "state": "closed",
            "state_reason": "completed"
        })))
        .mount(&a_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 9})))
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
    let test = flaky_test_in(&db, "acme/app").await;
    let loaded = registry::load(db.connection(), &keys(), &Http::new().expect("http"))
        .await
        .expect("loads");
    let clock = system_clock();
    let stop = CancellationToken::new();
    let first = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings(),
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(first.linked.len(), 1);
    assert_eq!(
        flakeradar_test_support::link_of(&db, EntityKind::Test, test)
            .await
            .number,
        Some(7)
    );

    trackers::assign_repo(
        db.connection(),
        "acme/app",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(b.id),
            destination: None,
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the reassignment stores");
    sync_closed_issues_for_clients(db.connection(), &settings(), &loaded, &clock, &stop).await;
    assert_eq!(
        a_server.received_requests().await.expect("record").len(),
        2,
        "the old link is checked on the old Tracker only"
    );
    assert!(
        b_server
            .received_requests()
            .await
            .expect("record")
            .is_empty()
    );

    let second = flakeradar::trackers::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings(),
        &loaded,
        &clock,
        &stop,
    )
    .await;
    assert_eq!(second.linked.len(), 1);
    let link = flakeradar_test_support::link_of(&db, EntityKind::Test, test).await;
    assert_eq!(link.number, Some(9));
    assert!(
        link.url
            .as_deref()
            .is_some_and(|url| url.starts_with(&b_server.uri())),
        "the new link lives on the new Tracker: {:?}",
        link.url
    );
    assert!(a.id > 0);
}
