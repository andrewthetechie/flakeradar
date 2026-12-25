//! The `ReportWorker` hook, which files and then notes for one finished Report.

// Rust guideline compliant 2026-07-21

use flakeradar_core::{model::EntityKind, model::ReportStatus};
use flakeradar_test_support::{TestDb, system_clock};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::support::{
    TOKEN, api, clean_streak_of, fail_link_stores, fixed_settings, flaky_job, flaky_test,
    gh_settings, link_of, link_table, mount_comment, mount_create, mount_patch, note_row, noted,
    number_of, on_report_processed, processed, processed_for, requested_calls, stage_mid_request,
    trackers_for_with_token, unstopped,
};

#[tokio::test]
async fn a_failed_report_is_never_filed_and_a_processed_one_is() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 7})),
    )
    .await;

    let mut failed = processed(&[test], &[]);
    failed.status = ReportStatus::Failed;
    on_report_processed(
        db.connection(),
        &failed,
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(
        server
            .received_requests()
            .await
            .expect("a record")
            .is_empty()
    );

    on_report_processed(
        db.connection(),
        &processed(&[test], &[]),
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(link_of(&db, EntityKind::Test, test).await.number, Some(7));
}

/// The note step skips the link this same pass filed, once per entity.
async fn the_note_step_skips_the_link_this_same_pass_filed(kind: EntityKind) {
    let db = TestDb::new().await.expect("a test database");
    let obj = note_row(&db, kind, "acme/app", "fresh", None, 2).await;
    let table = link_table(kind);
    let server = MockServer::start().await;
    let url = db.url().to_owned();
    Mock::given(any())
        .respond_with(move |request: &Request| {
            if request.url.path() == "/repos/acme/app/issues" {
                stage_mid_request(
                    &url,
                    format!("UPDATE {table} SET clean_streak = 3 WHERE id = {obj}"),
                );
            }
            ResponseTemplate::new(201).set_body_json(json!({"number": 123}))
        })
        .mount(&server)
        .await;
    let settings = fixed_settings(&[("FLAKERADAR_CLOSE_FIXED", "true")]);
    let outcome = processed_for(kind, &[obj]);

    on_report_processed(
        db.connection(),
        &outcome,
        &settings,
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(
        requested_calls(&server).await,
        vec![("POST".to_owned(), "/repos/acme/app/issues".to_owned())],
        "the link filed in this pass is never commented on or closed"
    );
    assert_eq!(
        number_of(&db, table, obj).await,
        Some(123),
        "the filing itself stands"
    );
    assert!(
        !noted(&db, table, obj).await,
        "the fresh issue is not noted"
    );
    assert_eq!(
        clean_streak_of(&db, table, obj).await,
        3,
        "and it is noteable from the next Report on"
    );
}

#[tokio::test]
async fn a_processed_report_without_a_ready_tracker_does_nothing() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let loaded = flakeradar::trackers::registry::load(
        db.connection(),
        &flakeradar::totp_key::TotpKeys::default(),
        &flakeradar::trackers::http::Http::new().expect("http"),
    )
    .await
    .expect("the registry loads");
    assert!(loaded.iter().all(|item| item.ready().is_none()));
    flakeradar::trackers::hook::on_report_processed_with(
        db.connection(),
        &processed(&[test], &[]),
        &gh_settings(&[]),
        &loaded,
        &system_clock(),
        &unstopped(),
    )
    .await;
}

#[tokio::test]
async fn the_note_step_skips_the_link_this_same_pass_filed_for_a_test() {
    the_note_step_skips_the_link_this_same_pass_filed(EntityKind::Test).await;
}

#[tokio::test]
async fn the_note_step_skips_the_link_this_same_pass_filed_for_a_job() {
    the_note_step_skips_the_link_this_same_pass_filed(EntityKind::Job).await;
}

/// A processed Report never notes the issue it filed, once per entity.
async fn a_processed_report_never_notes_the_issue_it_filed(kind: EntityKind) {
    let db = TestDb::new().await.expect("a test database");
    let live = note_row(&db, kind, "acme/app", "live", None, 0).await;
    let fresh = note_row(&db, kind, "acme/app", "fresh", None, 3).await;
    let linked = note_row(&db, kind, "acme/app", "linked", Some(88), 3).await;
    let table = link_table(kind);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 99})))
        .mount(&server)
        .await;
    mount_comment(
        &server,
        "acme/app",
        88,
        ResponseTemplate::new(201).set_body_json(json!({})),
    )
    .await;
    mount_patch(&server, "acme/app", 88, ResponseTemplate::new(200)).await;
    let settings = fixed_settings(&[("FLAKERADAR_CLOSE_FIXED", "true")]);
    let outcome = processed_for(kind, &[live, fresh, linked]);

    on_report_processed(
        db.connection(),
        &outcome,
        &settings,
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(
        requested_calls(&server).await,
        vec![
            ("POST".to_owned(), "/repos/acme/app/issues".to_owned()),
            (
                "POST".to_owned(),
                "/repos/acme/app/issues/88/comments".to_owned()
            ),
            ("PATCH".to_owned(), "/repos/acme/app/issues/88".to_owned())
        ],
        "only the old link is touched: the Issue filed this pass gets no comment and no close"
    );
    assert_eq!(
        number_of(&db, table, fresh).await,
        None,
        "a row at the note streak has no live flake to file"
    );
    assert_eq!(
        number_of(&db, table, live).await,
        Some(99),
        "the row that only met the filing gate is filed"
    );
    assert!(!noted(&db, table, live).await, "and never noted");

    on_report_processed(
        db.connection(),
        &outcome,
        &settings,
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(
        requested_calls(&server).await.len(),
        3,
        "the next Report files no Issue and comments on none: that is the steady state"
    );
}

#[tokio::test]
async fn a_processed_report_never_notes_the_issue_it_filed_for_a_test() {
    a_processed_report_never_notes_the_issue_it_filed(EntityKind::Test).await;
}

#[tokio::test]
async fn a_processed_report_never_notes_the_issue_it_filed_for_a_job() {
    a_processed_report_never_notes_the_issue_it_filed(EntityKind::Job).await;
}

#[tokio::test]
async fn a_store_failure_ends_the_outcome_and_leaves_its_issue_open() {
    let db = TestDb::new().await.expect("a test database");
    // Three rows, one of each kind of work this pass could do: a Test over the
    // filing gate, a Test at the note streak with a link, and a Job over the gate.
    let filing = flaky_test(&db).await;
    let noteable = note_row(&db, EntityKind::Test, "acme/app", "noteable", Some(88), 3).await;
    let job = flaky_job(&db).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 7})),
    )
    .await;
    fail_link_stores(&db, "test_cases").await;

    on_report_processed(
        db.connection(),
        &processed(&[filing, noteable], &[job]),
        &fixed_settings(&[("FLAKERADAR_ISSUE_MIN_SCORE", "0.3")]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;

    // A store failure ends the outcome, so the Job filing and both note batches
    // never run for it.
    assert_eq!(
        requested_calls(&server).await,
        vec![("POST".to_owned(), "/repos/acme/app/issues".to_owned())],
        "a failed store ends the outcome: no Job is filed and nothing is commented on"
    );
    assert_eq!(
        link_of(&db, EntityKind::Test, filing).await.number,
        None,
        "the issue the failed store created stays open and unlinked"
    );
}

#[tokio::test]
async fn a_job_store_failure_also_ends_the_outcome() {
    let db = TestDb::new().await.expect("a test database");
    let job = flaky_job(&db).await;
    let noteable = note_row(&db, EntityKind::Test, "acme/app", "noteable", Some(88), 3).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 7})),
    )
    .await;
    fail_link_stores(&db, "jobs").await;

    on_report_processed(
        db.connection(),
        &processed(&[noteable], &[job]),
        &fixed_settings(&[("FLAKERADAR_ISSUE_MIN_SCORE", "0.3")]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;

    assert_eq!(
        requested_calls(&server).await,
        vec![("POST".to_owned(), "/repos/acme/app/issues".to_owned())],
        "the Job's failed store ends the outcome: no comment follows it"
    );
    assert_eq!(
        link_of(&db, EntityKind::Job, job).await.number,
        None,
        "the Job's issue stays open and unlinked"
    );
}

#[tokio::test]
async fn a_stop_during_the_note_batch_hands_the_outcome_back() {
    let db = TestDb::new().await.expect("a test database");
    let first = note_row(&db, EntityKind::Test, "acme/app", "first-note", Some(11), 3).await;
    let second = note_row(
        &db,
        EntityKind::Test,
        "acme/app",
        "second-note",
        Some(12),
        3,
    )
    .await;
    let server = MockServer::start().await;
    let stop = CancellationToken::new();
    let stop_in_request = stop.clone();
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues/11/comments"))
        .respond_with(move |_request: &Request| {
            stop_in_request.cancel();
            ResponseTemplate::new(201).set_body_json(json!({}))
        })
        .mount(&server)
        .await;
    mount_comment(
        &server,
        "acme/app",
        12,
        ResponseTemplate::new(201).set_body_json(json!({})),
    )
    .await;
    let settings = fixed_settings(&[]);
    let loaded =
        trackers_for_with_token(db.connection(), &settings, &api(&server), Some(TOKEN)).await;
    let outcome = processed_for(EntityKind::Test, &[first, second]);

    let completed = flakeradar::trackers::hook::on_report_processed_with(
        db.connection(),
        &outcome,
        &settings,
        &loaded,
        &system_clock(),
        &stop,
    )
    .await;
    assert!(!completed, "a stopped note batch hands the outcome back");
    assert_eq!(
        requested_calls(&server).await,
        vec![(
            "POST".to_owned(),
            "/repos/acme/app/issues/11/comments".to_owned()
        )],
        "the second note is deferred to the next pass"
    );
    let table = link_table(EntityKind::Test);
    assert!(noted(&db, table, first).await, "the first note landed");
    assert!(
        !noted(&db, table, second).await,
        "the stopped second note did not land"
    );
}

#[tokio::test]
async fn the_test_note_batch_runs_before_the_job_note_batch() {
    let db = TestDb::new().await.expect("a test database");
    let test = note_row(&db, EntityKind::Test, "acme/app", "noted-test", Some(11), 3).await;
    let job = note_row(&db, EntityKind::Job, "acme/app", "noted-job", Some(12), 3).await;
    let server = MockServer::start().await;
    mount_comment(
        &server,
        "acme/app",
        11,
        ResponseTemplate::new(201).set_body_json(json!({})),
    )
    .await;
    mount_comment(
        &server,
        "acme/app",
        12,
        ResponseTemplate::new(201).set_body_json(json!({})),
    )
    .await;

    on_report_processed(
        db.connection(),
        &processed(&[test], &[job]),
        &fixed_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;

    assert_eq!(
        requested_calls(&server).await,
        vec![
            (
                "POST".to_owned(),
                "/repos/acme/app/issues/11/comments".to_owned()
            ),
            (
                "POST".to_owned(),
                "/repos/acme/app/issues/12/comments".to_owned()
            ),
        ],
        "the Test note batch runs before the Job's, and nothing is filed or closed"
    );
}
