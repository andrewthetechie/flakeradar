//! The constraints, defaults and timestamps the schema enforces.
//!
//! The rows go through the generated entities rather than through raw inserts, so
//! a case proves the database contract and not the ORM's convenience.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the fixture or the lookup it just wrote fails"
)]

use flakeradar_db::entities::{issue_links, reports, repos, test_cases, trackers};
use flakeradar_test_support::{
    FIXTURE_INSTANT, TestDb, make_job, make_job_execution, make_pipeline, make_project,
    make_test_case, make_tracker,
};
use sea_orm::{
    ActiveModelTrait, EntityTrait, IntoActiveModel, Set, entity::prelude::DateTimeWithTimeZone,
};

/// Asserts the insert failed on the named constraint.
fn expect_violation<T: std::fmt::Debug, E: std::fmt::Display>(
    result: Result<T, E>,
    constraint: &str,
) {
    let error = result.expect_err("the constraint rejects the row");
    let message = error.to_string();
    assert!(message.contains(constraint), "{message}");
}

#[tokio::test]
async fn project_name_is_unique_within_its_repo() {
    let db = TestDb::new().await.expect("a migrated test database");
    make_project().create(&db).await;
    make_project().repo("other/app").create(&db).await;
    expect_violation(
        make_project().build(db.connection()).await,
        "uq_projects_repo_name",
    );
}

#[tokio::test]
async fn a_test_fingerprint_is_unique_per_project() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project().create(&db).await;
    make_test_case(&project)
        .fingerprint(&"f".repeat(40))
        .create(&db)
        .await;
    expect_violation(
        make_test_case(&project)
            .name("different name")
            .fingerprint(&"f".repeat(40))
            .build(db.connection())
            .await,
        "uq_test_cases_project_fingerprint",
    );
}

#[tokio::test]
async fn a_new_report_is_pending_and_stamped_in_utc() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project().create(&db).await;
    let created_at: DateTimeWithTimeZone = FIXTURE_INSTANT.fixed_offset();
    let stored = reports::ActiveModel {
        repo_id: Set(project.repo_id),
        project_id: Set(Some(project.id)),
        commit_sha: Set("sha1".to_owned()),
        branch: Set("main".to_owned()),
        body: Set(b"<testsuites/>".to_vec()),
        created_at: Set(created_at),
        ..Default::default()
    }
    .insert(db.connection())
    .await
    .expect("the Report is stored");

    assert_eq!(stored.status, "pending");
    assert_eq!(stored.kind, "junit");
    assert_eq!(stored.created_at.offset().local_minus_utc(), 0);
}

#[tokio::test]
async fn a_junit_report_requires_a_project() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project().create(&db).await;
    expect_violation(
        reports::ActiveModel {
            repo_id: Set(project.repo_id),
            project_id: Set(None),
            commit_sha: Set("sha1".to_owned()),
            branch: Set("main".to_owned()),
            body: Set(b"<testsuites/>".to_vec()),
            created_at: Set(FIXTURE_INSTANT.fixed_offset()),
            ..Default::default()
        }
        .insert(db.connection())
        .await,
        "ck_reports_junit_has_project",
    );
}

#[tokio::test]
async fn a_pipeline_report_needs_no_project() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project().create(&db).await;
    let stored = reports::ActiveModel {
        kind: Set("pipeline".to_owned()),
        repo_id: Set(project.repo_id),
        project_id: Set(None),
        commit_sha: Set("sha1".to_owned()),
        branch: Set("main".to_owned()),
        body: Set(b"{}".to_vec()),
        created_at: Set(FIXTURE_INSTANT.fixed_offset()),
        ..Default::default()
    }
    .insert(db.connection())
    .await
    .expect("a Pipeline Report stores without a Project");
    assert_eq!(stored.kind, "pipeline");
}

#[tokio::test]
async fn a_job_name_is_unique_within_its_pipeline() {
    let db = TestDb::new().await.expect("a migrated test database");
    let pipeline = make_pipeline().create(&db).await;
    make_job(&pipeline).create(&db).await;
    expect_violation(
        make_job(&pipeline).build(db.connection()).await,
        "uq_jobs_pipeline_name",
    );
}

#[tokio::test]
async fn a_job_execution_is_unique_per_ci_job_id() {
    let db = TestDb::new().await.expect("a migrated test database");
    let pipeline = make_pipeline().create(&db).await;
    let job = make_job(&pipeline).create(&db).await;
    make_job_execution(&job).ci_job_id("42").create(&db).await;
    expect_violation(
        make_job_execution(&job)
            .ci_job_id("42")
            .build(db.connection())
            .await,
        "uq_job_executions_job_ci_job_id",
    );
}

#[tokio::test]
async fn a_test_case_stores_its_generated_row() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project().create(&db).await;
    let stored = make_test_case(&project)
        .name("test_something")
        .create(&db)
        .await;
    let found = test_cases::Entity::find_by_id(stored.id)
        .one(db.connection())
        .await
        .expect("the Test is readable")
        .expect("the Test exists");
    assert_eq!(found.fingerprint, stored.fingerprint);
    assert_eq!(found.name, "test_something");
}

/// An open Issue link row with one target body assigned by the test.
fn issue_link(
    test_case_id: Option<i32>,
    job_id: Option<i32>,
    tracker_id: i32,
    issue_id: &str,
) -> issue_links::ActiveModel {
    issue_links::ActiveModel {
        test_case_id: Set(test_case_id),
        job_id: Set(job_id),
        tracker_id: Set(tracker_id),
        destination: Set("acme/app".to_owned()),
        issue_id: Set(issue_id.to_owned()),
        key: Set(issue_id.to_owned()),
        url: Set(format!("https://github.com/acme/app/issues/{issue_id}")),
        state: Set("open".to_owned()),
        closed_at: Set(None),
        filed: Set(false),
        checked_at: Set(None),
        fixed_noted_at: Set(None),
        ..Default::default()
    }
}

#[tokio::test]
async fn an_issue_link_closed_at_is_set_exactly_while_closed() {
    let db = TestDb::new().await.expect("a migrated test database");
    let tracker = make_tracker().create(&db).await;
    let project = make_project().create(&db).await;
    let test = make_test_case(&project).create(&db).await;

    let mut closed_without_time = issue_link(Some(test.id), None, tracker.id, "1");
    closed_without_time.state = Set("closed".to_owned());
    expect_violation(
        closed_without_time.insert(db.connection()).await,
        "ck_issue_links_closed_at",
    );

    let mut open_with_time = issue_link(Some(test.id), None, tracker.id, "2");
    open_with_time.closed_at = Set(Some(FIXTURE_INSTANT.fixed_offset()));
    expect_violation(
        open_with_time.insert(db.connection()).await,
        "ck_issue_links_closed_at",
    );

    let mut closed_with_time = issue_link(Some(test.id), None, tracker.id, "3");
    closed_with_time.state = Set("closed".to_owned());
    closed_with_time.closed_at = Set(Some(FIXTURE_INSTANT.fixed_offset()));
    closed_with_time
        .insert(db.connection())
        .await
        .expect("a closed link stores its closed_at");
}

#[tokio::test]
async fn an_issue_link_has_exactly_one_target() {
    let db = TestDb::new().await.expect("a migrated test database");
    let tracker = make_tracker().create(&db).await;
    let project = make_project().create(&db).await;
    let test = make_test_case(&project).create(&db).await;
    let pipeline = make_pipeline().create(&db).await;
    let job = make_job(&pipeline).create(&db).await;

    expect_violation(
        issue_link(None, None, tracker.id, "1")
            .insert(db.connection())
            .await,
        "ck_issue_links_target",
    );
    expect_violation(
        issue_link(Some(test.id), Some(job.id), tracker.id, "2")
            .insert(db.connection())
            .await,
        "ck_issue_links_target",
    );
}

#[tokio::test]
async fn an_issue_link_is_unique_per_test_and_per_job() {
    let db = TestDb::new().await.expect("a migrated test database");
    let tracker = make_tracker().create(&db).await;
    let project = make_project().create(&db).await;
    let test = make_test_case(&project).create(&db).await;
    let pipeline = make_pipeline().create(&db).await;
    let job = make_job(&pipeline).create(&db).await;

    issue_link(Some(test.id), None, tracker.id, "1")
        .insert(db.connection())
        .await
        .expect("the first Test link stores");
    expect_violation(
        issue_link(Some(test.id), None, tracker.id, "2")
            .insert(db.connection())
            .await,
        "uq_issue_links_test_case",
    );

    issue_link(None, Some(job.id), tracker.id, "1")
        .insert(db.connection())
        .await
        .expect("the first Job link stores");
    expect_violation(
        issue_link(None, Some(job.id), tracker.id, "2")
            .insert(db.connection())
            .await,
        "uq_issue_links_job",
    );
}

#[tokio::test]
async fn only_one_tracker_is_the_default() {
    let db = TestDb::new().await.expect("a migrated test database");
    make_tracker().name("One").create(&db).await;
    expect_violation(
        make_tracker().name("Two").build(db.connection()).await,
        "uq_trackers_default",
    );
}

#[tokio::test]
async fn a_repo_cannot_use_the_default_and_a_named_tracker() {
    let db = TestDb::new().await.expect("a migrated test database");
    let tracker = make_tracker().create(&db).await;
    let project = make_project().create(&db).await;
    let repo = repos::Entity::find_by_id(project.repo_id)
        .one(db.connection())
        .await
        .expect("the Repo reads")
        .expect("the Repo exists");
    let mut update = repo.into_active_model();
    update.use_default_tracker = Set(true);
    update.tracker_id = Set(Some(tracker.id));
    expect_violation(
        update.update(db.connection()).await,
        "ck_repos_tracker_choice",
    );
}

#[tokio::test]
async fn tracker_credential_columns_are_all_or_none() {
    let db = TestDb::new().await.expect("a migrated test database");
    let row = trackers::ActiveModel {
        name: Set("Partial".to_owned()),
        kind: Set("github".to_owned()),
        address: Set("https://github.com".to_owned()),
        credential_key_id: Set(Some("key".to_owned())),
        credential_nonce: Set(Some(vec![1_u8])),
        credential_ciphertext: Set(None),
        issue_label: Set("flakeradar".to_owned()),
        declined_label: Set("wontfix".to_owned()),
        enabled: Set(true),
        is_default: Set(false),
        created_at: Set(FIXTURE_INSTANT.fixed_offset()),
        updated_at: Set(FIXTURE_INSTANT.fixed_offset()),
        ..Default::default()
    };
    expect_violation(row.insert(db.connection()).await, "ck_trackers_credential");
}
