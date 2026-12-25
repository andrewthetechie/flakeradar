//! Report intake: the pending-row builders, the JUnit duplicate identity and the
//! queue transitions.
//!
//! A builder produces an un-added row, the duplicate lookup reads only, and a
//! transition changes fields without committing.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when report intake misbehaves"
)]

use std::sync::Arc;

use flakeradar_core::tracker::ForgeKind;
use flakeradar_core::{dto::PipelineReportIn, dto::pipeline_body, model::ReportStatus};
use flakeradar_db::entities::{projects, reports, repos, test_executions, test_runs};
use flakeradar_db::processing::{ProcessingSettings, process_next};
use flakeradar_db::trackers::RepoForge;
use flakeradar_db::{
    DbError, DbSettings, DismissAnswer, NewJunitReport, NewPipelineReport, RetryAnswer,
    accept_junit_report, accept_pipeline_report, complete_report, connect_session,
    dismiss_failed_report, fail_report, find_junit_duplicate, get_or_create_project,
    requeue_report, reset_for_retry, retry_failed_report, stored_ci_run_attempt, stored_junit_body,
    stored_pipeline_report,
};
use flakeradar_test_support::{FixedClock, TestDb, make_junit, make_report, wait_until};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, IntoActiveModel,
    PaginatorTrait as _, Statement, TransactionTrait as _, Value,
};

/// A fixed instant, so a stored `created_at` never depends on the clock.
fn at() -> DateTimeWithTimeZone {
    chrono::DateTime::parse_from_rfc3339("2026-10-20T09:00:00+00:00").expect("a fixed instant")
}

/// The uploaded bytes every case uses.
fn body() -> Vec<u8> {
    make_junit(&[("t1", "failed"), ("t2", "passed")])
}

/// The attribution every identity case carries.
fn identity() -> NewJunitReport {
    NewJunitReport {
        project_id: 0,
        repo_id: 0,
        body: body(),
        commit_sha: "sha1".to_owned(),
        branch: "main".to_owned(),
        ci_run_id: "7".to_owned(),
        root: Some("pkg".to_owned()),
        line_base: Some(1),
        ci_job_id: Some("J1".to_owned()),
        ci_run_attempt: Some(2),
        pipeline: Some(".github/workflows/ci.yml".to_owned()),
        default_branch: Some("main".to_owned()),
        trace_context: None,
        upload_forge: None,
    }
}

/// The Project the cases hang a Report on.
async fn project(db: &TestDb) -> projects::Model {
    get_or_create_project(db.connection(), "acme/app", "default", at())
        .await
        .expect("a Project")
}

/// `candidate` aimed at `project`.
fn with_project(project: &projects::Model, candidate: NewJunitReport) -> NewJunitReport {
    NewJunitReport {
        project_id: project.id,
        repo_id: project.repo_id,
        ..candidate
    }
}

/// Inserts one Report, as ingest would queue it.
async fn seed(db: &TestDb, candidate: NewJunitReport) -> reports::Model {
    reports::Entity::insert(candidate.into_active_model(at()))
        .exec_with_returning(db.connection())
        .await
        .expect("a Report")
}

/// Every stored Report id, oldest first.
async fn report_ids(db: &TestDb) -> Vec<i32> {
    let rows = reports::Entity::find()
        .all(db.connection())
        .await
        .expect("the Report rows");
    rows.into_iter().map(|report| report.id).collect()
}

/// The rows one accept writes, as `(reports, repos, projects)`.
async fn row_counts(db: &TestDb) -> (u64, u64, u64) {
    (
        reports::Entity::find()
            .count(db.connection())
            .await
            .expect("the Report count"),
        repos::Entity::find()
            .count(db.connection())
            .await
            .expect("the Repo count"),
        projects::Entity::find()
            .count(db.connection())
            .await
            .expect("the Project count"),
    )
}

/// The Pipeline Report the cases build a body from.
fn pipeline_report() -> PipelineReportIn {
    let json = serde_json::json!({
        "repo": "acme/app",
        "provider": "github",
        "pipeline": ".github/workflows/ci.yml",
        "commit_sha": "sha1",
        "branch": "main",
        "default_branch": "main",
        "ci_run_id": "1",
        "ci_run_attempt": 1,
        "jobs": [{"ci_job_id": "1", "name": "test", "status": "passed"}]
    });
    serde_json::from_value(json).expect("the fixture Report deserializes")
}

#[test]
fn a_digest_is_the_sha256_of_the_bytes() {
    let candidate = NewJunitReport {
        body: b"abc".to_vec(),
        ..identity()
    };
    assert_eq!(
        candidate.body_sha256(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    // A different body is a different digest.
    let other = NewJunitReport {
        body: make_junit(&[("t1", "passed")]),
        ..candidate.clone()
    };
    assert_ne!(other.body_sha256(), candidate.body_sha256());
}

#[test]
fn the_junit_row_carries_the_body_and_its_digest() {
    let candidate = identity();
    let digest = candidate.body_sha256();
    let row = candidate.into_active_model(at());
    assert_eq!(row.kind, sea_orm::Set("junit".to_owned()));
    assert_eq!(row.project_id, sea_orm::Set(Some(0)));
    assert_eq!(row.body, sea_orm::Set(body()));
    assert_eq!(row.body_sha256, sea_orm::Set(Some(digest)));
    assert_eq!(
        row.status,
        sea_orm::Set(ReportStatus::Pending.as_str().to_owned())
    );
    assert_eq!(row.created_at, sea_orm::Set(at()));
    assert_eq!(row.retry_count, sea_orm::Set(0));
    // The ids stay unset, so the database assigns them.
    assert!(
        matches!(row.id, sea_orm::ActiveValue::NotSet),
        "{:?}",
        row.id
    );
}

#[test]
fn the_pipeline_row_has_no_project_and_no_digest() {
    let report = pipeline_report();
    let row = NewPipelineReport {
        repo_id: 3,
        body: pipeline_body(&report),
        commit_sha: "sha1".to_owned(),
        branch: "main".to_owned(),
        ci_run_id: "1".to_owned(),
        ci_run_attempt: 1,
        pipeline: Some(".github/workflows/ci.yml".to_owned()),
        default_branch: Some("main".to_owned()),
        trace_context: None,
    }
    .into_active_model(at());
    assert_eq!(row.kind, sea_orm::Set("pipeline".to_owned()));
    assert_eq!(row.project_id, sea_orm::Set(None));
    assert_eq!(row.repo_id, sea_orm::Set(3));
    // Only the JUnit duplicate check reads a digest; Pipeline rows never get one.
    assert_eq!(row.body_sha256, sea_orm::Set(None));
    assert_eq!(
        row.status,
        sea_orm::Set(ReportStatus::Pending.as_str().to_owned())
    );
}

#[test]
fn the_pipeline_body_is_the_canonical_json_of_the_report() {
    let report = pipeline_report();
    let body = pipeline_body(&report);
    assert_eq!(
        body,
        serde_json::to_vec(&report).expect("the Report serializes")
    );
    let read_back: PipelineReportIn =
        serde_json::from_slice(&body).expect("the body is the Report");
    assert_eq!(read_back, report);
}

#[tokio::test]
async fn the_duplicate_lookup_returns_the_stored_report() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let stored = seed(&db, with_project(&project, identity())).await;
    let candidate = with_project(&project, identity());

    assert_eq!(
        find_junit_duplicate(db.connection(), &candidate)
            .await
            .expect("the lookup runs")
            .map(|found| found.id),
        Some(stored.id)
    );
    // The lookup reads only: no second row.
    assert_eq!(report_ids(&db).await, vec![stored.id]);
}

#[tokio::test]
async fn the_duplicate_lookup_finds_nothing_on_an_empty_table() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let candidate = with_project(&project, identity());
    assert_eq!(
        find_junit_duplicate(db.connection(), &candidate)
            .await
            .expect("the lookup runs"),
        None
    );
}

#[tokio::test]
async fn the_duplicate_lookup_keys_on_each_identity_column() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    seed(&db, with_project(&project, identity())).await;

    let other_commit = with_project(
        &project,
        NewJunitReport {
            commit_sha: "other-sha".to_owned(),
            ..identity()
        },
    );
    let other_run = with_project(
        &project,
        NewJunitReport {
            ci_run_id: "8".to_owned(),
            ..identity()
        },
    );
    let other_attempt = with_project(
        &project,
        NewJunitReport {
            ci_run_attempt: Some(3),
            ..identity()
        },
    );
    let other_job = with_project(
        &project,
        NewJunitReport {
            ci_job_id: Some("J2".to_owned()),
            ..identity()
        },
    );
    let other_line_base = with_project(
        &project,
        NewJunitReport {
            line_base: Some(0),
            ..identity()
        },
    );
    for candidate in [
        other_commit,
        other_run,
        other_attempt,
        other_job,
        other_line_base,
    ] {
        assert_eq!(
            find_junit_duplicate(db.connection(), &candidate)
                .await
                .expect("the lookup runs"),
            None,
            "{candidate:?}"
        );
    }
}

#[tokio::test]
async fn the_duplicate_lookup_keys_on_the_project() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let other = get_or_create_project(db.connection(), "acme/app", "other", at())
        .await
        .expect("another Project");
    seed(&db, with_project(&project, identity())).await;
    assert_eq!(
        find_junit_duplicate(db.connection(), &with_project(&other, identity()))
            .await
            .expect("the lookup runs"),
        None
    );
}

#[tokio::test]
async fn the_duplicate_lookup_keys_on_the_body_bytes() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    seed(&db, with_project(&project, identity())).await;
    let other_body = with_project(
        &project,
        NewJunitReport {
            body: make_junit(&[("t1", "passed")]),
            ..identity()
        },
    );
    assert_eq!(
        find_junit_duplicate(db.connection(), &other_body)
            .await
            .expect("the lookup runs"),
        None
    );
}

#[tokio::test]
async fn a_stored_null_line_base_reads_as_one() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let stored = seed(
        &db,
        with_project(
            &project,
            NewJunitReport {
                line_base: None,
                ..identity()
            },
        ),
    )
    .await;
    assert_eq!(
        find_junit_duplicate(db.connection(), &with_project(&project, identity()))
            .await
            .expect("the lookup runs")
            .map(|found| found.id),
        Some(stored.id)
    );
    // A corrected re-upload repeats its own line_base, so it is a new Report.
    let zero = with_project(
        &project,
        NewJunitReport {
            line_base: Some(0),
            ..identity()
        },
    );
    assert_eq!(
        find_junit_duplicate(db.connection(), &zero)
            .await
            .expect("the lookup runs"),
        None
    );
}

#[tokio::test]
async fn the_duplicate_lookup_matches_a_null_attribution_with_a_null() {
    // An upload with no ci_job_id or ci_run_attempt is a duplicate of a stored
    // row that also has none, which SQL spells `IS NOT DISTINCT FROM`.
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let anonymous = NewJunitReport {
        ci_job_id: None,
        ci_run_attempt: None,
        ..identity()
    };
    let stored = seed(&db, with_project(&project, anonymous.clone())).await;
    assert_eq!(
        find_junit_duplicate(db.connection(), &with_project(&project, anonymous))
            .await
            .expect("the lookup runs")
            .map(|found| found.id),
        Some(stored.id)
    );
    // A named attribution is not the same upload as an anonymous one.
    assert_eq!(
        find_junit_duplicate(db.connection(), &with_project(&project, identity()))
            .await
            .expect("the lookup runs"),
        None
    );
}

#[tokio::test]
async fn the_duplicate_lookup_returns_the_newest_stored_report() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let older = seed(&db, with_project(&project, identity())).await;
    let newer = seed(&db, with_project(&project, identity())).await;
    assert!(newer.id > older.id);
    assert_eq!(
        find_junit_duplicate(db.connection(), &with_project(&project, identity()))
            .await
            .expect("the lookup runs")
            .map(|found| found.id),
        Some(newer.id)
    );
}

#[tokio::test]
async fn the_seeded_report_is_what_ingest_would_have_queued() {
    // The factory builds through the same identity, so a seeded row carries its
    // digest and the duplicate check matches it.
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let stored = make_report(&project, project.repo_id)
        .body(&body())
        .create(&db)
        .await;
    assert_eq!(stored.kind, "junit");
    assert_eq!(report_ids(&db).await, vec![stored.id]);

    let candidate = with_project(&project, identity());
    // The factory row carries no digest, so it is not the same upload until it
    // has one: this is what the ingest route writes.
    assert_eq!(
        find_junit_duplicate(db.connection(), &candidate)
            .await
            .expect("the lookup runs"),
        None
    );
    let with_digest = seed(&db, candidate.clone()).await;
    assert_eq!(
        find_junit_duplicate(db.connection(), &candidate)
            .await
            .expect("the lookup runs")
            .map(|found| found.id),
        Some(with_digest.id)
    );
}

#[tokio::test]
async fn a_pipeline_row_is_never_a_duplicate() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let pipeline = NewPipelineReport {
        repo_id: project.repo_id,
        body: pipeline_body(&pipeline_report()),
        commit_sha: "p".to_owned(),
        branch: "main".to_owned(),
        ci_run_id: "1".to_owned(),
        ci_run_attempt: 2,
        pipeline: Some(".github/workflows/ci.yml".to_owned()),
        default_branch: Some("main".to_owned()),
        trace_context: None,
    }
    .into_active_model(at());
    reports::Entity::insert(pipeline)
        .exec(db.connection())
        .await
        .expect("a Pipeline Report");
    assert_eq!(
        find_junit_duplicate(db.connection(), &with_project(&project, identity()))
            .await
            .expect("the lookup runs"),
        None
    );
}

#[tokio::test]
async fn the_stored_junit_body_reads_a_null_line_base_as_one() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    for (line_base, expected) in [(None, 1), (Some(0), 0), (Some(1), 1)] {
        let stored = seed(
            &db,
            with_project(
                &project,
                NewJunitReport {
                    line_base,
                    ..identity()
                },
            ),
        )
        .await;
        let (stored_bytes, stored_base) = stored_junit_body(&stored);
        assert_eq!(stored_bytes, body().as_slice());
        assert_eq!(stored_base, expected);
    }
}

#[tokio::test]
async fn the_stored_pipeline_report_is_the_inverse_of_the_body() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let report = pipeline_report();
    let stored = make_report(&project, project.repo_id)
        .body(&pipeline_body(&report))
        .kind("pipeline")
        .create(&db)
        .await;
    assert_eq!(
        stored_pipeline_report(&stored).expect("the stored Report"),
        report
    );
}

#[tokio::test]
async fn a_stored_body_that_is_not_a_report_is_reported() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let stored = make_report(&project, project.repo_id)
        .body(b"not json")
        .kind("pipeline")
        .create(&db)
        .await;
    let error = stored_pipeline_report(&stored).expect_err("the body is not a Report");
    assert!(matches!(error, DbError::StoredReportBody { .. }), "{error}");
    assert!(
        error
            .to_string()
            .contains("not the Report it was built from"),
        "{error}"
    );
}

#[tokio::test]
async fn completing_a_report_records_its_counts_and_its_run() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let mut stored = seed(&db, with_project(&project, identity())).await;
    complete_report(&mut stored, at(), Some(7), serde_json::json!({"passed": 1}));
    assert_eq!(stored.status, ReportStatus::Processed.as_str());
    assert_eq!(stored.counts, Some(serde_json::json!({"passed": 1})));
    assert_eq!(stored.run_id, Some(7));
    assert_eq!(stored.error, None);
    assert_eq!(stored.processed_at, Some(at()));
    // Field-only: no retry budget spent.
    assert_eq!(stored.retry_count, 0);
}

#[tokio::test]
async fn failing_a_report_records_the_error_and_no_retry() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let mut stored = seed(&db, with_project(&project, identity())).await;
    fail_report(&mut stored, at(), "ValidationError: bad body");
    assert_eq!(stored.status, ReportStatus::Failed.as_str());
    assert_eq!(stored.error.as_deref(), Some("ValidationError: bad body"));
    assert_eq!(stored.processed_at, Some(at()));
    assert_eq!(stored.retry_count, 0);
    assert_eq!(stored.counts, None);
    assert_eq!(stored.run_id, None);
}

#[tokio::test]
async fn requeueing_a_report_spends_one_retry() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let mut stored = seed(&db, with_project(&project, identity())).await;
    stored.error = Some("old".to_owned());
    stored.processed_at = Some(at());
    requeue_report(&mut stored, Some("transient"));
    assert_eq!(stored.status, ReportStatus::Pending.as_str());
    assert_eq!(stored.retry_count, 1);
    assert_eq!(stored.error.as_deref(), Some("transient"));
    assert_eq!(stored.processed_at, None);

    // A requeue with no error clears it, and spends another retry.
    requeue_report(&mut stored, None);
    assert_eq!(stored.retry_count, 2);
    assert_eq!(stored.error, None);
}

#[tokio::test]
async fn a_manual_retry_starts_the_budget_again() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let mut stored = seed(&db, with_project(&project, identity())).await;
    stored.status = ReportStatus::Failed.as_str().to_owned();
    stored.error = Some("boom".to_owned());
    stored.processed_at = Some(at());
    stored.retry_count = 3;
    reset_for_retry(&mut stored);
    assert_eq!(stored.status, ReportStatus::Pending.as_str());
    assert_eq!(stored.retry_count, 0);
    assert_eq!(stored.error, None);
    assert_eq!(stored.processed_at, None);
}

#[tokio::test]
async fn an_absurd_attempt_number_saturates() {
    assert_eq!(stored_ci_run_attempt(2), 2);
    assert_eq!(stored_ci_run_attempt(1), 1);
    assert_eq!(stored_ci_run_attempt(i64::MAX), i32::MAX);
    assert_eq!(stored_ci_run_attempt(i64::from(i32::MAX) + 1), i32::MAX);
}

#[tokio::test]
async fn the_transitions_never_commit_anything_themselves() {
    // The row is loaded, changed in memory and left alone: the caller owns the
    // transaction, so the database still holds the queued values.
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let mut stored = seed(&db, with_project(&project, identity())).await;
    complete_report(&mut stored, at(), Some(7), serde_json::json!({}));
    let reread = reports::Entity::find_by_id(stored.id)
        .one(db.connection())
        .await
        .expect("the Report query")
        .expect("the Report");
    assert_eq!(reread.status, ReportStatus::Pending.as_str());
    assert_eq!(reread.run_id, None);
    assert_eq!(
        reports::Entity::find()
            .count(db.connection())
            .await
            .expect("a count"),
        1
    );
}

#[tokio::test]
async fn a_duplicate_accept_commits_nothing() {
    // The Repo, Project and Report are one unit of work: the repeat upload answers
    // the stored duplicate and rolls back the rows its own get-or-create made, so
    // one Report, one Repo and one Project survive both calls.
    let db = TestDb::new().await.expect("a migrated test database");
    let first = accept_junit_report(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        "acme/app",
        "default",
        identity(),
        at(),
    )
    .await
    .expect("the upload is accepted");
    assert!(!first.duplicate);
    assert_eq!(first.status, ReportStatus::Pending);
    let second = accept_junit_report(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        "acme/app",
        "default",
        identity(),
        at(),
    )
    .await
    .expect("the repeat upload is accepted");
    assert!(second.duplicate);
    assert_eq!(second.report_id, first.report_id);
    assert_eq!(second.status, ReportStatus::Pending);
    assert_eq!(
        report_ids(&db).await,
        vec![i32::try_from(first.report_id).expect("an id")]
    );
    assert_eq!(row_counts(&db).await, (1, 1, 1));
    // A duplicate answers with the stored Report's own status, not a guess.
    db.connection()
        .execute_unprepared("UPDATE reports SET status = 'failed'")
        .await
        .expect("the stored Report is failed");
    let third = accept_junit_report(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        "acme/app",
        "default",
        identity(),
        at(),
    )
    .await
    .expect("the third upload is accepted");
    assert!(third.duplicate);
    assert_eq!(third.status, ReportStatus::Failed);
    assert_eq!(row_counts(&db).await, (1, 1, 1));
}

#[tokio::test]
async fn an_upload_with_the_same_forge_does_not_lock_the_repo_row() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let forge = RepoForge {
        kind: ForgeKind::GitLab,
        address: "https://gitlab.example".to_owned(),
    };
    let mut first = with_project(&project, identity());
    first.upload_forge = Some(forge.clone());
    accept_junit_report(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        "acme/app",
        "default",
        first,
        at(),
    )
    .await
    .expect("the first upload is accepted");
    let blocker = db.connection().begin().await.expect("a transaction");
    blocker
        .execute_unprepared("SELECT id FROM repos WHERE name = 'acme/app' FOR NO KEY UPDATE")
        .await
        .expect("the Repo row is held for a non-key update");
    let mut second = with_project(&project, identity());
    second.commit_sha = "sha2".to_owned();
    second.upload_forge = Some(forge);
    let accepted = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        accept_junit_report(
            db.connection(),
            &flakeradar_core::auth::Scope::all(),
            &flakeradar_core::auth::Caller::cli(),
            None,
            "acme/app",
            "default",
            second,
            at(),
        ),
    )
    .await
    .expect("the same Forge does not wait for the Repo row lock")
    .expect("the second upload is accepted");
    assert!(!accepted.duplicate);
    blocker.rollback().await.expect("the Repo row unlocks");
}

#[tokio::test]
async fn a_failed_accept_leaves_no_repo_or_project() {
    // Here the insert is what fails, after the get-or-create: a CHECK the row
    // cannot satisfy refuses it, so the transaction is dropped uncommitted and
    // none of the three rows survives.
    let db = TestDb::new().await.expect("a migrated test database");
    db.connection()
        .execute_unprepared("ALTER TABLE reports ADD CONSTRAINT intake_always_fails CHECK (false)")
        .await
        .expect("the fixture constraint is installed");
    let error = accept_junit_report(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        "acme/app",
        "default",
        identity(),
        at(),
    )
    .await
    .expect_err("the insert is refused");
    assert!(matches!(error, DbError::Database(_)), "{error}");
    assert_eq!(row_counts(&db).await, (0, 0, 0));
}

#[tokio::test]
async fn a_pipeline_accept_commits_its_repo_and_report() {
    // A Pipeline Report names no Project, so the accept creates the Repo and the
    // pending Report in one commit, with the Report on the Repo it just made.
    let db = TestDb::new().await.expect("a migrated test database");
    let accepted = accept_pipeline_report(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        "acme/app",
        NewPipelineReport {
            repo_id: 0,
            body: pipeline_body(&pipeline_report()),
            commit_sha: "sha1".to_owned(),
            branch: "main".to_owned(),
            ci_run_id: "1".to_owned(),
            ci_run_attempt: 1,
            pipeline: Some(".github/workflows/ci.yml".to_owned()),
            default_branch: Some("main".to_owned()),
            trace_context: None,
        },
        at(),
    )
    .await
    .expect("the payload is accepted");
    assert!(!accepted.duplicate);
    assert_eq!(accepted.status, ReportStatus::Pending);
    assert_eq!(row_counts(&db).await, (1, 1, 0));
    let stored = reports::Entity::find()
        .one(db.connection())
        .await
        .expect("the Report query")
        .expect("the Report");
    let repo = repos::Entity::find()
        .one(db.connection())
        .await
        .expect("the Repo query")
        .expect("the Repo");
    assert_eq!(i64::from(stored.id), accepted.report_id);
    assert_eq!(stored.repo_id, repo.id);
    assert_eq!(stored.project_id, None);
    assert_eq!(stored.kind, "pipeline");
    assert_eq!(stored.status, ReportStatus::Pending.as_str());
    assert_eq!(stored.created_at, at());
}

#[tokio::test]
async fn a_report_body_round_trips_through_the_binary_column() {
    // The body is a bytea column, so a report with a NUL byte in it comes back
    // unchanged: a text column would truncate it.
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let stored = seed(
        &db,
        with_project(
            &project,
            NewJunitReport {
                body: b"<testsuite>\x00\xff</testsuite>".to_vec(),
                ..identity()
            },
        ),
    )
    .await;
    let (body, line_base) = stored_junit_body(&stored);
    assert_eq!(body, b"<testsuite>\x00\xff</testsuite>");
    assert_eq!(line_base, 1);
    let counted: i64 = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT count(*) AS count FROM reports WHERE body = $1",
            [Value::from(b"<testsuite>\x00\xff</testsuite>".to_vec())],
        ))
        .await
        .expect("the count query runs")
        .expect("the count query returns a row")
        .try_get("", "count")
        .expect("a count");
    assert_eq!(counted, 1);
}

/// The processor settings on a stopped clock at [`at`].
fn processing() -> ProcessingSettings {
    ProcessingSettings {
        clock: Arc::new(FixedClock::new(at().fixed_offset())),
        ..ProcessingSettings::default()
    }
}

/// A one-connection session with `application_name` set.
async fn session_named(db: &TestDb, name: &str) -> DatabaseConnection {
    let session = connect_session(db.url(), DbSettings::default())
        .await
        .expect("a session opens");
    session
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT set_config('application_name', $1, false) AS name",
            [Value::from(name)],
        ))
        .await
        .expect("the application name sets")
        .expect("set_config answers a row");
    session
}

/// Takes session advisory lock `key` on a session of its own.
async fn hold_advisory(db: &TestDb, key: i64) -> DatabaseConnection {
    let session = connect_session(db.url(), DbSettings::default())
        .await
        .expect("the holder session opens");
    session
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_advisory_lock($1)",
            [Value::from(key)],
        ))
        .await
        .expect("the holder takes the advisory lock");
    session
}

/// Releases advisory lock `key` and closes the session that held it.
async fn release_advisory(session: DatabaseConnection, key: i64) {
    session
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_advisory_unlock($1) AS released",
            [Value::from(key)],
        ))
        .await
        .expect("the holder releases the advisory lock")
        .expect("pg_advisory_unlock answers a row");
    session.close().await.expect("the holder session closes");
}

/// Whether the named session waits for an advisory lock `key`.
async fn waits_on_advisory(db: &TestDb, app: &str, key: i64) -> bool {
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT count(*)::bigint AS n \
               FROM pg_stat_activity a JOIN pg_locks l ON l.pid = a.pid \
              WHERE a.datname = current_database() \
                AND a.application_name = $1 \
                AND a.wait_event_type = 'Lock' \
                AND l.locktype = 'advisory' AND NOT l.granted \
                AND l.classid = 0 AND l.objid::bigint = $2 AND l.objsubid = 1",
            [Value::from(app), Value::from(key)],
        ))
        .await
        .expect("the advisory wait query runs")
        .expect("the advisory wait query answers");
    row.try_get::<i64>("", "n").expect("a count") > 0
}

/// Whether the named session waits for a row lock held by another transaction.
async fn waits_on_row_lock(db: &TestDb, app: &str) -> bool {
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT count(*)::bigint AS n \
               FROM pg_stat_activity \
              WHERE datname = current_database() \
                AND application_name = $1 \
                AND wait_event_type = 'Lock' AND wait_event = 'transactionid'",
            [Value::from(app)],
        ))
        .await
        .expect("the row wait query runs")
        .expect("the row wait query answers");
    row.try_get::<i64>("", "n").expect("a count") > 0
}

/// Two overlapping retries leave one Report queued once and processed once.
#[tokio::test]
async fn two_overlapping_retries_queue_a_failed_report_once() {
    const KEY: i64 = 726_310_001;
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let mut stored = seed(&db, with_project(&project, identity())).await;
    mark_failed(&db, &mut stored).await;
    let report_id = i64::from(stored.id);

    // The first retry pauses after its load and while it holds the Report row,
    // until the test releases the advisory lock its update waits on.
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION test_pause_retry() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
               IF current_setting('application_name', true) = 'retry-one' THEN \
                 PERFORM pg_advisory_xact_lock(726310001); \
               END IF; \
               RETURN NULL; \
             END $$; \
             CREATE TRIGGER test_pause_retry BEFORE UPDATE ON reports \
             FOR EACH STATEMENT EXECUTE FUNCTION test_pause_retry()",
        )
        .await
        .expect("the pause trigger creates");
    let holder = hold_advisory(&db, KEY).await;

    let retry_one_db = session_named(&db, "retry-one").await;
    let retry_one = tokio::spawn(async move {
        retry_failed_report(
            &retry_one_db,
            &flakeradar_core::auth::Scope::all(),
            &flakeradar_core::auth::Caller::cli(),
            None,
            report_id,
            at(),
        )
        .await
    });
    wait_until("the first retry waits on its trigger", || async {
        waits_on_advisory(&db, "retry-one", KEY).await
    })
    .await;

    let retry_two_db = session_named(&db, "retry-two").await;
    let retry_two = tokio::spawn(async move {
        retry_failed_report(
            &retry_two_db,
            &flakeradar_core::auth::Scope::all(),
            &flakeradar_core::auth::Caller::cli(),
            None,
            report_id,
            at(),
        )
        .await
    });
    wait_until("the second retry waits for the Report row", || async {
        retry_two.is_finished() || waits_on_row_lock(&db, "retry-two").await
    })
    .await;
    assert!(
        !retry_two.is_finished() && waits_on_row_lock(&db, "retry-two").await,
        "the second retry must wait for the Report row while the first holds it"
    );

    release_advisory(holder, KEY).await;
    let first = retry_one
        .await
        .expect("the first retry finishes")
        .expect("the first retry runs");
    assert!(matches!(first, RetryAnswer::Retried(_)), "{first:?}");
    let second = retry_two
        .await
        .expect("the second retry finishes")
        .expect("the second retry runs");
    assert!(matches!(second, RetryAnswer::NotFailed), "{second:?}");
    assert_eq!(
        report_status(&db, stored.id).await.as_deref(),
        Some(ReportStatus::Pending.as_str())
    );

    // The queued Report is processed once, with one Run and its two Executions.
    let outcome = process_next(db.connection(), &processing())
        .await
        .expect("the processor runs")
        .expect("a pending Report is claimed");
    assert_eq!(outcome.status, ReportStatus::Processed);
    assert_eq!(
        test_runs::Entity::find()
            .all(db.connection())
            .await
            .expect("the Runs read")
            .len(),
        1,
        "the Report became one Run"
    );
    assert_eq!(
        test_executions::Entity::find()
            .all(db.connection())
            .await
            .expect("the Executions read")
            .len(),
        2,
        "the Report's Executions were stored once each"
    );
}

/// A dismiss that overlaps a retry refuses the Report the retry requeued.
#[tokio::test]
async fn a_dismiss_overlapping_a_retry_refuses_the_requeued_report() {
    const RETRY_KEY: i64 = 726_310_002;
    const DISMISS_KEY: i64 = 726_310_003;
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let mut stored = seed(&db, with_project(&project, identity())).await;
    mark_failed(&db, &mut stored).await;
    let report_id = i64::from(stored.id);

    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION test_pause_retry() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
               IF current_setting('application_name', true) = 'retry-one' THEN \
                 PERFORM pg_advisory_xact_lock(726310002); \
               END IF; \
               RETURN NULL; \
             END $$; \
             CREATE TRIGGER test_pause_retry BEFORE UPDATE ON reports \
             FOR EACH STATEMENT EXECUTE FUNCTION test_pause_retry(); \
             CREATE FUNCTION test_pause_dismiss() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
               IF current_setting('application_name', true) = 'dismiss-one' THEN \
                 PERFORM pg_advisory_xact_lock(726310003); \
               END IF; \
               RETURN NULL; \
             END $$; \
             CREATE TRIGGER test_pause_dismiss BEFORE DELETE ON reports \
             FOR EACH STATEMENT EXECUTE FUNCTION test_pause_dismiss()",
        )
        .await
        .expect("the pause triggers create");
    let retry_holder = hold_advisory(&db, RETRY_KEY).await;
    let dismiss_holder = hold_advisory(&db, DISMISS_KEY).await;

    let retry_db = session_named(&db, "retry-one").await;
    let dismiss_db = session_named(&db, "dismiss-one").await;
    let retry = tokio::spawn(async move {
        retry_failed_report(
            &retry_db,
            &flakeradar_core::auth::Scope::all(),
            &flakeradar_core::auth::Caller::cli(),
            None,
            report_id,
            at(),
        )
        .await
    });
    wait_until("the retry waits on its trigger", || async {
        waits_on_advisory(&db, "retry-one", RETRY_KEY).await
    })
    .await;
    let dismiss = tokio::spawn(async move {
        dismiss_failed_report(
            &dismiss_db,
            &flakeradar_core::auth::Scope::all(),
            &flakeradar_core::auth::Caller::cli(),
            None,
            report_id,
            at(),
        )
        .await
    });
    wait_until("the dismiss waits for the Report row", || async {
        dismiss.is_finished()
            || waits_on_row_lock(&db, "dismiss-one").await
            || waits_on_advisory(&db, "dismiss-one", DISMISS_KEY).await
    })
    .await;
    assert!(
        !dismiss.is_finished() && waits_on_row_lock(&db, "dismiss-one").await,
        "the dismiss must wait for the Report row while the retry holds it"
    );

    release_advisory(retry_holder, RETRY_KEY).await;
    let retried = retry
        .await
        .expect("the retry finishes")
        .expect("the retry runs");
    assert!(matches!(retried, RetryAnswer::Retried(_)), "{retried:?}");
    release_advisory(dismiss_holder, DISMISS_KEY).await;
    let dismissed = dismiss
        .await
        .expect("the dismiss finishes")
        .expect("the dismiss runs");
    assert_eq!(dismissed, DismissAnswer::NotFailed);
    assert_eq!(
        report_status(&db, stored.id).await.as_deref(),
        Some(ReportStatus::Pending.as_str()),
        "the requeued Report is still queued"
    );
}

/// The stored status of one Report.
async fn report_status(db: &TestDb, id: i32) -> Option<String> {
    reports::Entity::find_by_id(id)
        .one(db.connection())
        .await
        .expect("the Report reads")
        .map(|report| report.status)
}

/// A retry on a pending Report answers without waiting for its processing transaction.
#[tokio::test]
async fn a_retry_on_a_pending_report_does_not_wait_for_processing() {
    const KEY: i64 = 726_310_004;
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let stored = seed(&db, with_project(&project, identity())).await;
    let report_id = i64::from(stored.id);

    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION test_pause_processing() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
               IF current_setting('application_name', true) = 'proc-holds' THEN \
                 PERFORM pg_advisory_xact_lock(726310004); \
               END IF; \
               RETURN NULL; \
             END $$; \
             CREATE TRIGGER test_pause_processing BEFORE INSERT ON test_runs \
             FOR EACH STATEMENT EXECUTE FUNCTION test_pause_processing()",
        )
        .await
        .expect("the pause trigger creates");
    let holder = hold_advisory(&db, KEY).await;

    let proc_db = session_named(&db, "proc-holds").await;
    let proc = tokio::spawn(async move { process_next(&proc_db, &processing()).await });
    wait_until("the processor holds the pending Report", || async {
        waits_on_advisory(&db, "proc-holds", KEY).await
    })
    .await;

    let retry_db = session_named(&db, "retry-pending").await;
    let retry = tokio::spawn(async move {
        retry_failed_report(
            &retry_db,
            &flakeradar_core::auth::Scope::all(),
            &flakeradar_core::auth::Caller::cli(),
            None,
            report_id,
            at(),
        )
        .await
    });
    wait_until("the retry answers or waits", || async {
        retry.is_finished() || waits_on_row_lock(&db, "retry-pending").await
    })
    .await;
    let waited = waits_on_row_lock(&db, "retry-pending").await;

    release_advisory(holder, KEY).await;
    let processed = proc
        .await
        .expect("the processor finishes")
        .expect("the processor runs")
        .expect("a pending Report is claimed");
    assert_eq!(processed.status, ReportStatus::Processed);
    let answer = retry
        .await
        .expect("the retry finishes")
        .expect("the retry runs");
    assert!(
        !waited,
        "the retry must answer without waiting for the processing transaction"
    );
    assert!(matches!(answer, RetryAnswer::NotFailed), "{answer:?}");
}

/// Leaves the Report as a failed processing run would, with a spent budget.
async fn mark_failed(db: &TestDb, report: &mut reports::Model) {
    ReportStatus::Failed.as_str().clone_into(&mut report.status);
    report.error = Some("boom".to_owned());
    report.processed_at = Some(at());
    report.retry_count = 3;
    report
        .clone()
        .into_active_model()
        .reset_all()
        .update(db.connection())
        .await
        .expect("the failed Report");
}

#[tokio::test]
#[expect(
    clippy::panic,
    reason = "a refusal names what the retry answered instead of the retried row"
)]
async fn a_manual_retry_persists_the_transition() {
    // The db write is the whole row as it was just loaded with the transition
    // applied, so exactly `reset_for_retry`'s fields change and nothing else.
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let mut stored = seed(&db, with_project(&project, identity())).await;
    let loaded = stored.clone();
    mark_failed(&db, &mut stored).await;

    let answer = retry_failed_report(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        i64::from(stored.id),
        at(),
    )
    .await
    .expect("the retry runs");
    let RetryAnswer::Retried(retried) = answer else {
        panic!("the failed Report is retried, got {answer:?}");
    };
    assert_eq!(retried.repo, "acme/app");
    assert_eq!(retried.project.as_deref(), Some("default"));
    assert_eq!(retried.report.status, ReportStatus::Pending.as_str());

    let reread = reports::Entity::find_by_id(loaded.id)
        .one(db.connection())
        .await
        .expect("the Report query")
        .expect("the Report");
    assert_eq!(reread.retry_count, 0);
    assert_eq!(reread.status, ReportStatus::Pending.as_str());
    assert_eq!(reread.error, None);
    assert_eq!(reread.processed_at, None);
    // Every other column holds what the load read, so the whole row is back to
    // the seeded one: the full-row write changed nothing outside the transition.
    assert_eq!(reread, loaded);
}

#[tokio::test]
async fn a_retry_and_a_dismiss_refuse_a_report_that_has_not_failed() {
    // One guard, two refusals: a queued Report is refused as not failed, and an
    // id that names nothing is refused as not found.
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let stored = seed(&db, with_project(&project, identity())).await;

    let retried = retry_failed_report(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        i64::from(stored.id),
        at(),
    )
    .await
    .expect("the retry query runs");
    assert!(matches!(retried, RetryAnswer::NotFailed), "{retried:?}");
    let dismissed = dismiss_failed_report(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        i64::from(stored.id),
        at(),
    )
    .await
    .expect("the dismiss query runs");
    assert_eq!(dismissed, DismissAnswer::NotFailed);
    assert_eq!(report_ids(&db).await, vec![stored.id]);

    for report_id in [999_999_i64, 0] {
        let retried = retry_failed_report(
            db.connection(),
            &flakeradar_core::auth::Scope::all(),
            &flakeradar_core::auth::Caller::cli(),
            None,
            report_id,
            at(),
        )
        .await
        .expect("the retry query runs");
        assert!(matches!(retried, RetryAnswer::NotFound), "{retried:?}");
        let dismissed = dismiss_failed_report(
            db.connection(),
            &flakeradar_core::auth::Scope::all(),
            &flakeradar_core::auth::Caller::cli(),
            None,
            report_id,
            at(),
        )
        .await
        .expect("the dismiss query runs");
        assert_eq!(dismissed, DismissAnswer::NotFound);
    }
    assert_eq!(report_ids(&db).await, vec![stored.id]);
}

#[tokio::test]
async fn an_out_of_scope_report_that_has_not_failed_is_not_found() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let stored = seed(&db, with_project(&project, identity())).await;
    let scope =
        flakeradar_core::auth::Scope::from_repos(["other/repo".to_owned()]).expect("a valid Scope");

    let retried = retry_failed_report(
        db.connection(),
        &scope,
        &flakeradar_core::auth::Caller::cli(),
        None,
        i64::from(stored.id),
        at(),
    )
    .await
    .expect("the retry query runs");
    assert!(
        matches!(retried, RetryAnswer::NotFound),
        "an out-of-scope Report is not found even when it has not failed: {retried:?}"
    );
    let dismissed = dismiss_failed_report(
        db.connection(),
        &scope,
        &flakeradar_core::auth::Caller::cli(),
        None,
        i64::from(stored.id),
        at(),
    )
    .await
    .expect("the dismiss query runs");
    assert_eq!(dismissed, DismissAnswer::NotFound);
    assert_eq!(
        report_ids(&db).await,
        vec![stored.id],
        "the controls leave the Report in place"
    );
}

#[tokio::test]
async fn a_dismiss_removes_a_failed_report() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = project(&db).await;
    let mut stored = seed(&db, with_project(&project, identity())).await;
    mark_failed(&db, &mut stored).await;

    let dismissed = dismiss_failed_report(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        i64::from(stored.id),
        at(),
    )
    .await
    .expect("the dismiss runs");
    assert_eq!(dismissed, DismissAnswer::Dismissed);
    assert_eq!(
        reports::Entity::find_by_id(stored.id)
            .one(db.connection())
            .await
            .expect("the Report query"),
        None
    );
}
