//! Tracker rows, credentials, Repo assignments and cascade counts.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or the statement it checks fails"
)]

use flakeradar_core::tracker::TrackerKind;
use flakeradar_db::entities::repos;
use flakeradar_db::trackers::{
    self, NewTracker, RepoAssignmentChoice, SealedCredential, TrackerError, TrackerPatch,
};
use flakeradar_test_support::{FIXTURE_INSTANT, TestDb, make_project, make_test_case};
use sea_orm::{
    ConnectionTrait as _, DbBackend, EntityTrait as _, Statement, TransactionTrait as _, Value,
};

fn sealed() -> SealedCredential {
    SealedCredential {
        key_id: "0123456789abcdef".to_owned(),
        nonce: vec![1; 12],
        ciphertext: vec![2; 24],
    }
}

fn github(name: &str, is_default: bool, credential: Option<SealedCredential>) -> NewTracker {
    NewTracker {
        name: name.to_owned(),
        kind: TrackerKind::GitHub,
        address: "https://github.com".to_owned(),
        issue_label: "flakeradar".to_owned(),
        declined_label: "wontfix".to_owned(),
        default_destination: None,
        enabled: true,
        is_default,
        credential,
    }
}

async fn insert(db: &TestDb, tracker: &NewTracker) -> i32 {
    let id = trackers::reserve_tracker_id(db.connection())
        .await
        .expect("an id is reserved");
    trackers::insert_tracker(db.connection(), id, tracker, FIXTURE_INSTANT)
        .await
        .expect("the Tracker inserts")
        .id
}

#[tokio::test]
async fn a_credential_round_trips_and_debug_hides_its_bytes() {
    let db = TestDb::new().await.expect("a test database");
    let credential = sealed();
    let debug = format!("{credential:?}");
    assert!(!debug.contains("0123456789abcdef"), "{debug}");
    assert!(!debug.contains("[1, 1, 1"), "{debug}");
    assert!(!debug.contains("[2, 2, 2"), "{debug}");
    let id = insert(&db, &github("GitHub", true, Some(credential.clone()))).await;
    assert_eq!(
        trackers::tracker_credential(db.connection(), id)
            .await
            .expect("the credential reads"),
        Some(credential)
    );
}

#[tokio::test]
async fn changing_the_address_path_or_kind_clears_the_credential() {
    let db = TestDb::new().await.expect("a test database");
    let id = insert(&db, &github("GitHub", true, Some(sealed()))).await;
    let path_patch = TrackerPatch {
        address: Some("https://example.test/github".to_owned()),
        ..TrackerPatch::default()
    };
    let updated = trackers::update_tracker(db.connection(), id, &path_patch, FIXTURE_INSTANT)
        .await
        .expect("the update answers")
        .expect("the Tracker exists");
    assert_eq!(updated.row.address, "https://example.test/github");
    assert!(updated.credential_cleared);
    assert!(
        trackers::tracker_credential(db.connection(), id)
            .await
            .expect("the columns read")
            .is_none(),
        "a path change clears the credential"
    );

    let id = insert(&db, &github("Second", false, Some(sealed()))).await;
    let kind_patch = TrackerPatch {
        kind: Some(TrackerKind::GitLab),
        ..TrackerPatch::default()
    };
    let updated = trackers::update_tracker(db.connection(), id, &kind_patch, FIXTURE_INSTANT)
        .await
        .expect("the update answers")
        .expect("the Tracker exists");
    assert_eq!(updated.row.kind, TrackerKind::GitLab);
    assert!(updated.credential_cleared);
    assert!(
        trackers::tracker_credential(db.connection(), id)
            .await
            .expect("the columns read")
            .is_none()
    );
}

#[tokio::test]
async fn rewriting_only_a_trailing_slash_keeps_the_credential() {
    let db = TestDb::new().await.expect("a test database");
    let id = insert(&db, &github("GitHub", true, Some(sealed()))).await;
    let patch = TrackerPatch {
        address: Some("https://github.com/".to_owned()),
        ..TrackerPatch::default()
    };
    let updated = trackers::update_tracker(db.connection(), id, &patch, FIXTURE_INSTANT)
        .await
        .expect("the update answers")
        .expect("the Tracker exists");
    assert!(!updated.credential_cleared);
    assert!(
        trackers::tracker_credential(db.connection(), id)
            .await
            .expect("the columns read")
            .is_some()
    );
}

#[tokio::test]
async fn replacing_a_credential_keeps_the_row_and_sets_the_new_columns() {
    let db = TestDb::new().await.expect("a test database");
    let id = insert(&db, &github("GitHub", true, None)).await;
    let replacement = sealed();
    assert!(
        trackers::replace_tracker_credential(db.connection(), id, &replacement, FIXTURE_INSTANT)
            .await
            .expect("the replace answers")
    );
    assert_eq!(
        trackers::tracker_credential(db.connection(), id)
            .await
            .expect("the credential reads"),
        Some(replacement)
    );
    assert!(
        !trackers::replace_tracker_credential(db.connection(), 999_999, &sealed(), FIXTURE_INSTANT)
            .await
            .expect("the replace answers")
    );
}

#[tokio::test]
async fn a_second_default_clears_the_previous_and_a_duplicate_name_is_refused() {
    let db = TestDb::new().await.expect("a test database");
    let first = insert(&db, &github("GitHub", true, None)).await;
    let second = insert(&db, &github("Other", true, None)).await;
    let all = trackers::list_trackers(db.connection())
        .await
        .expect("trackers read");
    assert_eq!(all.len(), 2);
    assert!(
        !all.iter()
            .find(|t| t.id == first)
            .expect("first")
            .is_default
    );
    assert!(
        all.iter()
            .find(|t| t.id == second)
            .expect("second")
            .is_default
    );

    let patch = TrackerPatch {
        is_default: Some(true),
        ..TrackerPatch::default()
    };
    trackers::update_tracker(db.connection(), first, &patch, FIXTURE_INSTANT)
        .await
        .expect("the update answers")
        .expect("the Tracker exists");
    let all = trackers::list_trackers(db.connection())
        .await
        .expect("trackers read");
    assert!(
        all.iter()
            .find(|t| t.id == first)
            .expect("first")
            .is_default
    );
    assert!(
        !all.iter()
            .find(|t| t.id == second)
            .expect("second")
            .is_default
    );

    let error = insert_result(&db, &github("GitHub", false, None)).await;
    assert!(matches!(error, TrackerError::DuplicateName(_)), "{error}");
}

async fn insert_result(db: &TestDb, tracker: &NewTracker) -> TrackerError {
    let id = trackers::reserve_tracker_id(db.connection())
        .await
        .expect("an id is reserved");
    trackers::insert_tracker(db.connection(), id, tracker, FIXTURE_INSTANT)
        .await
        .expect_err("the duplicate name is refused")
}

#[tokio::test]
async fn counts_and_delete_cascade_links_closes_and_repo_assignment() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = insert(&db, &github("GitHub", true, None)).await;
    let project = make_project()
        .repo("acme/app")
        .project("default")
        .create(&db)
        .await;
    let test = make_test_case(&project).create(&db).await;
    let closed_test = make_test_case(&project).name("closed").create(&db).await;
    trackers::assign_repo(
        db.connection(),
        "acme/app",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(tracker),
            destination: Some("acme/triage".to_owned()),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the Repo assignment stores");

    for (test_id, issue_id, state, closed_at) in [
        (test.id, "1", "open", None),
        (closed_test.id, "2", "closed", Some(FIXTURE_INSTANT)),
    ] {
        db.connection()
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO issue_links (test_case_id, tracker_id, destination, issue_id, \
                 key, url, state, closed_at) VALUES ($1, $2, 'acme/triage', $3, $3, \
                 'https://github.com/acme/triage/issues/1', $4, $5)",
                [
                    Value::from(test_id),
                    Value::from(tracker),
                    Value::from(issue_id),
                    Value::from(state),
                    closed_at.map_or_else(
                        || Value::from(None::<chrono::DateTime<chrono::Utc>>),
                        Value::from,
                    ),
                ],
            ))
            .await
            .expect("the link inserts");
    }
    let counts = trackers::tracker_counts(db.connection(), tracker)
        .await
        .expect("the counts read")
        .expect("the Tracker exists");
    assert_eq!(counts.live_links, 1);
    assert_eq!(counts.assigned_repos, 1);
    let listed = trackers::list_trackers_with_counts(db.connection())
        .await
        .expect("the list reads");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].1, counts);

    let deleted = trackers::delete_tracker(db.connection(), tracker)
        .await
        .expect("the delete answers")
        .expect("the Tracker existed");
    assert_eq!(deleted.id, tracker);
    assert!(
        trackers::delete_tracker(db.connection(), tracker)
            .await
            .expect("the delete answers")
            .is_none()
    );
    let repo = repos::Entity::find()
        .one(db.connection())
        .await
        .expect("the Repo reads")
        .expect("the Repo exists");
    assert_eq!(repo.tracker_id, None);
    assert!(
        !repo.use_default_tracker,
        "a deleted named Tracker leaves none"
    );
    let link_count: i64 = db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT count(*) AS count FROM issue_links".to_owned(),
        ))
        .await
        .expect("the count reads")
        .expect("count answers")
        .try_get("", "count")
        .expect("a count");
    assert_eq!(link_count, 0);
}

#[tokio::test]
async fn repo_assignments_list_every_repo_in_name_order_and_assign_stores_a_choice() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = insert(&db, &github("GitHub", false, None)).await;
    for repo in ["acme/two", "acme/one"] {
        make_project()
            .repo(repo)
            .project("default")
            .create(&db)
            .await;
    }
    let assigned = trackers::assign_repo(
        db.connection(),
        "acme/one",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(tracker),
            destination: Some("acme/triage".to_owned()),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the assignment stores");
    assert_eq!(assigned.repo, "acme/one");
    assert_eq!(assigned.tracker.as_ref().map(|t| t.id), Some(tracker));
    assert_eq!(assigned.destination.as_deref(), Some("acme/triage"));
    assert!(!assigned.uses_default);

    let all = trackers::repo_assignments_all(db.connection())
        .await
        .expect("the assignments read");
    assert_eq!(
        all.iter().map(|a| a.repo.as_str()).collect::<Vec<_>>(),
        vec!["acme/one", "acme/two"]
    );
    assert!(all[0].forge.is_none(), "a newly created Repo sets no Forge");

    let missing = trackers::assign_repo(
        db.connection(),
        "acme/missing",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: None,
            destination: None,
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("an unknown Repo is refused");
    assert!(matches!(missing, TrackerError::NotFound(_)));
    let missing_tracker = trackers::assign_repo(
        db.connection(),
        "acme/two",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(999_999),
            destination: None,
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("an unknown Tracker is refused");
    assert!(matches!(missing_tracker, TrackerError::NotFound(_)));
}

#[tokio::test]
async fn web_base_maps_public_github_and_strips_api_v3() {
    let db = TestDb::new().await.expect("a test database");
    let public = insert(&db, &github("GitHub", true, None)).await;
    assert_eq!(
        trackers::tracker_row(db.connection(), public)
            .await
            .expect("the Tracker reads")
            .expect("the Tracker exists")
            .web_base(),
        "https://github.com"
    );
    let mut api = github("Self", false, None);
    api.address = "https://git.example/api/v3".to_owned();
    let id = insert(&db, &api).await;
    assert_eq!(
        trackers::tracker_row(db.connection(), id)
            .await
            .expect("the Tracker reads")
            .expect("the Tracker exists")
            .web_base(),
        "https://git.example"
    );
    let mut stub = github("Stub", false, None);
    stub.address = "http://127.0.0.1:8080/".to_owned();
    let id = insert(&db, &stub).await;
    assert_eq!(
        trackers::tracker_row(db.connection(), id)
            .await
            .expect("the Tracker reads")
            .expect("the Tracker exists")
            .web_base(),
        "http://127.0.0.1:8080"
    );
}

#[tokio::test]
async fn a_success_clears_the_error_and_its_time() {
    let db = TestDb::new().await.expect("a test database");
    let id = insert(&db, &github("GitHub", true, None)).await;
    trackers::mark_tracker_error(db.connection(), id, FIXTURE_INSTANT, "boom")
        .await
        .expect("the error stores");
    let failed = trackers::tracker_row(db.connection(), id)
        .await
        .expect("reads")
        .expect("exists");
    assert_eq!(failed.last_error.as_deref(), Some("boom"));
    assert!(failed.last_error_at.is_some());
    trackers::mark_tracker_success(db.connection(), id, FIXTURE_INSTANT)
        .await
        .expect("the success stores");
    let row = trackers::tracker_row(db.connection(), id)
        .await
        .expect("reads")
        .expect("exists");
    assert_eq!(row.last_error, None);
    assert_eq!(row.last_error_at, None);
    assert!(row.last_success_at.is_some());
}

#[tokio::test]
async fn concurrent_updates_keep_the_locked_row_state() {
    let db = TestDb::new().await.expect("a test database");
    let id = insert(&db, &github("GitHub", false, None)).await;
    let default_patch = TrackerPatch {
        is_default: Some(true),
        ..TrackerPatch::default()
    };
    let updated = trackers::update_tracker(db.connection(), id, &default_patch, FIXTURE_INSTANT)
        .await
        .expect("the update answers")
        .expect("the Tracker exists");
    assert!(updated.row.is_default);
    // That helper ran outside `first`; now hold the row lock in a real transaction.
    let locked = db.connection().begin().await.expect("locked transaction");
    trackers::update_tracker(&locked, id, &default_patch, FIXTURE_INSTANT)
        .await
        .expect("the locked update answers")
        .expect("the Tracker exists");
    let connection = db.connection().clone();
    let second = tokio::spawn(async move {
        let tx = connection.begin().await.expect("second transaction");
        let result = trackers::update_tracker(
            &tx,
            id,
            &TrackerPatch {
                name: Some("Renamed".to_owned()),
                ..TrackerPatch::default()
            },
            FIXTURE_INSTANT,
        )
        .await;
        result.expect("the second update answers").expect("exists");
        tx.commit().await.expect("second commit");
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    locked.commit().await.expect("first commit");
    second.await.expect("the second task joins");
    let row = trackers::tracker_row(db.connection(), id)
        .await
        .expect("reads")
        .expect("exists");
    assert!(
        row.is_default,
        "the second update kept the first one's default"
    );
    assert_eq!(row.name, "Renamed");
}

#[tokio::test]
async fn two_simultaneous_defaults_answer_a_duplicate_name_error() {
    let db = TestDb::new().await.expect("a test database");
    let first_id = trackers::reserve_tracker_id(db.connection())
        .await
        .expect("an id");
    let second_id = trackers::reserve_tracker_id(db.connection())
        .await
        .expect("an id");
    let first_new = github("First", true, None);
    let second_new = github("Second", true, None);
    let first = db.connection().begin().await.expect("first transaction");
    trackers::insert_tracker(&first, first_id, &first_new, FIXTURE_INSTANT)
        .await
        .expect("the first default inserts");
    let connection = db.connection().clone();
    let second = tokio::spawn(async move {
        let tx = connection.begin().await.expect("second transaction");
        trackers::insert_tracker(&tx, second_id, &second_new, FIXTURE_INSTANT).await
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    first.commit().await.expect("first commit");
    let result = second.await.expect("the second task joins");
    let error = result.expect_err("only one default is allowed");
    assert!(matches!(error, TrackerError::DuplicateName(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("became the default at the same time"),
        "{error}"
    );
}
