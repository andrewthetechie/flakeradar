//! The row builders, against a real database.
//!
//! Every builder's defaults are the documented ones, so a test builds the rows it
//! needs without restating them. Each test here states the defaults it relies on
//! and proves that a setter stores its value.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the fixture it just built cannot be read back"
)]

use std::fmt::Write as _;

use chrono::{TimeZone as _, Utc};
use flakeradar_core::model::EntityKind;
use flakeradar_test_support::{
    FIXTURE_INSTANT, TestDb, link_of, make_execution, make_job, make_job_execution, make_job_score,
    make_pipeline, make_project, make_report, make_run, make_test_case, make_test_score,
    make_tracker, stamp, stamp_link,
};
use sea_orm::{DatabaseConnection, EntityTrait};
use sha1::{Digest as _, Sha1};

/// The lowercase hexadecimal form of `bytes`.
fn hex(bytes: &[u8]) -> String {
    let mut out = String::new();
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The Test row with `id`, read back from the database.
async fn stored_test_case(
    db: &DatabaseConnection,
    id: i32,
) -> flakeradar_db::entities::test_cases::Model {
    flakeradar_db::entities::test_cases::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("the Test is readable")
        .expect("the Test exists")
}

#[tokio::test]
async fn a_project_and_its_repo_have_the_documented_defaults() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .build(db.connection())
        .await
        .expect("a Project");
    assert_eq!(project.name, "default");
    assert_eq!(project.root, "");
    let repo = flakeradar_db::entities::repos::Entity::find_by_id(project.repo_id)
        .one(db.connection())
        .await
        .expect("the Repo is readable")
        .expect("the Repo exists");
    assert_eq!(repo.name, "acme/app");
}

#[tokio::test]
async fn a_project_builder_stores_the_repo_project_and_root_it_was_given() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .repo("other/app")
        .project("backend")
        .root("backend")
        .build(db.connection())
        .await
        .expect("a Project");
    assert_eq!(project.name, "backend");
    assert_eq!(project.root, "backend");
    let repo = flakeradar_db::entities::repos::Entity::find_by_id(project.repo_id)
        .one(db.connection())
        .await
        .expect("the Repo is readable")
        .expect("the Repo exists");
    assert_eq!(repo.name, "other/app");
}

#[tokio::test]
async fn a_project_builder_sets_each_forge_of_its_repo_on_its_own() {
    let db = TestDb::new().await.expect("a migrated test database");
    let linked = make_project()
        .repo("acme/linked")
        .forge("github", "https://github.com")
        .build(db.connection())
        .await
        .expect("a Project");
    let uploaded = make_project()
        .repo("acme/uploaded")
        .upload_forge("gitlab", "https://gitlab.example")
        .build(db.connection())
        .await
        .expect("a Project");
    for (project, forge, upload_forge) in [
        (linked, Some("github"), None),
        (uploaded, None, Some("gitlab")),
    ] {
        let repo = flakeradar_db::entities::repos::Entity::find_by_id(project.repo_id)
            .one(db.connection())
            .await
            .expect("the Repo is readable")
            .expect("the Repo exists");
        assert_eq!(repo.forge_kind.as_deref(), forge, "{}", repo.name);
        assert_eq!(
            repo.upload_forge_kind.as_deref(),
            upload_forge,
            "{}",
            repo.name
        );
    }
}

#[tokio::test]
async fn a_test_has_the_documented_defaults_and_a_fingerprint_from_its_identity() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .build(db.connection())
        .await
        .expect("a Project");
    let test_case = make_test_case(&project)
        .build(db.connection())
        .await
        .expect("a Test");
    assert_eq!(test_case.name, "t1");
    assert_eq!(test_case.classname, "tests.test_mod");
    assert_eq!(test_case.suite, "unit");
    let expected = hex(&Sha1::digest(b"unit::tests.test_mod::t1"));
    assert_eq!(test_case.fingerprint, expected);
    assert_eq!(test_case.flakiness_score, 0.0);
    assert_eq!(test_case.confirmed_flake_count, 0);
    assert_eq!(test_case.clean_streak, 0);
    assert_eq!(test_case.fail_streak, 0);
    assert_eq!(test_case.last_status, "passed");
    assert!(!test_case.quarantined);
    assert_eq!(
        link_of(&db, EntityKind::Test, test_case.id).await.number,
        None
    );
}

#[tokio::test]
async fn a_test_builder_stores_its_name_classname_suite_and_issue_number() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .build(db.connection())
        .await
        .expect("a Project");
    let built = make_test_case(&project)
        .name("test_login")
        .classname("tests.test_login")
        .suite("e2e")
        .github_issue_number(123)
        .build(db.connection())
        .await
        .expect("a Test");
    let test_case = stored_test_case(db.connection(), built.id).await;
    assert_eq!(test_case.name, "test_login");
    assert_eq!(test_case.classname, "tests.test_login");
    assert_eq!(test_case.suite, "e2e");
    assert_eq!(
        link_of(&db, EntityKind::Test, built.id).await.number,
        Some(123)
    );
    let expected = hex(&Sha1::digest(b"e2e::tests.test_login::test_login"));
    assert_eq!(test_case.fingerprint, expected);
}

#[tokio::test]
async fn a_test_builder_keeps_a_fingerprint_it_was_given() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .build(db.connection())
        .await
        .expect("a Project");
    let test_case = make_test_case(&project)
        .fingerprint("0123456789abcdef0123456789abcdef01234567")
        .build(db.connection())
        .await
        .expect("a Test");
    assert_eq!(
        test_case.fingerprint,
        "0123456789abcdef0123456789abcdef01234567"
    );
}

#[tokio::test]
async fn a_quarantine_field_alone_marks_the_test_quarantined() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .build(db.connection())
        .await
        .expect("a Project");
    // Any one of the three quarantine columns implies the quarantine, so a
    // fixture can set a reason or an expiry without repeating the flag.
    let reasoned = make_test_case(&project)
        .name("reasoned")
        .quarantine_reason("flaky on main")
        .build(db.connection())
        .await
        .expect("a Test");
    assert!(reasoned.quarantined);
    assert_eq!(reasoned.quarantine_reason.as_deref(), Some("flaky on main"));
    assert_eq!(reasoned.quarantined_at, None);

    let expiring = make_test_case(&project)
        .name("expiring")
        .quarantine_expires_at(
            Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
                .single()
                .expect("a fixed time")
                .fixed_offset(),
        )
        .build(db.connection())
        .await
        .expect("a Test");
    assert!(expiring.quarantined);
    assert!(expiring.quarantine_expires_at.is_some());
}

#[tokio::test]
async fn a_run_has_the_documented_defaults_and_stores_what_it_is_given() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .build(db.connection())
        .await
        .expect("a Project");
    let run = make_run(&project)
        .build(db.connection())
        .await
        .expect("a Run");
    assert_eq!(run.commit_sha, "sha1");
    assert_eq!(run.branch, "main");
    assert_eq!(run.ci_run_id, "");
    assert_eq!(run.ci_job_id, None);
    assert_eq!(run.ci_run_attempt, None);
    assert_eq!(run.pipeline, None);
    assert!(!run.infra_suspect);

    let created_at = Utc
        .with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
        .single()
        .expect("a fixed time")
        .fixed_offset();
    let built = make_run(&project)
        .commit_sha("sha2")
        .branch("feature/x")
        .ci_run_id("9001")
        .ci_job_id("42")
        .ci_run_attempt(2)
        .pipeline(".github/workflows/ci.yml")
        .infra_suspect(true)
        .created_at(created_at)
        .build(db.connection())
        .await
        .expect("a Run");
    assert_eq!(built.commit_sha, "sha2");
    assert_eq!(built.branch, "feature/x");
    assert_eq!(built.ci_run_id, "9001");
    assert_eq!(built.ci_job_id.as_deref(), Some("42"));
    assert_eq!(built.ci_run_attempt, Some(2));
    assert_eq!(built.pipeline.as_deref(), Some(".github/workflows/ci.yml"));
    assert!(built.infra_suspect);
    assert_eq!(built.created_at, created_at);
}

#[tokio::test]
async fn an_execution_has_the_documented_defaults_and_stores_what_it_is_given() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .build(db.connection())
        .await
        .expect("a Project");
    let test_case = make_test_case(&project)
        .build(db.connection())
        .await
        .expect("a Test");
    let run = make_run(&project)
        .build(db.connection())
        .await
        .expect("a Run");

    let execution = make_execution(&test_case, &run)
        .build(db.connection())
        .await
        .expect("an Execution");
    assert_eq!(execution.status, "passed");
    assert_eq!(execution.message, "");
    assert_eq!(execution.details, "");
    assert_eq!(execution.attempt, 0);
    assert_eq!(execution.duration, 0.0);
    assert_eq!(execution.failure_category, None);

    let created_at = Utc
        .with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
        .single()
        .expect("a fixed time")
        .fixed_offset();
    let built = make_execution(&test_case, &run)
        .status("failed")
        .message("assert 1 == 2")
        .details("trace")
        .attempt(1)
        .failure_category("assertion")
        .created_at(created_at)
        .build(db.connection())
        .await
        .expect("an Execution");
    assert_eq!(built.status, "failed");
    assert_eq!(built.message, "assert 1 == 2");
    assert_eq!(built.details, "trace");
    assert_eq!(built.attempt, 1);
    assert_eq!(built.failure_category.as_deref(), Some("assertion"));
    assert_eq!(built.created_at, created_at);
}

#[tokio::test]
async fn a_pipeline_and_its_job_have_the_documented_defaults() {
    let db = TestDb::new().await.expect("a migrated test database");
    let pipeline = make_pipeline()
        .build(db.connection())
        .await
        .expect("a Pipeline");
    assert_eq!(pipeline.name, ".github/workflows/ci.yml");
    assert_eq!(pipeline.provider, "github");

    let job = make_job(&pipeline)
        .build(db.connection())
        .await
        .expect("a Job");
    assert_eq!(job.name, "test");
    assert!(!job.summary);
    assert_eq!(job.flakiness_score, 0.0);
    assert_eq!(job.last_status, "passed");
    assert_eq!(link_of(&db, EntityKind::Job, job.id).await.number, None);

    let other = make_pipeline()
        .repo("other/app")
        .provider("gitlab")
        .name(".gitlab-ci.yml")
        .build(db.connection())
        .await
        .expect("a Pipeline");
    assert_eq!(other.provider, "gitlab");
    assert_eq!(other.name, ".gitlab-ci.yml");

    let named = make_job(&pipeline)
        .name("e2e")
        .summary(true)
        .github_issue_number(456)
        .github_issue_fixed_noted_at(
            Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
                .single()
                .expect("a fixed time")
                .fixed_offset(),
        )
        .build(db.connection())
        .await
        .expect("a Job");
    assert_eq!(named.name, "e2e");
    assert!(named.summary);
    let link = link_of(&db, EntityKind::Job, named.id).await;
    assert_eq!(link.number, Some(456));
    assert_eq!(
        link.noted_at.map(|at| at.to_string()),
        Some("2026-01-02 03:04:05 +00:00".to_owned())
    );
}

#[tokio::test]
async fn a_job_execution_has_the_documented_defaults_and_a_fresh_ci_job_id() {
    let db = TestDb::new().await.expect("a migrated test database");
    let pipeline = make_pipeline()
        .build(db.connection())
        .await
        .expect("a Pipeline");
    let job = make_job(&pipeline)
        .build(db.connection())
        .await
        .expect("a Job");

    let first = make_job_execution(&job)
        .build(db.connection())
        .await
        .expect("a Job execution");
    let second = make_job_execution(&job)
        .build(db.connection())
        .await
        .expect("a Job execution");
    assert_eq!(first.status, "passed");
    assert_eq!(first.commit_sha, "sha1");
    assert_eq!(first.branch, "main");
    assert_eq!(first.ci_run_id, "1");
    assert_eq!(first.ci_run_attempt, 1);
    assert!(
        first.ci_job_id != second.ci_job_id,
        "each Job execution gets its own CI job id"
    );

    let created_at = Utc
        .with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
        .single()
        .expect("a fixed time")
        .fixed_offset();
    let built = make_job_execution(&job)
        .status("failed")
        .ci_job_id("999")
        .commit_sha("sha2")
        .branch("feature/x")
        .ci_run_id("9001")
        .ci_run_attempt(2)
        .created_at(created_at)
        .build(db.connection())
        .await
        .expect("a Job execution");
    assert_eq!(built.status, "failed");
    assert_eq!(built.ci_job_id, "999");
    assert_eq!(built.commit_sha, "sha2");
    assert_eq!(built.branch, "feature/x");
    assert_eq!(built.ci_run_id, "9001");
    assert_eq!(built.ci_run_attempt, 2);
    assert_eq!(built.created_at, created_at);
}

#[tokio::test]
async fn a_job_execution_refuses_a_status_postgres_would_accept() {
    let db = TestDb::new().await.expect("a migrated test database");
    let pipeline = make_pipeline()
        .build(db.connection())
        .await
        .expect("a Pipeline");
    let job = make_job(&pipeline)
        .build(db.connection())
        .await
        .expect("a Job");
    // A Job execution has no CHECK on its outcome, so the fixture refuses a
    // status the server never writes instead of storing a row no reader expects.
    let outcome = make_job_execution(&job)
        .status("flaky")
        .build(db.connection())
        .await;
    assert!(
        matches!(&outcome, Err(flakeradar_test_support::TestError::Fixture(message)) if message.contains("bad job status")),
        "the fixture refuses an impossible outcome: {outcome:?}"
    );
}

#[tokio::test]
async fn a_score_history_row_is_one_day_for_one_owner() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .build(db.connection())
        .await
        .expect("a Project");
    let test_case = make_test_case(&project)
        .build(db.connection())
        .await
        .expect("a Test");
    let pipeline = make_pipeline()
        .build(db.connection())
        .await
        .expect("a Pipeline");
    let job = make_job(&pipeline)
        .build(db.connection())
        .await
        .expect("a Job");
    let day = Utc
        .with_ymd_and_hms(2026, 1, 2, 0, 0, 0)
        .single()
        .expect("a fixed time")
        .date_naive();

    let test_score = make_test_score(&test_case, day, 0.5)
        .build(db.connection())
        .await
        .expect("a Test Score history row");
    assert_eq!(test_score.day, day);
    assert_eq!(test_score.flakiness_score, 0.5);
    assert_eq!(test_score.confirmed_flake_count, 0);
    assert_eq!(test_score.executions, 0);
    assert_eq!(test_score.failures, 0);

    let job_score = make_job_score(&job, day, 0.25)
        .build(db.connection())
        .await
        .expect("a Job Score history row");
    assert_eq!(job_score.day, day);
    assert_eq!(job_score.flakiness_score, 0.25);
    assert_eq!(job_score.confirmed_flake_count, 0);
    assert_eq!(job_score.executions, 0);
    assert_eq!(job_score.failures, 0);
}

#[tokio::test]
async fn a_report_has_the_documented_defaults_and_stores_what_it_is_given() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .build(db.connection())
        .await
        .expect("a Project");
    let report = make_report(&project, project.repo_id)
        .build(db.connection())
        .await
        .expect("a Report");
    assert_eq!(report.status, "pending");
    assert_eq!(report.kind, "junit");
    assert_eq!(report.commit_sha, "sha1");
    assert_eq!(report.branch, "main");
    assert_eq!(report.ci_run_id, "");
    assert_eq!(report.body, b"<testsuite/>".to_vec());
    assert_eq!(report.project_id, Some(project.id));
    assert_eq!(report.repo_id, project.repo_id);
    assert_eq!(report.body_sha256, None);
    assert_eq!(report.processed_at, None);
    assert_eq!(report.retry_count, 0);

    let report = make_report(&project, project.repo_id)
        .body(b"<testsuite name=\"other\"/>")
        .commit_sha("sha2")
        .branch("feature/x")
        .ci_run_id("42")
        .status("failed")
        .build(db.connection())
        .await
        .expect("a Report");
    assert_eq!(report.status, "failed");
    assert_eq!(report.commit_sha, "sha2");
    assert_eq!(report.branch, "feature/x");
    assert_eq!(report.ci_run_id, "42");
    assert_eq!(report.body, b"<testsuite name=\"other\"/>".to_vec());
}

#[tokio::test]
async fn a_test_and_a_job_store_the_flakiness_score_they_are_given() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .build(db.connection())
        .await
        .expect("a Project");
    let test = make_test_case(&project)
        .name("t_flaky")
        .flakiness_score(0.5)
        .build(db.connection())
        .await
        .expect("a Test");
    assert_eq!(
        stored_test_case(db.connection(), test.id)
            .await
            .flakiness_score,
        0.5
    );

    let pipeline = make_pipeline()
        .build(db.connection())
        .await
        .expect("a Pipeline");
    let job = make_job(&pipeline)
        .name("j_flaky")
        .flakiness_score(0.4)
        .build(db.connection())
        .await
        .expect("a Job");
    let stored = flakeradar_db::entities::jobs::Entity::find_by_id(job.id)
        .one(db.connection())
        .await
        .expect("the Job is readable")
        .expect("the Job exists");
    assert_eq!(stored.flakiness_score, 0.4);
    // The default stays 0.0, so a stable Test or Job needs no setter.
    let stable = make_test_case(&project)
        .build(db.connection())
        .await
        .expect("a Test");
    assert_eq!(
        stored_test_case(db.connection(), stable.id)
            .await
            .flakiness_score,
        0.0
    );
}

#[tokio::test]
async fn flaky_since_follows_the_backfill_rule_unless_a_setter_overrides_it() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .build(db.connection())
        .await
        .expect("a Project");
    let instant = FIXTURE_INSTANT.fixed_offset();
    let other = Utc
        .with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
        .single()
        .expect("a fixed time")
        .fixed_offset();

    // At or above the Flake threshold the migration backfill stamps now(), so a
    // builder that was never given an instant stores the fixture instant.
    let flaky = make_test_case(&project)
        .name("t_flaky_state")
        .flakiness_score(0.5)
        .build(db.connection())
        .await
        .expect("a Test");
    assert_eq!(flaky.flaky_since, Some(instant));

    // Below it the backfill leaves NULL, with and without an explicit None.
    let suspect = make_test_case(&project)
        .name("t_suspect")
        .flakiness_score(0.2)
        .build(db.connection())
        .await
        .expect("a Test");
    assert_eq!(suspect.flaky_since, None);
    let forced_null = make_test_case(&project)
        .name("t_forced")
        .flakiness_score(0.2)
        .flaky_since(None)
        .build(db.connection())
        .await
        .expect("a Test");
    assert_eq!(forced_null.flaky_since, None);

    // The setter wins over the derived default in both directions.
    let cleared = make_test_case(&project)
        .name("t_cleared")
        .flakiness_score(0.5)
        .flaky_since(None)
        .build(db.connection())
        .await
        .expect("a Test");
    assert_eq!(cleared.flaky_since, None);
    let stamped = make_test_case(&project)
        .name("t_stamped")
        .flakiness_score(0.2)
        .flaky_since(Some(other))
        .build(db.connection())
        .await
        .expect("a Test");
    assert_eq!(stamped.flaky_since, Some(other));

    let pipeline = make_pipeline()
        .build(db.connection())
        .await
        .expect("a Pipeline");
    let flaky_job = make_job(&pipeline)
        .name("j_flaky_state")
        .flakiness_score(0.3)
        .build(db.connection())
        .await
        .expect("a Job");
    assert_eq!(flaky_job.flaky_since, Some(instant));
    let stable_job = make_job(&pipeline)
        .name("j_stable")
        .build(db.connection())
        .await
        .expect("a Job");
    assert_eq!(stable_job.flaky_since, None);
    let stamped_job = make_job(&pipeline)
        .name("j_stamped")
        .flaky_since(Some(other))
        .build(db.connection())
        .await
        .expect("a Job");
    assert_eq!(stamped_job.flaky_since, Some(other));
}

#[tokio::test]
async fn a_tracker_builder_stores_every_value_it_is_given() {
    let db = TestDb::new().await.expect("a migrated test database");
    let tracker = make_tracker()
        .name("Triage")
        .kind("gitlab")
        .address("https://gitlab.example")
        .default_destination("group/app")
        .is_default(false)
        .build(db.connection())
        .await
        .expect("the Tracker builder stores every setter");
    assert_eq!(tracker.name, "Triage");
    assert_eq!(tracker.kind, "gitlab");
    assert_eq!(tracker.address, "https://gitlab.example");
    assert_eq!(tracker.default_destination.as_deref(), Some("group/app"));
    assert!(!tracker.is_default);
}

#[tokio::test]
async fn a_stamp_with_no_number_or_close_clears_the_link() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project()
        .build(db.connection())
        .await
        .expect("a Project");
    let test_case = make_test_case(&project)
        .build(db.connection())
        .await
        .expect("a Test");
    stamp_link(&db, EntityKind::Test, test_case.id, stamp().number(7)).await;
    assert_eq!(
        link_of(&db, EntityKind::Test, test_case.id).await.number,
        Some(7)
    );
    stamp_link(&db, EntityKind::Test, test_case.id, stamp()).await;
    assert_eq!(
        link_of(&db, EntityKind::Test, test_case.id).await.number,
        None,
        "a stamp with neither a number nor a remembered close clears the row"
    );
}

#[tokio::test]
#[should_panic(expected = "the entity row reads")]
async fn stamping_a_row_that_does_not_exist_fails_loudly() {
    let db = TestDb::new().await.expect("a migrated test database");
    stamp_link(&db, EntityKind::Test, 999_999, stamp().number(7)).await;
}

#[tokio::test]
async fn create_returns_the_row_it_stored() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project().project("backend").create(&db).await;
    let test = make_test_case(&project).name("t_cart").create(&db).await;
    assert_eq!(test.name, "t_cart");
    assert_eq!(
        stored_test_case(db.connection(), test.id).await.name,
        "t_cart"
    );
}

#[tokio::test]
#[should_panic(expected = "JobBuilder: the Job inserts")]
async fn create_names_the_builder_that_could_not_insert() {
    let db = TestDb::new().await.expect("a migrated test database");
    let pipeline = make_pipeline().create(&db).await;
    make_job(&pipeline).name("build").create(&db).await;
    // `uq_jobs_pipeline_name` refuses the second Job of that name.
    make_job(&pipeline).name("build").create(&db).await;
}
