//! Filing a batch of issues: the gates, the statuses and the stop rules.

// Rust guideline compliant 2026-07-21

use std::sync::Arc;

use chrono::{DateTime, FixedOffset, TimeDelta};
use flakeradar::settings::Settings;
use flakeradar::trackers as github;
use flakeradar_core::model::EntityKind;
use flakeradar_db::clock::SharedClock;
use flakeradar_test_support::{
    FIXTURE_INSTANT, FixedClock, TestDb, make_execution, make_job, make_job_execution,
    make_pipeline, make_project, make_run, make_test_case, system_clock,
};
use sea_orm::ConnectionTrait as _;
use sea_orm::EntityTrait as _;
use sea_orm::{DatabaseConnection, DbBackend, Statement, Value};
use serde_json::{Value as Json, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::support::{
    CapturedLog, Link, TOKEN, api, captured_and_plain, explain_job_execution, fail_link_stores,
    file_batch, file_batch_logged, file_for, file_for_with_token, fixed_settings, flaky_job,
    flaky_job_in, flaky_row, flaky_test, flaky_test_in, gh_settings, lines_with, link_of,
    link_table, mount_comment, mount_create, mount_patch, note_batch, requested_calls,
    requested_paths, stage_mid_request, stamp, stamp_link, unstopped,
};

#[tokio::test]
async fn no_token_is_a_silent_no_op() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    let settings = Settings::from_map(&std::collections::BTreeMap::new()).expect("the defaults");

    let filed = file_for_with_token(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &api(&server),
        None,
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(filed.linked.is_empty());
    assert_eq!(link_of(&db, EntityKind::Test, test).await.number, None);
    assert!(
        server
            .received_requests()
            .await
            .expect("a record")
            .is_empty(),
        "the row scores below the gate, so nothing is filed"
    );
}

#[tokio::test]
async fn a_flaky_test_is_filed_in_its_own_repo_with_its_evidence() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 7})),
    )
    .await;
    let settings = gh_settings(&[]);

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(filed.linked.into_iter().collect::<Vec<_>>(), vec![test]);
    let link = link_of(&db, EntityKind::Test, test).await;
    assert_eq!(link.number, Some(7));
    assert_eq!(link.filed, Some(true), "a filed link is FlakeRadar's own");
    assert!(!link.checked());
    assert!(!link.closed);

    let requests = server
        .received_requests()
        .await
        .expect("the stub records requests");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    let body: Json = serde_json::from_slice(&request.body).expect("the body is JSON");
    assert_eq!(
        body["title"],
        json!("[FlakeRadar] Flaky test: tests.test_cart::test_total")
    );
    assert_eq!(body["labels"], json!(["flakeradar"]));
    let body_text = body["body"].as_str().expect("a body").to_owned();
    for expected in [
        "FlakeRadar detected a flaky test: `tests.test_cart::test_total`",
        "- **Repo / project:** `acme/app` / `backend`",
        "- **Location:** `backend/tests/test_cart.py` line 12",
        "- **Permalink (last failing commit):** <https://github.com/acme/app/blob/abcdef1234567890/backend/tests/test_cart.py#L12>",
        "- **Flakiness score:** 0.50 (filed at ≥ 0.30)",
        "- **Proven flakes (same commit failed *and* passed):** 2",
        "- **Suite / classname:** `unit` / `tests.test_cart`",
        "- **Last failing commit:** `abcdef1234567890` on branch `main`",
        "pytest backend/tests/test_cart.py::test_total",
        "| failed | `abcdef1234` | main |",
        "Traceback (most recent call last):",
        "_Fingerprint: `25cdd150e8f4335ddfb17485d80e2defa6b56643`_",
    ] {
        assert!(
            body_text.contains(expected),
            "the body carries {expected:?}: {body_text}"
        );
    }
    let authorization = request
        .headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .expect("the request carries the token");
    assert_eq!(authorization, format!("Bearer {TOKEN}"));
    assert_eq!(
        request
            .headers
            .get("accept")
            .and_then(|value| value.to_str().ok()),
        Some("application/vnd.github+json")
    );
    assert_eq!(
        request
            .headers
            .get("x-github-api-version")
            .and_then(|value| value.to_str().ok()),
        Some("2022-11-28")
    );
    let user_agent = request
        .headers
        .get("user-agent")
        .and_then(|value| value.to_str().ok())
        .expect("GitHub requires a user agent");
    assert!(user_agent.starts_with("flakeradar/"), "{user_agent}");
}

#[tokio::test]
async fn an_issue_title_keeps_its_characters_without_markdown_escapes() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/app")
        .project("default")
        .create(&db)
        .await;
    let test = make_test_case(&project)
        .classname("tests.test_parser")
        .name("test_parse[case-1]<*>@example.com")
        .flakiness_score(0.5)
        .confirmed_flake_count(2)
        .create(&db)
        .await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 7})),
    )
    .await;
    file_for(
        db.connection(),
        EntityKind::Test,
        &[test.id],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    let requests = server
        .received_requests()
        .await
        .expect("the stub records requests");
    let body: Json = serde_json::from_slice(&requests[0].body).expect("the body is JSON");
    assert_eq!(
        body["title"],
        json!(
            "[FlakeRadar] Flaky test: tests.test_parser::test_parse[case-1]<*>@\u{200b}example.com"
        )
    );
}

/// A fixed clock standing at the fixture instant, wrapped the way `file_for` reads it.
fn fixture_clock() -> SharedClock {
    Arc::new(FixedClock::new(FIXTURE_INSTANT.fixed_offset()))
}

/// Closes a database pool on its own runtime, for a stub that runs synchronously.
fn close_pool(connection: DatabaseConnection) {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a current-thread runtime builds");
        runtime.block_on(async move {
            connection.close().await.expect("the pool closes");
        });
    })
    .join()
    .expect("the closing thread finishes");
}

/// Stages a flaky row of `kind` whose re-armed link remembers issue 12's close,
/// `days` before the fixture instant the fixed clock stands at.
async fn flaky_with_last_closed(kind: EntityKind, days: i64) -> (TestDb, i32) {
    let db = TestDb::new().await.expect("a test database");
    let id = match kind {
        EntityKind::Test => flaky_test(&db).await,
        EntityKind::Job => flaky_job(&db).await,
    };
    stamp_link(
        &db,
        kind,
        id,
        stamp().last_closed(12, FIXTURE_INSTANT.fixed_offset() - TimeDelta::days(days)),
    )
    .await;
    (db, id)
}

/// A row whose remembered close is inside the reopen window is reopened, not refiled.
async fn a_recently_closed_issue_is_reopened_not_refiled(kind: EntityKind) {
    let (db, id) = flaky_with_last_closed(kind, 10).await;
    let server = MockServer::start().await;
    mount_patch(
        &server,
        "acme/app",
        12,
        ResponseTemplate::new(200).set_body_json(json!({"number": 12, "state": "open"})),
    )
    .await;
    mount_comment(&server, "acme/app", 12, ResponseTemplate::new(201)).await;

    let filed = file_for(
        db.connection(),
        kind,
        &[id],
        &gh_settings(&[]),
        &api(&server),
        &fixture_clock(),
        &unstopped(),
    )
    .await;

    assert_eq!(
        filed.linked.into_iter().collect::<Vec<_>>(),
        vec![id],
        "the reopen is stored as FlakeRadar's own link"
    );
    assert_eq!(
        requested_calls(&server).await,
        vec![
            ("PATCH".to_owned(), "/repos/acme/app/issues/12".to_owned()),
            (
                "POST".to_owned(),
                "/repos/acme/app/issues/12/comments".to_owned()
            ),
        ],
        "the issue is reopened and commented, never refiled"
    );
    let requests = server
        .received_requests()
        .await
        .expect("the stub records requests");
    assert_eq!(requests.len(), 2, "one reopen PATCH and one comment");
    let patch_body: Json =
        serde_json::from_slice(&requests.first().expect("the PATCH is first").body)
            .expect("the body is JSON");
    assert_eq!(patch_body, json!({"state": "open"}), "the PATCH reopens");
    let comment_body: Json =
        serde_json::from_slice(&requests.get(1).expect("the comment is second").body)
            .expect("the body is JSON");
    assert_eq!(
        comment_body.get("body"),
        Some(&json!(github::REOPEN_COMMENT)),
        "the comment is the reopen comment"
    );
    let link = link_of(&db, kind, id).await;
    assert_eq!(link.number, Some(12), "the reopened issue is linked");
    assert_eq!(
        link.filed,
        Some(true),
        "a reopened link is FlakeRadar's own"
    );
    assert_eq!(
        link.last_closed_number, None,
        "storing the reopen clears the remembered close"
    );
    assert_eq!(link.last_closed_at, None, "the close time is cleared too");
    assert!(!link.checked(), "a reopened link is checked first");
    assert!(!link.closed, "a reopened link is open");
}

#[tokio::test]
async fn a_recently_closed_issue_is_reopened_not_refiled_for_a_test() {
    a_recently_closed_issue_is_reopened_not_refiled(EntityKind::Test).await;
}

#[tokio::test]
async fn a_recently_closed_issue_is_reopened_not_refiled_for_a_job() {
    a_recently_closed_issue_is_reopened_not_refiled(EntityKind::Job).await;
}

/// One refile scenario: the remembered close `days` before the fixture instant
/// is outside the reopen window (or the setting is off), so the row is filed a
/// fresh issue and nothing is patched.
async fn a_stale_or_disabled_reopen_refiles(kind: EntityKind, days: i64, settings: &Settings) {
    let (db, id) = flaky_with_last_closed(kind, days).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 40})),
    )
    .await;

    let filed = file_for(
        db.connection(),
        kind,
        &[id],
        settings,
        &api(&server),
        &fixture_clock(),
        &unstopped(),
    )
    .await;

    assert_eq!(
        filed.linked.into_iter().collect::<Vec<_>>(),
        vec![id],
        "the row is filed a fresh issue"
    );
    assert_eq!(
        requested_calls(&server).await,
        vec![("POST".to_owned(), "/repos/acme/app/issues".to_owned())],
        "no reopen PATCH is sent"
    );
    let link = link_of(&db, kind, id).await;
    assert_eq!(link.number, Some(40), "the fresh issue is linked");
    assert_eq!(link.filed, Some(true), "a filed link is FlakeRadar's own");
    assert_eq!(
        link.last_closed_number, None,
        "storing the filing clears the remembered close"
    );
    assert_eq!(link.last_closed_at, None, "the close time is cleared too");
}

#[tokio::test]
async fn a_link_closed_31_days_ago_is_refiled_not_reopened_for_a_test() {
    a_stale_or_disabled_reopen_refiles(EntityKind::Test, 31, &gh_settings(&[])).await;
}

#[tokio::test]
async fn a_link_closed_31_days_ago_is_refiled_not_reopened_for_a_job() {
    a_stale_or_disabled_reopen_refiles(EntityKind::Job, 31, &gh_settings(&[])).await;
}

/// A close at the fixture instant itself is inside any window the zero guard
/// would guard: if the `reopen_days == 0` early return were removed, the
/// zero-day window would still admit this close and the filer would PATCH
/// instead of refile, failing the `requested_calls` assertion below.
#[tokio::test]
async fn reopen_days_zero_refiles_instead_of_reopening_for_a_test() {
    a_stale_or_disabled_reopen_refiles(
        EntityKind::Test,
        0,
        &gh_settings(&[("FLAKERADAR_REOPEN_DAYS", "0")]),
    )
    .await;
}

#[tokio::test]
async fn reopen_days_zero_refiles_instead_of_reopening_for_a_job() {
    a_stale_or_disabled_reopen_refiles(
        EntityKind::Job,
        0,
        &gh_settings(&[("FLAKERADAR_REOPEN_DAYS", "0")]),
    )
    .await;
}

/// A reopen window wider than `TimeDelta` can represent reopens instead of
/// panicking: the setting is clamped to the widest window, which keeps every
/// remembered close.
async fn an_oversized_reopen_window_reopens_instead_of_panicking(kind: EntityKind) {
    let (db, id) = flaky_with_last_closed(kind, 10).await;
    let server = MockServer::start().await;
    mount_patch(
        &server,
        "acme/app",
        12,
        ResponseTemplate::new(200).set_body_json(json!({"number": 12, "state": "open"})),
    )
    .await;
    mount_comment(&server, "acme/app", 12, ResponseTemplate::new(201)).await;

    let filed = file_for(
        db.connection(),
        kind,
        &[id],
        &gh_settings(&[("FLAKERADAR_REOPEN_DAYS", "9223372036854775807")]),
        &api(&server),
        &fixture_clock(),
        &unstopped(),
    )
    .await;

    assert_eq!(
        filed.linked.into_iter().collect::<Vec<_>>(),
        vec![id],
        "the reopen is stored as FlakeRadar's own link"
    );
    assert_eq!(
        requested_calls(&server).await,
        vec![
            ("PATCH".to_owned(), "/repos/acme/app/issues/12".to_owned()),
            (
                "POST".to_owned(),
                "/repos/acme/app/issues/12/comments".to_owned()
            ),
        ],
        "the unrepresentable window reopens, never panics"
    );
}

#[tokio::test]
async fn an_oversized_reopen_window_reopens_instead_of_panicking_for_a_test() {
    an_oversized_reopen_window_reopens_instead_of_panicking(EntityKind::Test).await;
}

#[tokio::test]
async fn an_oversized_reopen_window_reopens_instead_of_panicking_for_a_job() {
    an_oversized_reopen_window_reopens_instead_of_panicking(EntityKind::Job).await;
}

/// A gone issue is refiled: the 404 re-arm falls through to the create.
async fn a_gone_issue_refiles_after_the_reopen_fails(kind: EntityKind, status: u16) {
    let (db, id) = flaky_with_last_closed(kind, 10).await;
    let server = MockServer::start().await;
    mount_patch(
        &server,
        "acme/app",
        12,
        ResponseTemplate::new(status).set_body_json(json!({"message": "Not Found"})),
    )
    .await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 40})),
    )
    .await;

    let (filed, logged) = CapturedLog::during_call(file_for(
        db.connection(),
        kind,
        &[id],
        &gh_settings(&[]),
        &api(&server),
        &fixture_clock(),
        &unstopped(),
    ))
    .await;

    assert_eq!(
        filed.linked.into_iter().collect::<Vec<_>>(),
        vec![id],
        "the fresh issue is filed and linked"
    );
    assert_eq!(
        requested_calls(&server).await,
        vec![
            ("PATCH".to_owned(), "/repos/acme/app/issues/12".to_owned()),
            ("POST".to_owned(), "/repos/acme/app/issues".to_owned()),
        ],
        "the failed reopen is followed by the create"
    );
    assert_eq!(
        link_of(&db, kind, id).await.number,
        Some(40),
        "the fresh issue's number is stored"
    );
    let gone = lines_with(&logged, "the issue to reopen is gone");
    assert_eq!(gone.len(), 1, "{logged}");
    assert!(
        gone.first()
            .is_some_and(|line| line.contains("filing a fresh issue")),
        "{logged}"
    );
    let filed_line = lines_with(&logged, "filed a Tracker issue");
    assert_eq!(filed_line.len(), 1, "{logged}");
}

#[tokio::test]
async fn a_404_reopen_files_a_fresh_issue_for_a_test() {
    a_gone_issue_refiles_after_the_reopen_fails(EntityKind::Test, 404).await;
}

#[tokio::test]
async fn a_404_reopen_files_a_fresh_issue_for_a_job() {
    a_gone_issue_refiles_after_the_reopen_fails(EntityKind::Job, 404).await;
}

/// A rate-limited reopen ends the batch with nothing stored.
async fn a_rate_limited_reopen_stops_the_batch(kind: EntityKind) {
    let (_, logged) = captured_and_plain(
        || async {
            let (db, id) = flaky_with_last_closed(kind, 10).await;
            let server = MockServer::start().await;
            mount_patch(
                &server,
                "acme/app",
                12,
                ResponseTemplate::new(429)
                    .insert_header("x-ratelimit-remaining", "0")
                    .set_body_json(json!({"message": "API rate limit exceeded"})),
            )
            .await;
            mount_create(
                &server,
                ResponseTemplate::new(201).set_body_json(json!({"number": 40})),
            )
            .await;
            let filed = file_for(
                db.connection(),
                kind,
                &[id],
                &gh_settings(&[]),
                &api(&server),
                &fixture_clock(),
                &unstopped(),
            )
            .await;
            let link = link_of(&db, kind, id).await;
            let calls = requested_calls(&server).await;
            (filed, link, calls)
        },
        |(filed, link, calls): &(github::BatchReport, Link, Vec<(String, String)>)| {
            assert!(
                filed.linked.is_empty(),
                "a rate-limited reopen stores nothing"
            );
            assert_eq!(
                filed.stopped,
                Some(github::BatchStop::RateLimited),
                "the batch ends as rate limited"
            );
            assert_eq!(
                calls,
                &vec![("PATCH".to_owned(), "/repos/acme/app/issues/12".to_owned())],
                "the rate limit stops the batch after the reopen"
            );
            assert_eq!(link.number, None, "no link is stored");
        },
    )
    .await;

    let limited = lines_with(&logged, "Tracker rate limit; stopping the filing batch");
    assert_eq!(limited.len(), 1, "{logged}");
    assert!(
        limited
            .first()
            .is_some_and(|line| line.contains("remaining")),
        "{logged}"
    );
}

#[tokio::test]
async fn a_429_reopen_stops_the_batch_with_nothing_stored_for_a_test() {
    a_rate_limited_reopen_stops_the_batch(EntityKind::Test).await;
}

#[tokio::test]
async fn a_429_reopen_stops_the_batch_with_nothing_stored_for_a_job() {
    a_rate_limited_reopen_stops_the_batch(EntityKind::Job).await;
}

/// A Repo the token may not reopen is skipped for that reason alone: the batch
/// carries no create and stores nothing, and the log says which Repo was skipped.
async fn a_denied_reopen_skips_that_repo(kind: EntityKind) {
    let (_, logged) = captured_and_plain(
        || async {
            let (db, id) = flaky_with_last_closed(kind, 10).await;
            let server = MockServer::start().await;
            mount_patch(
                &server,
                "acme/app",
                12,
                ResponseTemplate::new(403).set_body_json(json!({"message": "Forbidden"})),
            )
            .await;
            mount_create(
                &server,
                ResponseTemplate::new(201).set_body_json(json!({"number": 40})),
            )
            .await;
            let filed = file_for(
                db.connection(),
                kind,
                &[id],
                &gh_settings(&[]),
                &api(&server),
                &fixture_clock(),
                &unstopped(),
            )
            .await;
            let link = link_of(&db, kind, id).await;
            let calls = requested_calls(&server).await;
            (filed, link, calls)
        },
        |(filed, link, calls): &(github::BatchReport, Link, Vec<(String, String)>)| {
            assert!(
                filed.linked.is_empty(),
                "a Repo the reopen was denied for stores nothing"
            );
            assert!(
                filed.stopped.is_none(),
                "a skipped Repo does not end the batch"
            );
            assert_eq!(
                calls,
                &vec![("PATCH".to_owned(), "/repos/acme/app/issues/12".to_owned())],
                "the denied reopen is not followed by the create"
            );
            assert_eq!(link.number, None, "no link is stored");
        },
    )
    .await;

    let skipped = lines_with(&logged, "Tracker issue reopen skipped for this Repo");
    assert_eq!(skipped.len(), 1, "{logged}");
    assert!(
        skipped
            .first()
            .is_some_and(|line| line.contains("acme/app")),
        "{logged}"
    );
    assert!(
        skipped.first().is_some_and(|line| line.contains("403")),
        "{logged}"
    );
}

#[tokio::test]
async fn a_denied_reopen_skips_that_repo_for_a_test() {
    a_denied_reopen_skips_that_repo(EntityKind::Test).await;
}

#[tokio::test]
async fn a_denied_reopen_skips_that_repo_for_a_job() {
    a_denied_reopen_skips_that_repo(EntityKind::Job).await;
}

/// A reopen that fails for a reason that is neither denial nor rate limit costs
/// the row nothing: the batch goes on without a create and stores no link.
async fn a_reopen_that_fails_for_another_reason_costs_the_row_nothing(kind: EntityKind) {
    let (_, logged) = captured_and_plain(
        || async {
            let (db, id) = flaky_with_last_closed(kind, 10).await;
            let server = MockServer::start().await;
            mount_patch(
                &server,
                "acme/app",
                12,
                ResponseTemplate::new(500).set_body_json(json!({"message": "Server Error"})),
            )
            .await;
            mount_create(
                &server,
                ResponseTemplate::new(201).set_body_json(json!({"number": 40})),
            )
            .await;
            let filed = file_for(
                db.connection(),
                kind,
                &[id],
                &gh_settings(&[]),
                &api(&server),
                &fixture_clock(),
                &unstopped(),
            )
            .await;
            let link = link_of(&db, kind, id).await;
            let calls = requested_calls(&server).await;
            (filed, link, calls)
        },
        |(filed, link, calls): &(github::BatchReport, Link, Vec<(String, String)>)| {
            assert!(filed.linked.is_empty(), "a failed reopen stores nothing");
            assert!(
                filed.stopped.is_none(),
                "a failed row does not end the batch"
            );
            assert_eq!(
                calls,
                &vec![("PATCH".to_owned(), "/repos/acme/app/issues/12".to_owned())],
                "the failed reopen is not followed by the create"
            );
            assert_eq!(link.number, None, "no link is stored");
        },
    )
    .await;

    let failed_row = lines_with(&logged, "Tracker issue reopen failed");
    assert_eq!(failed_row.len(), 1, "{logged}");
    assert!(
        failed_row.first().is_some_and(|line| line.contains("500")),
        "{logged}"
    );
}

#[tokio::test]
async fn a_reopen_that_fails_for_another_reason_costs_the_row_nothing_for_a_test() {
    a_reopen_that_fails_for_another_reason_costs_the_row_nothing(EntityKind::Test).await;
}

#[tokio::test]
async fn a_reopen_that_fails_for_another_reason_costs_the_row_nothing_for_a_job() {
    a_reopen_that_fails_for_another_reason_costs_the_row_nothing(EntityKind::Job).await;
}

/// A reopen comment that fails costs nothing: the issue is open again and the
/// link is stored, and the log says the comment was the only casualty.
async fn a_failed_reopen_comment_leaves_the_reopen_standing(kind: EntityKind) {
    let (_, logged) = captured_and_plain(
        || async {
            let (db, id) = flaky_with_last_closed(kind, 10).await;
            let server = MockServer::start().await;
            mount_patch(
                &server,
                "acme/app",
                12,
                ResponseTemplate::new(200).set_body_json(json!({"number": 12, "state": "open"})),
            )
            .await;
            mount_comment(&server, "acme/app", 12, ResponseTemplate::new(500)).await;
            let filed = file_for(
                db.connection(),
                kind,
                &[id],
                &gh_settings(&[]),
                &api(&server),
                &fixture_clock(),
                &unstopped(),
            )
            .await;
            let link = link_of(&db, kind, id).await;
            let calls = requested_calls(&server).await;
            (filed, link, calls, id)
        },
        |(filed, link, calls, id): &(github::BatchReport, Link, Vec<(String, String)>, i32)| {
            assert_eq!(
                filed.linked.iter().copied().collect::<Vec<_>>(),
                vec![*id],
                "the reopen is linked even though its comment failed"
            );
            assert_eq!(link.number, Some(12), "the reopened issue is linked");
            assert_eq!(
                calls,
                &vec![
                    ("PATCH".to_owned(), "/repos/acme/app/issues/12".to_owned()),
                    (
                        "POST".to_owned(),
                        "/repos/acme/app/issues/12/comments".to_owned()
                    ),
                ],
                "the reopen is patched and its comment posted"
            );
        },
    )
    .await;

    let comment_failed = lines_with(&logged, "the reopen comment failed");
    assert_eq!(comment_failed.len(), 1, "{logged}");
    assert!(
        comment_failed
            .first()
            .is_some_and(|line| line.contains("the reopen and its link stand")),
        "{logged}"
    );
    assert!(
        !logged.contains("Tracker issue reopen failed"),
        "the reopen itself answered 200: {logged}"
    );
    let reopened = lines_with(&logged, "reopened a Tracker issue");
    assert_eq!(reopened.len(), 1, "{logged}");
}

#[tokio::test]
async fn a_failed_reopen_comment_leaves_the_reopen_standing_for_a_test() {
    a_failed_reopen_comment_leaves_the_reopen_standing(EntityKind::Test).await;
}

#[tokio::test]
async fn a_failed_reopen_comment_leaves_the_reopen_standing_for_a_job() {
    a_failed_reopen_comment_leaves_the_reopen_standing(EntityKind::Job).await;
}

/// A row deleted while reopening leaves the freshly reopened issue open: the
/// store affects no row, the batch goes on, and the log says what happened.
async fn a_row_deleted_while_reopening_leaves_the_issue_open(kind: EntityKind) {
    let (_, logged) = captured_and_plain(
        || async {
            let (db, id) = flaky_with_last_closed(kind, 10).await;
            let server = MockServer::start().await;
            mount_patch(
                &server,
                "acme/app",
                12,
                ResponseTemplate::new(200).set_body_json(json!({"number": 12, "state": "open"})),
            )
            .await;
            mount_comment(&server, "acme/app", 12, ResponseTemplate::new(201)).await;
            // The admin delete wins the race: a trigger that suppresses the row's UPDATE
            // makes the link store affect no row, which is what a vanished row behaves as.
            vanish_on_update(&db, link_table(kind), id).await;
            let filed = file_for(
                db.connection(),
                kind,
                &[id],
                &gh_settings(&[]),
                &api(&server),
                &fixture_clock(),
                &unstopped(),
            )
            .await;
            let link = link_of(&db, kind, id).await;
            let calls = requested_calls(&server).await;
            (filed, link, calls)
        },
        |(filed, link, calls): &(github::BatchReport, Link, Vec<(String, String)>)| {
            assert!(filed.linked.is_empty(), "a vanished row is not a link");
            assert!(
                filed.stopped.is_none(),
                "a vanished row does not end the batch"
            );
            assert_eq!(
                calls,
                &vec![
                    ("PATCH".to_owned(), "/repos/acme/app/issues/12".to_owned()),
                    (
                        "POST".to_owned(),
                        "/repos/acme/app/issues/12/comments".to_owned()
                    ),
                ],
                "the issue is reopened and commented before the store learns the row is gone"
            );
            assert_eq!(link.number, None, "the vanished row stores no link");
        },
    )
    .await;

    let row_gone = lines_with(&logged, "row deleted (admin delete) while reopening");
    assert_eq!(row_gone.len(), 1, "{logged}");
    assert!(
        row_gone
            .first()
            .is_some_and(|line| line.contains("left the issue open")),
        "{logged}"
    );
}

#[tokio::test]
async fn a_row_deleted_while_reopening_leaves_the_issue_open_for_a_test() {
    a_row_deleted_while_reopening_leaves_the_issue_open(EntityKind::Test).await;
}

#[tokio::test]
async fn a_row_deleted_while_reopening_leaves_the_issue_open_for_a_job() {
    a_row_deleted_while_reopening_leaves_the_issue_open(EntityKind::Job).await;
}

/// A reopen whose link cannot be stored ends the batch: the issue stays open and
/// the log says the store, not GitHub, is what failed.
async fn a_reopen_store_failure_stops_the_batch(kind: EntityKind) {
    let (_, logged) = captured_and_plain(
        || async {
            let (db, id) = flaky_with_last_closed(kind, 10).await;
            let server = MockServer::start().await;
            mount_patch(
                &server,
                "acme/app",
                12,
                ResponseTemplate::new(200).set_body_json(json!({"number": 12, "state": "open"})),
            )
            .await;
            mount_comment(&server, "acme/app", 12, ResponseTemplate::new(201)).await;
            fail_link_stores(&db, link_table(kind)).await;
            let filed = file_for(
                db.connection(),
                kind,
                &[id],
                &gh_settings(&[]),
                &api(&server),
                &fixture_clock(),
                &unstopped(),
            )
            .await;
            let link = link_of(&db, kind, id).await;
            let calls = requested_calls(&server).await;
            (filed, link, calls)
        },
        |(filed, link, calls): &(github::BatchReport, Link, Vec<(String, String)>)| {
            assert!(filed.linked.is_empty(), "a failed store links nothing");
            assert_eq!(
                filed.stopped,
                Some(github::BatchStop::StoreFailed),
                "the batch reports why it ended"
            );
            assert_eq!(
                calls,
                &vec![
                    ("PATCH".to_owned(), "/repos/acme/app/issues/12".to_owned()),
                    (
                        "POST".to_owned(),
                        "/repos/acme/app/issues/12/comments".to_owned()
                    ),
                ],
                "the reopen comment is posted before the store is reached"
            );
            assert_eq!(link.number, None, "no link is stored");
        },
    )
    .await;

    let failed_store = lines_with(&logged, "could not store its link");
    assert_eq!(failed_store.len(), 1, "{logged}");
    assert!(
        failed_store
            .first()
            .is_some_and(|line| line.contains("acme/app")),
        "{logged}"
    );
    assert!(
        failed_store
            .first()
            .is_some_and(|line| line.contains("number=12")),
        "{logged}"
    );
}

#[tokio::test]
async fn a_reopen_store_failure_stops_the_batch_for_a_test() {
    a_reopen_store_failure_stops_the_batch(EntityKind::Test).await;
}

#[tokio::test]
async fn a_reopen_store_failure_stops_the_batch_for_a_job() {
    a_reopen_store_failure_stops_the_batch(EntityKind::Job).await;
}

/// A remembered close the filer cannot read costs only the reopen: the row files
/// a fresh issue, and that link's store failing ends the batch.
#[tokio::test]
async fn a_last_closed_read_that_fails_files_fresh_and_the_store_stops_the_batch() {
    let (_, logged) = captured_and_plain(
        || async {
            let (db, id) = flaky_with_last_closed(EntityKind::Test, 10).await;
            // The read of the remembered closes is what fails: the columns it selects
            // are gone, which is what a schema drift the server does not know behaves as.
            db.connection()
                .execute_unprepared("ALTER TABLE issue_links DROP COLUMN closed_at CASCADE")
                .await
                .expect("the close column is dropped");
            let server = MockServer::start().await;
            mount_create(
                &server,
                ResponseTemplate::new(201).set_body_json(json!({"number": 40})),
            )
            .await;
            let filed = file_for(
                db.connection(),
                EntityKind::Test,
                &[id],
                &gh_settings(&[]),
                &api(&server),
                &fixture_clock(),
                &unstopped(),
            )
            .await;
            let calls = requested_calls(&server).await;
            let state = db
                .connection()
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "SELECT state FROM issue_links WHERE test_case_id = $1".to_owned(),
                    [Value::from(id)],
                ))
                .await
                .expect("the link row reads")
                .map(|row| row.try_get::<String>("", "state").expect("a state"));
            (filed, calls, state)
        },
        |(filed, calls, state): &(github::BatchReport, Vec<(String, String)>, Option<String>)| {
            assert!(filed.linked.is_empty(), "a failed store links nothing");
            assert_eq!(
                filed.stopped,
                Some(github::BatchStop::StoreFailed),
                "the batch reports why it ended"
            );
            assert_eq!(
                calls,
                &vec![("POST".to_owned(), "/repos/acme/app/issues".to_owned())],
                "the failed read costs only the reopen; the create still runs"
            );
            assert_eq!(
                state.as_deref(),
                Some("closed"),
                "the fresh issue is not linked"
            );
        },
    )
    .await;

    let unreadable = lines_with(&logged, "could not read the closes a re-arm remembered");
    assert_eq!(unreadable.len(), 1, "{logged}");
    assert!(
        unreadable
            .first()
            .is_some_and(|line| line.contains("entity=\"test\"")),
        "{logged}"
    );
}

/// A GitHub nothing answers ends the batch at the reopen, with nothing stored.
#[tokio::test]
async fn a_network_error_at_the_reopen_stops_the_batch_and_stores_nothing() {
    let (_, logged) = captured_and_plain(
        || async {
            let (db, id) = flaky_with_last_closed(EntityKind::Test, 10).await;
            // Nothing listens on this port.
            let api = "http://127.0.0.1:1".to_owned();
            let filed = file_for(
                db.connection(),
                EntityKind::Test,
                &[id],
                &gh_settings(&[]),
                &api,
                &fixture_clock(),
                &unstopped(),
            )
            .await;
            let link = link_of(&db, EntityKind::Test, id).await;
            (filed, link)
        },
        |(filed, link): &(github::BatchReport, Link)| {
            assert!(filed.linked.is_empty());
            assert_eq!(
                filed.stopped,
                Some(github::BatchStop::Unreachable),
                "the batch reports that nothing answered"
            );
            assert_eq!(link.number, None, "no link is stored");
        },
    )
    .await;

    let unreachable = lines_with(&logged, "Tracker unreachable, skipping issue filing");
    assert_eq!(unreachable.len(), 1, "{logged}");
    assert!(
        unreachable
            .first()
            .is_some_and(|line| line.contains("entity=\"test\"")),
        "{logged}"
    );
}

#[tokio::test]
async fn a_test_below_the_score_gate_is_not_filed() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 7})),
    )
    .await;
    let settings = gh_settings(&[("FLAKERADAR_ISSUE_MIN_SCORE", "0.9")]);

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(filed.linked.is_empty());
    assert!(
        server
            .received_requests()
            .await
            .expect("a record")
            .is_empty()
    );
}

#[tokio::test]
async fn the_proven_flake_gate_and_the_failure_gate_each_withhold_a_filing() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 7})),
    )
    .await;

    let flakes = gh_settings(&[("FLAKERADAR_ISSUE_MIN_PROVEN_FLAKES", "3")]);
    assert!(
        file_for(
            db.connection(),
            EntityKind::Test,
            &[test],
            &flakes,
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .is_empty()
    );
    let failures = gh_settings(&[("FLAKERADAR_ISSUE_MIN_FAILURES", "2")]);
    assert!(
        file_for(
            db.connection(),
            EntityKind::Test,
            &[test],
            &failures,
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .is_empty()
    );
    // One failure in the window meets a gate of one.
    let one = gh_settings(&[("FLAKERADAR_ISSUE_MIN_FAILURES", "1")]);
    assert_eq!(
        file_for(
            db.connection(),
            EntityKind::Test,
            &[test],
            &one,
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .len(),
        1
    );
}

#[tokio::test]
async fn a_link_a_human_made_is_never_refiled() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    stamp_link(
        &db,
        EntityKind::Test,
        test,
        stamp().number_filed_elsewhere(12).checked(),
    )
    .await;
    let server = MockServer::start().await;
    let settings = gh_settings(&[]);

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(
        filed.linked.is_empty(),
        "a row that carries a number is already linked"
    );
    assert!(
        server
            .received_requests()
            .await
            .expect("a record")
            .is_empty()
    );
}

/// Acknowledges one Test or Job until `until`, as the acknowledge route would.
async fn acknowledge(db: &TestDb, table: &str, id: i32, until: DateTime<FixedOffset>) {
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!("UPDATE {table} SET acknowledged_until = $2 WHERE id = $1"),
            [Value::from(id), Value::from(until)],
        ))
        .await
        .expect("the acknowledgement writes");
}

#[tokio::test]
async fn an_acknowledged_row_is_never_filed() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let job = flaky_job(&db).await;
    let until = (FIXTURE_INSTANT + TimeDelta::days(7)).fixed_offset();
    acknowledge(&db, "test_cases", test, until).await;
    acknowledge(&db, "jobs", job, until).await;
    let server = MockServer::start().await;
    let settings = gh_settings(&[]);
    let clock: SharedClock = Arc::new(FixedClock::new(FIXTURE_INSTANT.fixed_offset()));

    for (kind, ids, table, id) in [
        (EntityKind::Test, vec![test], "test_cases", test),
        (EntityKind::Job, vec![job], "jobs", job),
    ] {
        let filed = file_for(
            db.connection(),
            kind,
            &ids,
            &settings,
            &api(&server),
            &clock,
            &unstopped(),
        )
        .await;
        assert!(
            filed.linked.is_empty(),
            "an acknowledged row in {table} is no filing candidate"
        );
        assert_eq!(link_of(&db, kind, id).await.number, None);
    }
    assert!(
        server
            .received_requests()
            .await
            .expect("a record")
            .is_empty(),
        "an acknowledged row sends nothing to GitHub"
    );
}

#[tokio::test]
async fn a_lapsed_acknowledgement_files_again() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    acknowledge(
        &db,
        "test_cases",
        test,
        (FIXTURE_INSTANT - TimeDelta::days(1)).fixed_offset(),
    )
    .await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 5})),
    )
    .await;
    let settings = gh_settings(&[]);
    let clock: SharedClock = Arc::new(FixedClock::new(FIXTURE_INSTANT.fixed_offset()));

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &api(&server),
        &clock,
        &unstopped(),
    )
    .await;
    assert_eq!(filed.linked.into_iter().collect::<Vec<_>>(), vec![test]);
    assert_eq!(
        link_of(&db, EntityKind::Test, test).await.number,
        Some(5),
        "a row whose acknowledgement ended files like any other"
    );
}

#[tokio::test]
async fn a_row_at_the_fixed_note_streak_has_no_live_flake_to_file() {
    let db = TestDb::new().await.expect("a test database");
    let at_streak = flaky_test(&db).await;
    let below = flaky_test_in(&db, "acme/app", "p2", "below").await;
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE test_cases SET clean_streak = 3 WHERE id = $1",
            [Value::from(at_streak)],
        ))
        .await
        .expect("the streak writes");
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 101})),
    )
    .await;
    let settings = fixed_settings(&[]);

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[at_streak, below],
        &settings,
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(
        filed.linked.into_iter().collect::<Vec<_>>(),
        vec![below],
        "a row whose fix holds answers with a note, not an Issue"
    );
    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/app/issues"]
    );
    assert_eq!(
        link_of(&db, EntityKind::Test, at_streak).await.number,
        None,
        "no Issue to comment the fix on"
    );
    assert_eq!(
        link_of(&db, EntityKind::Test, below).await.number,
        Some(101)
    );
}

#[tokio::test]
async fn a_rate_limit_stops_the_batch_without_storing_anything() {
    let db = TestDb::new().await.expect("a test database");
    let first = flaky_test(&db).await;
    let project = flakeradar_db::entities::projects::Entity::find_by_id(1)
        .one(db.connection())
        .await
        .expect("the Project reads")
        .expect("the Project exists");
    let second = make_test_case(&project)
        .name("test_second")
        .flakiness_score(0.5)
        .create(&db)
        .await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(403)
            .insert_header("x-ratelimit-remaining", "0")
            .set_body_json(json!({"message": "API rate limit exceeded"})),
    )
    .await;

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[first, second.id],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(filed.linked.is_empty());
    assert_eq!(
        server.received_requests().await.expect("a record").len(),
        1,
        "a rate limit stops the batch after the first attempt"
    );
    assert_eq!(link_of(&db, EntityKind::Test, first).await.number, None);
}

#[tokio::test]
async fn a_permission_403_skips_that_repo_and_files_the_other_one() {
    let db = TestDb::new().await.expect("a test database");
    let denied = flaky_test(&db).await;
    let other_project = make_project()
        .repo("other/repo")
        .project("default")
        .create(&db)
        .await;
    let allowed = make_test_case(&other_project)
        .name("test_other")
        .flakiness_score(0.5)
        .create(&db)
        .await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(
            ResponseTemplate::new(403).set_body_json(json!({"message": "Resource not accessible"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/other/repo/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 9})))
        .mount(&server)
        .await;

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[denied, allowed.id],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(
        filed.linked.into_iter().collect::<Vec<_>>(),
        vec![allowed.id]
    );
    assert_eq!(link_of(&db, EntityKind::Test, denied).await.number, None);
}

/// A bad-credentials 401 is Repo-scoped for filing, like a permission 403.
///
/// The token is refused for every Repo the same way, so a second candidate in that
/// Repo is never posted to.
#[tokio::test]
async fn a_bad_credentials_401_skips_that_repo_and_files_the_other_one() {
    let db = TestDb::new().await.expect("a test database");
    let first = flaky_test_in(&db, "acme/app", "p1", "a1").await;
    let second = flaky_test_in(&db, "acme/app", "p2", "a2").await;
    let allowed = flaky_test_in(&db, "other/repo", "default", "b").await;
    let server = MockServer::start().await;
    // Exactly one POST to the refused Repo: the second candidate is skipped, not
    // tried and failed again.
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(json!({"message": "Bad credentials"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/other/repo/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 9})))
        .mount(&server)
        .await;

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[first, second, allowed],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(filed.linked.into_iter().collect::<Vec<_>>(), vec![allowed]);
    assert_eq!(link_of(&db, EntityKind::Test, first).await.number, None);
    assert_eq!(link_of(&db, EntityKind::Test, second).await.number, None);
}

#[tokio::test]
async fn issues_disabled_skips_the_rest_of_that_repo() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    mount_create(&server, ResponseTemplate::new(410)).await;

    assert!(
        file_for(
            db.connection(),
            EntityKind::Test,
            &[test],
            &gh_settings(&[]),
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .is_empty()
    );
    assert_eq!(link_of(&db, EntityKind::Test, test).await.number, None);
}

#[tokio::test]
async fn a_201_without_a_number_stores_no_link() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_string("not json"),
    )
    .await;

    assert!(
        file_for(
            db.connection(),
            EntityKind::Test,
            &[test],
            &gh_settings(&[]),
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .is_empty()
    );
    assert_eq!(link_of(&db, EntityKind::Test, test).await.number, None);
}

#[tokio::test]
async fn a_row_deleted_while_filing_closes_the_issue_it_just_created() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 7})),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues/7/comments"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/repos/acme/app/issues/7"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    // The admin delete wins the race: by the time the filer stores its number the
    // row it selected no longer takes the write, so the UPDATE affects no row. A
    // trigger that suppresses the update is how the loser's statement behaves.
    vanish_on_update(&db, "test_cases", test).await;

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(filed.linked.is_empty(), "a vanished row is not a link");
    assert_eq!(
        requested_paths(&server).await,
        vec![
            "/repos/acme/app/issues",
            "/repos/acme/app/issues/7/comments",
            "/repos/acme/app/issues/7",
        ],
        "the new issue is commented on, then closed"
    );
}

#[tokio::test]
async fn a_store_failure_leaves_the_issue_open_and_stops_the_batch() {
    let db = TestDb::new().await.expect("a test database");
    let first = flaky_test_in(&db, "acme/app", "p1", "one").await;
    let second = flaky_test_in(&db, "acme/app", "p2", "two").await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 7})),
    )
    .await;
    // The store itself fails: a trigger that raises is what a broken write does, and
    // a savepoint cannot save a statement the server refuses.
    fail_link_stores(&db, "test_cases").await;

    let (filed, logged) = CapturedLog::during_call(file_for(
        db.connection(),
        EntityKind::Test,
        &[first, second],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    ))
    .await;
    assert!(filed.linked.is_empty(), "a failed store links nothing");
    assert_eq!(
        filed.stopped,
        Some(github::BatchStop::StoreFailed),
        "the batch reports why it ended"
    );
    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/app/issues"],
        "the issue that was created stays open: no comment and no close"
    );
    assert_eq!(link_of(&db, EntityKind::Test, first).await.number, None);
    assert_eq!(link_of(&db, EntityKind::Test, second).await.number, None);
    let errors = lines_with(&logged, "could not store its link");
    assert_eq!(errors.len(), 1, "{logged}");
    assert!(errors[0].contains("acme/app"), "{logged}");
    assert!(errors[0].contains('7'), "{logged}");
}

#[tokio::test]
async fn a_network_error_stops_the_batch_and_stores_nothing() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    // Nothing listens on this port.
    let api = "http://127.0.0.1:1".to_owned();

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &gh_settings(&[]),
        &api,
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(filed.linked.is_empty());
    assert_eq!(
        filed.stopped,
        Some(github::BatchStop::Unreachable),
        "the batch reports that nothing answered"
    );
    assert_eq!(link_of(&db, EntityKind::Test, test).await.number, None);
}

#[tokio::test]
async fn the_configured_label_is_used() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 7})),
    )
    .await;
    let settings = gh_settings(&[]);
    let tracker_id = flakeradar_test_support::ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let _ = flakeradar_db::trackers::update_tracker(
        db.connection(),
        tracker_id,
        &flakeradar_db::trackers::TrackerPatch {
            issue_label: Some("flaky-test".to_owned()),
            ..flakeradar_db::trackers::TrackerPatch::default()
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the label updates")
    .expect("the Tracker exists");

    file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &settings,
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    let requests = server.received_requests().await.expect("a record");
    let body: Json = serde_json::from_slice(&requests[0].body).expect("the body is JSON");
    assert_eq!(body["labels"], json!(["flaky-test"]));
}

#[tokio::test]
async fn a_flaky_job_is_filed_with_its_pipeline_and_unexplained_failures() {
    let db = TestDb::new().await.expect("a test database");
    let job = flaky_job(&db).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 8})),
    )
    .await;

    let filed = file_for(
        db.connection(),
        EntityKind::Job,
        &[job],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(filed.linked.into_iter().collect::<Vec<_>>(), vec![job]);
    let requests = server.received_requests().await.expect("a record");
    let body: Json = serde_json::from_slice(&requests[0].body).expect("the body is JSON");
    assert_eq!(
        body["title"],
        json!("[FlakeRadar] Flaky CI job: .github/workflows/ci.yml / unit")
    );
    let text = body["body"].as_str().expect("a body");
    assert!(
        text.contains("FlakeRadar detected a flaky CI job: `.github/workflows/ci.yml` / `unit`"),
        "{text}"
    );
    assert!(text.contains("- **Unexplained failures:** 1"), "{text}");
    assert!(text.contains("- **Explained by tests:** 0"), "{text}");
    assert!(text.contains("- **Job:** `unit`"), "{text}");
    assert!(
        text.contains("| Outcome | Commit | Branch | Attempt | Runner | Job |"),
        "{text}"
    );
    assert_eq!(link_of(&db, EntityKind::Job, job).await.number, Some(8));
    assert_eq!(link_of(&db, EntityKind::Job, job).await.filed, Some(true));
}

#[tokio::test]
async fn a_job_of_another_provider_is_filed() {
    let db = TestDb::new().await.expect("a test database");
    let pipeline = make_pipeline()
        .repo("acme/app")
        .provider("gitlab")
        .name(".gitlab-ci.yml")
        .create(&db)
        .await;
    let job = make_job(&pipeline).flakiness_score(0.9).create(&db).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 41})),
    )
    .await;

    let filed = file_for(
        db.connection(),
        EntityKind::Job,
        &[job.id],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(filed.linked.into_iter().collect::<Vec<_>>(), vec![job.id]);
    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/app/issues"],
        "a Job of another CI provider files through the Repo's Tracker"
    );
    assert_eq!(link_of(&db, EntityKind::Job, job.id).await.number, Some(41));
}

/// A filing and a note batch whose candidate read fails: both report an empty
/// batch rather than raising, for one entity kind.
///
/// The tables go away, so the failure is the driver's and no `Api` call is made.
async fn unreadable_candidate_scenario(kind: EntityKind) {
    let db = TestDb::new().await.expect("a test database");
    let row = flaky_row(&db, kind, "acme/app", "dropped").await;
    db.connection()
        .execute_unprepared("DROP TABLE test_cases, jobs CASCADE")
        .await
        .expect("the tables are dropped");
    let api = "http://127.0.0.1:1".to_owned();

    let settings = gh_settings(&[]);
    let fired = match kind {
        EntityKind::Test => {
            file_for(
                db.connection(),
                EntityKind::Test,
                &[row],
                &settings,
                &api,
                &system_clock(),
                &unstopped(),
            )
            .await
        }
        EntityKind::Job => {
            file_for(
                db.connection(),
                EntityKind::Job,
                &[row],
                &settings,
                &api,
                &system_clock(),
                &unstopped(),
            )
            .await
        }
    };
    assert!(
        fired.linked.is_empty(),
        "a batch it could not read files nothing"
    );

    // The note step reads the same tables and answers the same way.
    let noted = note_batch(kind, &db, &[row], &api).await;
    assert_eq!(noted, github::BatchReport::default(), "and notes nothing");
}

#[tokio::test]
async fn a_failed_test_candidate_read_reports_an_empty_batch() {
    unreadable_candidate_scenario(EntityKind::Test).await;
}

#[tokio::test]
async fn a_failed_job_candidate_read_reports_an_empty_batch() {
    unreadable_candidate_scenario(EntityKind::Job).await;
}

#[tokio::test]
async fn a_test_whose_executions_cannot_be_read_is_still_filed_without_them() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    db.connection()
        .execute_unprepared("DROP TABLE test_executions CASCADE")
        .await
        .expect("the table is dropped");
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 7})),
    )
    .await;

    let fired = file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;

    assert_eq!(fired.linked.len(), 1, "the Test is filed");
    assert_eq!(link_of(&db, EntityKind::Test, test).await.number, Some(7));
}

#[tokio::test]
async fn the_filing_gate_reads_the_configured_minimums() {
    let settings = fixed_settings(&[("FLAKERADAR_ISSUE_MIN_SCORE", "0.75")]);
    let gate = flakeradar::trackers::filing::filing_gate(&settings);
    assert!((gate.min_score - 0.75).abs() < f64::EPSILON);
    assert_eq!(gate.fixed_streak, Some(3));

    let off = flakeradar::trackers::filing::filing_gate(&gh_settings(&[]));
    assert_eq!(off.fixed_streak, None, "0 disables the fixed-note signal");
}

/// Drops one row's link, as an unlink would.
async fn unlink(db: &TestDb, kind: EntityKind, id: i32) {
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!(
                "DELETE FROM issue_links WHERE {} = $1",
                if link_table(kind) == "test_cases" {
                    "test_case_id"
                } else {
                    "job_id"
                }
            ),
            [Value::from(id)],
        ))
        .await
        .expect("the unlink writes");
}

#[tokio::test]
async fn a_linked_row_and_a_calm_row_are_both_left_alone() {
    let db = TestDb::new().await.expect("a test database");
    let filed = flaky_test_in(&db, "acme/app", "p1", "filed").await;
    stamp_link(&db, EntityKind::Test, filed, stamp().number(5)).await;
    let calm = flaky_test_in(&db, "acme/other", "p2", "calm").await;
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE test_cases SET flakiness_score = 0.1 WHERE id = $1",
            [Value::from(calm)],
        ))
        .await
        .expect("the score writes");
    let server = MockServer::start().await;

    let filed_ids = file_for(
        db.connection(),
        EntityKind::Test,
        &[filed, calm],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(filed_ids.linked.is_empty());
    assert!(
        server
            .received_requests()
            .await
            .expect("a record")
            .is_empty()
    );
}

#[tokio::test]
async fn a_kept_not_planned_link_is_never_refiled() {
    let db = TestDb::new().await.expect("a test database");
    let wont_fix = flaky_test_in(&db, "acme/app", "backend", "wont_fix").await;
    stamp_link(
        &db,
        EntityKind::Test,
        wont_fix,
        stamp().number(11).checked().closed(),
    )
    .await;
    let server = MockServer::start().await;

    assert!(
        file_for(
            db.connection(),
            EntityKind::Test,
            &[wont_fix],
            &gh_settings(&[]),
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .is_empty()
    );
    assert!(
        server
            .received_requests()
            .await
            .expect("a record")
            .is_empty(),
        "a kept link is still the dedupe"
    );
    let link = link_of(&db, EntityKind::Test, wont_fix).await;
    assert_eq!(link.number, Some(11));
    assert_eq!(link.filed, Some(true));
    assert!(link.closed);
}

/// The rate-limit refusal, as a stub answer: a 403 that says the quota is spent.
fn rate_limited() -> ResponseTemplate {
    ResponseTemplate::new(403)
        .insert_header("x-ratelimit-remaining", "0")
        .set_body_json(json!({"message": "API rate limit exceeded"}))
}

/// Two Repos in one batch, the first refused in a way that ends the run: exactly
/// one `POST` goes out and neither row is stored.
///
/// One function holds the scenario and each entity has its own test, so a fault in
/// one half cannot hide behind the other and a failure names its entity.
async fn one_request_per_run(kind: EntityKind, answer: ResponseTemplate, why: &str) {
    let db = TestDb::new().await.expect("a test database");
    let first = flaky_row(&db, kind, "acme/a", "a").await;
    let second = flaky_row(&db, kind, "acme/b", "b").await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(answer)
        .mount(&server)
        .await;

    file_batch(kind, &db, &[first, second], &server).await;

    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/a/issues"],
        "the {kind:?} batch ended at its {why} instead of trying the second Repo"
    );
    assert_eq!(
        link_of(&db, kind, first).await.number,
        None,
        "the refused row stores no link"
    );
    assert_eq!(
        link_of(&db, kind, second).await.number,
        None,
        "the row the run never reached stores no link"
    );
}

#[tokio::test]
async fn a_rate_limit_stops_the_test_batch() {
    one_request_per_run(EntityKind::Test, rate_limited(), "rate limit").await;
}

#[tokio::test]
async fn a_rate_limit_stops_the_job_batch() {
    one_request_per_run(EntityKind::Job, rate_limited(), "rate limit").await;
}

#[tokio::test]
async fn a_429_stops_the_test_batch() {
    one_request_per_run(EntityKind::Test, ResponseTemplate::new(429), "429").await;
}

#[tokio::test]
async fn a_429_stops_the_job_batch() {
    one_request_per_run(EntityKind::Job, ResponseTemplate::new(429), "429").await;
}

/// A body past the 300 characters the log keeps, as GitHub might send one.
fn long_denial_body() -> String {
    let detail = format!(
        "Resource not accessible by personal access token{}",
        "x".repeat(400)
    );
    serde_json::to_string(&json!({ "message": detail })).expect("a JSON body")
}

/// Two rows in a denied Repo and one in an allowed Repo: the run skips the denied
/// Repo for the rest of its rows, files the allowed one, and stores no link.
async fn denied_repo_scenario(kind: EntityKind) {
    let db = TestDb::new().await.expect("a test database");
    let a1 = flaky_row(&db, kind, "acme/a", "a1").await;
    let a2 = flaky_row(&db, kind, "acme/a", "a2").await;
    let b = flaky_row(&db, kind, "acme/b", "b").await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/a/issues"))
        .respond_with(ResponseTemplate::new(403).set_body_string(long_denial_body()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/b/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 88})))
        .mount(&server)
        .await;

    let report = file_batch_logged(kind, &db, &[a1, a2, b], &server).await.0;

    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/a/issues", "/repos/acme/b/issues"],
        "the second row of the denied Repo is never retried"
    );
    assert_eq!(
        link_of(&db, kind, a1).await.number,
        None,
        "the denied row stores no link"
    );
    assert_eq!(
        link_of(&db, kind, a2).await.number,
        None,
        "the row skipped with it stores no link either"
    );
    assert_eq!(
        link_of(&db, kind, b).await.number,
        Some(88),
        "the other Repo is filed"
    );
    assert_eq!(
        report.skipped,
        std::collections::BTreeSet::from(["acme/a".to_owned()]),
        "the denied Repo is the one the batch skipped"
    );
}

#[tokio::test]
async fn a_permission_403_costs_only_the_denied_test_repo() {
    denied_repo_scenario(EntityKind::Test).await;
}

#[tokio::test]
async fn a_permission_403_costs_only_the_denied_job_repo() {
    denied_repo_scenario(EntityKind::Job).await;
}

#[tokio::test]
async fn a_denied_repos_long_message_is_logged_up_to_three_hundred_characters() {
    // The cap on a logged message is this project's own logging rule, so it is a
    // test of the event rather than of the filing policy: no returned value carries
    // the hundred long tail.
    let db = TestDb::new().await.expect("a test database");
    let a1 = flaky_test_in(&db, "acme/a", "a1", "a1").await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(403).set_body_json(json!({"message": "d".repeat(1000)})),
        )
        .mount(&server)
        .await;

    let logged = Box::pin(CapturedLog::during(file_batch(
        EntityKind::Test,
        &db,
        &[a1],
        &server,
    )))
    .await;

    let warnings = lines_with(&logged, "skipped for this Repo");
    assert_eq!(warnings.len(), 1, "{logged}");
    assert!(warnings[0].contains("403"), "{logged}");
    assert!(
        !warnings[0].contains(&"d".repeat(301)),
        "the long message is cut: {logged}"
    );
}

/// Two rows in a Repo whose Issues are off and one in a Repo that works, at each
/// status that means "this Repo has no Issues": the whole first Repo is skipped for
/// the rest of the run, and the second one is still filed.
async fn disabled_repo_scenario(kind: EntityKind) {
    let db = TestDb::new().await.expect("a test database");
    for status in [404, 410] {
        let a1 = flaky_row(&db, kind, "acme/a", &format!("a1-{status}")).await;
        let a2 = flaky_row(&db, kind, "acme/a", &format!("a2-{status}")).await;
        let b = flaky_row(&db, kind, "acme/b", &format!("b-{status}")).await;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/repos/acme/a/issues"))
            .respond_with(
                ResponseTemplate::new(status).set_body_json(json!({"message": "Not Found"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/repos/acme/b/issues"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": status})))
            .mount(&server)
            .await;

        let report = file_batch(kind, &db, &[a1, a2, b], &server).await;

        assert_eq!(
            requested_paths(&server).await,
            vec!["/repos/acme/a/issues", "/repos/acme/b/issues"],
            "the whole Repo is skipped on {status}"
        );
        assert_eq!(
            link_of(&db, kind, a1).await.number,
            None,
            "the refused row stores nothing on {status}"
        );
        assert_eq!(
            link_of(&db, kind, a2).await.number,
            None,
            "its neighbour is skipped, not tried, on {status}"
        );
        assert_eq!(
            link_of(&db, kind, b).await.number,
            Some(i32::from(status)),
            "the other Repo is filed on {status}"
        );
        assert_eq!(
            report.skipped,
            std::collections::BTreeSet::from(["acme/a".to_owned()]),
            "the Repo whose Issues are off is skipped on {status}"
        );
        unlink(&db, kind, b).await;
    }
}

#[tokio::test]
async fn a_disabled_test_repo_is_skipped_for_the_rest_of_the_batch() {
    disabled_repo_scenario(EntityKind::Test).await;
}

#[tokio::test]
async fn a_disabled_job_repo_is_skipped_for_the_rest_of_the_batch() {
    disabled_repo_scenario(EntityKind::Job).await;
}

#[tokio::test]
async fn an_unusable_status_costs_one_issue_and_the_batch_goes_on() {
    let db = TestDb::new().await.expect("a test database");
    let a1 = flaky_test_in(&db, "acme/a", "p1", "a1").await;
    let a2 = flaky_test_in(&db, "acme/a", "p2", "a2").await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/a/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 77})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/a/issues"))
        .respond_with(ResponseTemplate::new(500).set_body_string("server exploded"))
        .mount(&server)
        .await;

    let (report, logged) = CapturedLog::during_call(file_for(
        db.connection(),
        EntityKind::Test,
        &[a1, a2],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    ))
    .await;

    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/a/issues", "/repos/acme/a/issues"],
        "a 500 says nothing about the Repo, so the second candidate is still posted"
    );
    assert_eq!(link_of(&db, EntityKind::Test, a1).await.number, Some(77));
    assert_eq!(link_of(&db, EntityKind::Test, a2).await.number, None);
    assert!(
        report.skipped.is_empty(),
        "a 500 must not skip the Repo: {report:?}"
    );
    assert_eq!(
        report.linked,
        std::collections::BTreeSet::from([a1]),
        "only the issue that was created is linked"
    );
    // The failure's own sentence is what an operator reads, and nothing else
    // carries it, so this one line stays a log assertion.
    let failures = lines_with(&logged, "Tracker issue creation failed");
    assert_eq!(failures.len(), 1, "{logged}");
    assert!(failures[0].contains("acme/a") && failures[0].contains("500"));
    assert!(failures[0].contains("non-JSON answer"));
    assert!(!failures[0].contains("server exploded"));
}

#[tokio::test]
async fn a_malformed_201_body_keeps_the_batch_and_stores_nothing() {
    let db = TestDb::new().await.expect("a test database");
    for (index, raw) in [
        "<html>Bad Gateway</html>",
        "[1, 2]",
        "null",
        r#"{"number": "not-a-number"}"#,
        "{}",
    ]
    .into_iter()
    .enumerate()
    {
        let a = flaky_test_in(&db, "acme/a", &format!("p{index}a"), "a").await;
        let b = flaky_test_in(&db, "acme/b", &format!("p{index}b"), "b").await;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/repos/acme/a/issues"))
            .respond_with(ResponseTemplate::new(201).set_body_string(raw))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/repos/acme/b/issues"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 91})))
            .mount(&server)
            .await;

        let (report, logged) = CapturedLog::during_call(file_for(
            db.connection(),
            EntityKind::Test,
            &[a, b],
            &gh_settings(&[]),
            &api(&server),
            &system_clock(),
            &unstopped(),
        ))
        .await;

        assert_eq!(
            requested_paths(&server).await,
            vec!["/repos/acme/a/issues", "/repos/acme/b/issues"],
            "{raw}"
        );
        assert_eq!(
            link_of(&db, EntityKind::Test, a).await.number,
            None,
            "{raw}"
        );
        assert_eq!(
            link_of(&db, EntityKind::Test, b).await.number,
            Some(91),
            "{raw}"
        );
        assert_eq!(
            report.linked,
            std::collections::BTreeSet::from([b]),
            "{raw}: the row with no issue number is not a link"
        );
        // The body GitHub answered with is what an operator needs to see, and no
        // returned value carries it, so this line stays a log assertion.
        let warnings = lines_with(&logged, "201 with no issue number");
        assert_eq!(warnings.len(), 1, "{raw}: {logged}");
        assert!(!warnings[0].contains(raw) || raw.is_empty(), "{logged}");
    }
}

#[tokio::test]
async fn two_proven_flakes_meet_the_proven_flake_gate() {
    let db = TestDb::new().await.expect("a test database");
    let under = flaky_test_in(&db, "acme/app", "p1", "under").await;
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE test_cases SET confirmed_flake_count = 1 WHERE id = $1",
            [Value::from(under)],
        ))
        .await
        .expect("the count writes");
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 77})),
    )
    .await;
    let settings = gh_settings(&[("FLAKERADAR_ISSUE_MIN_PROVEN_FLAKES", "2")]);

    assert!(
        file_for(
            db.connection(),
            EntityKind::Test,
            &[under],
            &settings,
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .is_empty(),
        "one proven flake is under a gate of two"
    );
    let over = flaky_test_in(&db, "acme/app", "p2", "over").await;
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE test_cases SET confirmed_flake_count = 2 WHERE id = $1",
            [Value::from(over)],
        ))
        .await
        .expect("the count writes");
    assert_eq!(
        file_for(
            db.connection(),
            EntityKind::Test,
            &[over],
            &settings,
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .len(),
        1,
        "two proven flakes meet it"
    );
}

#[tokio::test]
async fn a_second_failure_meets_the_min_failures_gate() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test_in(&db, "acme/app", "backend", "t").await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 77})),
    )
    .await;
    let settings = gh_settings(&[("FLAKERADAR_ISSUE_MIN_FAILURES", "2")]);

    assert!(
        file_for(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .is_empty(),
        "one failure in the window is under a gate of two"
    );

    let project = flakeradar_db::entities::projects::Entity::find_by_id(1)
        .one(db.connection())
        .await
        .expect("the Project reads")
        .expect("the Project exists");
    let run = make_run(&project)
        .commit_sha("cafe1234")
        .branch("main")
        .create(&db)
        .await;
    let row = flakeradar_db::entities::test_cases::Entity::find_by_id(test)
        .one(db.connection())
        .await
        .expect("the Test reads")
        .expect("the Test exists");
    make_execution(&row, &run)
        .status("failed")
        .details("boom2")
        .create(&db)
        .await;

    assert_eq!(
        file_for(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .len(),
        1,
        "a second failure in the window meets the gate"
    );
}

#[tokio::test]
async fn only_the_newest_window_counts_a_failure() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/win")
        .project("p")
        .create(&db)
        .await;
    let old = make_test_case(&project)
        .name("old_failures")
        .flakiness_score(0.5)
        .confirmed_flake_count(0)
        .create(&db)
        .await;
    let new = make_test_case(&project)
        .name("new_failures")
        .flakiness_score(0.5)
        .confirmed_flake_count(0)
        .create(&db)
        .await;
    let run = make_run(&project).create(&db).await;
    let old_statuses = ["failed", "failed", "passed", "passed", "passed"];
    let new_statuses = ["failed", "passed", "failed", "passed", "failed"];
    for (old_status, new_status) in old_statuses.into_iter().zip(new_statuses) {
        make_execution(&old, &run)
            .status(old_status)
            .create(&db)
            .await;
        make_execution(&new, &run)
            .status(new_status)
            .create(&db)
            .await;
    }
    let _ = flakeradar_test_support::ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/win/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 91})))
        .mount(&server)
        .await;
    let settings = gh_settings(&[
        ("FLAKERADAR_ISSUE_MIN_FAILURES", "1"),
        ("FLAKERADAR_SCORE_WINDOW", "3"),
    ]);

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[old.id, new.id],
        &settings,
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(
        filed.linked.into_iter().collect::<Vec<_>>(),
        vec![new.id],
        "the failures outside the newest window do not count"
    );
    assert_eq!(link_of(&db, EntityKind::Test, old.id).await.number, None);
    assert_eq!(
        link_of(&db, EntityKind::Test, new.id).await.number,
        Some(91)
    );
}

#[tokio::test]
async fn the_failure_gate_counts_the_overall_window_only() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/app")
        .project("p")
        .create(&db)
        .await;
    // A known Default branch, so a union with the Default-branch window would add
    // rows the overall window does not hold.
    db.connection()
        .execute_raw(Statement::from_string(
            DbBackend::Postgres,
            "UPDATE repos SET default_branch = 'main' WHERE name = 'acme/app'".to_owned(),
        ))
        .await
        .expect("the Default branch writes");
    let test = make_test_case(&project)
        .name("old_main_failures")
        .flakiness_score(0.5)
        .confirmed_flake_count(0)
        .create(&db)
        .await;
    let main = make_run(&project)
        .commit_sha("main1")
        .branch("main")
        .create(&db)
        .await;
    // Five older failures on the Default branch, all outside the newest five.
    for _ in 0..5 {
        make_execution(&test, &main)
            .status("failed")
            .details("boom")
            .create(&db)
            .await;
    }
    let feature = make_run(&project)
        .commit_sha("feat1")
        .branch("feat")
        .create(&db)
        .await;
    // The newest five executions hold one failure and four passes, on a feature
    // branch: the gate counts this window alone, so a gate of two is missed.
    for status in ["failed", "passed", "passed", "passed", "passed"] {
        make_execution(&test, &feature)
            .status(status)
            .create(&db)
            .await;
    }
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 91})),
    )
    .await;
    let settings = gh_settings(&[
        ("FLAKERADAR_ISSUE_MIN_FAILURES", "2"),
        ("FLAKERADAR_SCORE_WINDOW", "5"),
    ]);

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[test.id],
        &settings,
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(
        filed.linked.is_empty(),
        "one failure in the overall window is under a gate of two"
    );
    assert!(
        requested_paths(&server).await.is_empty(),
        "no issue is filed for a Test the score gate refuses"
    );
}

#[tokio::test]
async fn a_job_history_that_cannot_be_read_is_logged_and_the_issue_still_files() {
    let ((_, _, _, job), logged) = captured_and_plain(
        || async {
            let db = TestDb::new().await.expect("a test database");
            let job = flaky_job(&db).await;
            let server = MockServer::start().await;
            mount_create(
                &server,
                ResponseTemplate::new(201).set_body_json(json!({"number": 8})),
            )
            .await;
            // The Job's evidence cannot be read, so the body is filed without it.
            db.connection()
                .execute_unprepared("DROP TABLE job_executions CASCADE")
                .await
                .expect("the Job executions table is dropped");
            let filed = file_for(
                db.connection(),
                EntityKind::Job,
                &[job],
                &gh_settings(&[]),
                &api(&server),
                &system_clock(),
                &unstopped(),
            )
            .await;
            let link = link_of(&db, EntityKind::Job, job).await;
            let calls = requested_calls(&server).await;
            (filed, link, calls, job)
        },
        |(filed, link, calls, job): &(github::BatchReport, Link, Vec<(String, String)>, i32)| {
            assert_eq!(
                filed.linked.iter().copied().collect::<Vec<_>>(),
                vec![*job],
                "a Job it could not read the evidence for is still filed"
            );
            assert_eq!(link.number, Some(8), "the filed issue is linked");
            assert_eq!(
                calls,
                &vec![("POST".to_owned(), "/repos/acme/app/issues".to_owned())],
                "the issue is created once"
            );
        },
    )
    .await;

    // J13's requirement is that the dropped error is not swallowed, and a log line
    // is the only place it can appear: nothing in the answer carries it.
    let warnings = lines_with(&logged, "could not read a Job's Executions");
    assert_eq!(warnings.len(), 1, "the dropped error is logged: {logged}");
    assert!(warnings[0].contains("acme/app"), "{logged}");
    assert!(
        warnings[0].contains(&format!("entity_id={job}")),
        "{logged}"
    );
}

/// A source-Forge read that fails costs only the body's permalink data: the
/// issue is still filed and the batch report names the filed row.
#[tokio::test]
async fn a_source_forge_read_that_fails_still_files_the_issue() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 7})),
    )
    .await;
    // The source-Forge read joins pipelines, so dropping the table fails only
    // that read: the Repo's Tracker and the candidate still resolve.
    db.connection()
        .execute_unprepared("DROP TABLE pipelines CASCADE")
        .await
        .expect("the pipelines table is dropped");

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;

    assert_eq!(
        filed.linked.iter().copied().collect::<Vec<_>>(),
        vec![test],
        "the row is filed without its source Forge"
    );
    assert_eq!(filed.stopped, None, "the batch runs to its end");
    assert_eq!(
        requested_calls(&server).await,
        vec![("POST".to_owned(), "/repos/acme/app/issues".to_owned())],
        "the create is sent once"
    );
    assert_eq!(
        link_of(&db, EntityKind::Test, test).await.number,
        Some(7),
        "the created issue is linked"
    );
}

#[tokio::test]
async fn a_huge_id_list_stays_under_the_bind_limit() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test_in(&db, "acme/app", "backend", "t").await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 77})),
    )
    .await;
    let mut ids = vec![test];
    ids.extend(10_000_000..10_040_000);

    file_for(
        db.connection(),
        EntityKind::Test,
        &ids,
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(
        requested_paths(&server).await.len(),
        1,
        "a huge id list is read in chunks instead of one oversized bind"
    );
    assert_eq!(link_of(&db, EntityKind::Test, test).await.number, Some(77));
}

/// Installs a trigger that makes an `UPDATE` of `table` row `id` affect no row.
async fn vanish_on_update(db: &TestDb, table: &str, id: i32) {
    db.connection()
        .execute_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "CREATE FUNCTION vanish_link() RETURNS trigger AS $$ BEGIN \
                 IF (NEW.test_case_id IS NOT NULL AND NEW.test_case_id = {id}) \
                    OR (NEW.job_id IS NOT NULL AND NEW.job_id = {id}) THEN \
                   DELETE FROM {table} WHERE id = {id}; \
                 END IF; \
                 RETURN NEW; END; $$ LANGUAGE plpgsql"
            ),
        ))
        .await
        .expect("the vanish function installs");
    db.connection()
        .execute_raw(Statement::from_string(
            DbBackend::Postgres,
            "CREATE TRIGGER vanish_link BEFORE INSERT ON issue_links \
             FOR EACH ROW EXECUTE FUNCTION vanish_link()"
                .to_owned(),
        ))
        .await
        .expect("the vanish trigger installs");
}

#[tokio::test]
async fn a_row_deleted_while_filing_leaves_the_rest_of_the_batch_filed() {
    let db = TestDb::new().await.expect("a test database");
    let a = flaky_test_in(&db, "acme/app", "p1", "a").await;
    let b = flaky_test_in(&db, "acme/app", "p2", "b").await;
    vanish_on_update(&db, "test_cases", a).await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 77})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 88})),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues/77/comments"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/repos/acme/app/issues/77"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[a, b],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(filed.linked.into_iter().collect::<Vec<_>>(), vec![b]);
    assert_eq!(
        requested_paths(&server).await,
        vec![
            "/repos/acme/app/issues",
            "/repos/acme/app/issues/77/comments",
            "/repos/acme/app/issues/77",
            "/repos/acme/app/issues",
        ],
        "the raced filing costs only itself"
    );
    assert_eq!(link_of(&db, EntityKind::Test, a).await.number, None);
    let link = link_of(&db, EntityKind::Test, b).await;
    assert_eq!(link.number, Some(88));
    assert_eq!(link.filed, Some(true));
}

#[tokio::test]
async fn the_job_row_deleted_while_filing_closes_the_new_issue() {
    let db = TestDb::new().await.expect("a test database");
    let job = flaky_job_in(&db, "acme/app", ".github/workflows/ci.yml", "unit").await;
    vanish_on_update(&db, "jobs", job).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 77})),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues/77/comments"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/repos/acme/app/issues/77"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    file_for(
        db.connection(),
        EntityKind::Job,
        &[job],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;

    assert_eq!(
        requested_paths(&server).await,
        vec![
            "/repos/acme/app/issues",
            "/repos/acme/app/issues/77/comments",
            "/repos/acme/app/issues/77",
        ],
        "the issue the vanished Job stranded is commented on and closed"
    );
    assert_eq!(link_of(&db, EntityKind::Job, job).await.number, None);
}

#[tokio::test]
async fn a_job_that_was_reported_is_not_filed_twice() {
    let db = TestDb::new().await.expect("a test database");
    let job = flaky_job_in(&db, "acme/app", ".github/workflows/ci.yml", "unit").await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 77})),
    )
    .await;

    assert_eq!(
        file_for(
            db.connection(),
            EntityKind::Job,
            &[job],
            &gh_settings(&[]),
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .len(),
        1
    );
    assert!(
        file_for(
            db.connection(),
            EntityKind::Job,
            &[job],
            &gh_settings(&[]),
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .is_empty()
    );
    assert_eq!(requested_paths(&server).await.len(), 1);
}

#[tokio::test]
async fn a_job_filing_without_a_token_is_silent() {
    let db = TestDb::new().await.expect("a test database");
    let job = flaky_job_in(&db, "acme/app", ".github/workflows/ci.yml", "unit").await;
    let server = MockServer::start().await;
    let settings = Settings::from_map(&std::collections::BTreeMap::new()).expect("the defaults");

    assert!(
        file_for_with_token(
            db.connection(),
            EntityKind::Job,
            &[job],
            &settings,
            &api(&server),
            None,
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .is_empty()
    );
    assert!(
        requested_paths(&server).await.is_empty(),
        "no token is a silent no-op"
    );
    assert_eq!(link_of(&db, EntityKind::Job, job).await.number, None);
}

#[tokio::test]
async fn only_unexplained_job_failures_meet_the_min_failures_gate() {
    let db = TestDb::new().await.expect("a test database");
    let all_explained =
        flaky_job_in(&db, "acme/app", ".github/workflows/a.yml", "all-explained").await;
    let explained_row = flakeradar_db::entities::jobs::Entity::find_by_id(all_explained)
        .one(db.connection())
        .await
        .expect("the Job reads")
        .expect("the Job exists");
    for index in 0..3 {
        let ci_job_id = format!("ex-{index}");
        make_job_execution(&explained_row)
            .status("failed")
            .ci_job_id(&ci_job_id)
            .create(&db)
            .await;
        explain_job_execution(&db, &ci_job_id).await;
    }
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 77})),
    )
    .await;
    let settings = gh_settings(&[("FLAKERADAR_ISSUE_MIN_FAILURES", "2")]);

    assert!(
        file_for(
            db.connection(),
            EntityKind::Job,
            &[all_explained],
            &settings,
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .is_empty(),
        "three explained failures are none of them unexplained"
    );

    let mixed = flaky_job_in(&db, "acme/app", ".github/workflows/b.yml", "mixed").await;
    let mixed_row = flakeradar_db::entities::jobs::Entity::find_by_id(mixed)
        .one(db.connection())
        .await
        .expect("the Job reads")
        .expect("the Job exists");
    for ci_job_id in ["mix-1", "mix-2", "mix-3"] {
        make_job_execution(&mixed_row)
            .status("failed")
            .ci_job_id(ci_job_id)
            .create(&db)
            .await;
    }
    explain_job_execution(&db, "mix-1").await;

    assert_eq!(
        file_for(
            db.connection(),
            EntityKind::Job,
            &[mixed],
            &settings,
            &api(&server),
            &system_clock(),
            &unstopped()
        )
        .await
        .linked
        .len(),
        1,
        "two unexplained failures meet the gate"
    );
}

#[tokio::test]
async fn the_job_failure_gate_counts_the_overall_window_only() {
    let db = TestDb::new().await.expect("a test database");
    let pipeline = make_pipeline()
        .repo("acme/app")
        .provider("github")
        .create(&db)
        .await;
    // A known Default branch, so a union with the Default-branch window would add
    // rows the overall window does not hold.
    db.connection()
        .execute_raw(Statement::from_string(
            DbBackend::Postgres,
            "UPDATE repos SET default_branch = 'main' WHERE name = 'acme/app'".to_owned(),
        ))
        .await
        .expect("the Default branch writes");
    let job = make_job(&pipeline)
        .name("old_main_failures")
        .flakiness_score(0.5)
        .confirmed_flake_count(0)
        .create(&db)
        .await;
    // Five older unexplained failures on the Default branch, outside the newest five.
    for _ in 0..5 {
        make_job_execution(&job)
            .status("failed")
            .branch("main")
            .create(&db)
            .await;
    }
    // The newest five hold one failure and four passes, on a feature branch.
    for status in ["failed", "passed", "passed", "passed", "passed"] {
        make_job_execution(&job)
            .status(status)
            .branch("feat")
            .create(&db)
            .await;
    }
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 91})),
    )
    .await;
    let settings = gh_settings(&[
        ("FLAKERADAR_ISSUE_MIN_FAILURES", "2"),
        ("FLAKERADAR_SCORE_WINDOW", "5"),
    ]);

    let filed = file_for(
        db.connection(),
        EntityKind::Job,
        &[job.id],
        &settings,
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(
        filed.linked.is_empty(),
        "one unexplained failure in the overall window is under a gate of two"
    );
    assert!(
        requested_paths(&server).await.is_empty(),
        "no issue is filed for a Job the score gate refuses"
    );
}

/// A row that already has an Issue link and a row that has none: the linked one is
/// left alone, its link untouched, and the other is filed.
async fn linked_row_scenario(kind: EntityKind) {
    let db = TestDb::new().await.expect("a test database");
    let linked = flaky_row(&db, kind, "acme/app", "linked").await;
    let other = flaky_row(&db, kind, "acme/other", "other").await;
    let number = if kind == EntityKind::Test { 300 } else { 301 };
    stamp_link(&db, kind, linked, stamp().number(number).checked()).await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/other/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"number": 88})))
        .mount(&server)
        .await;

    let filed = file_batch(kind, &db, &[linked, other], &server).await;

    assert_eq!(
        filed.linked.into_iter().collect::<Vec<_>>(),
        vec![other],
        "only the unlinked row is filed"
    );
    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/other/issues"],
        "the linked row is skipped and the other Repo is filed"
    );
    assert_eq!(
        link_of(&db, kind, linked).await.number,
        Some(number),
        "the link that was there already stands"
    );
}

#[tokio::test]
async fn a_linked_test_is_never_filed() {
    linked_row_scenario(EntityKind::Test).await;
}

#[tokio::test]
async fn a_linked_job_is_never_filed() {
    linked_row_scenario(EntityKind::Job).await;
}

#[tokio::test]
async fn a_remembered_close_whose_issue_id_is_unusable_files_a_fresh_issue() {
    let (db, id) = flaky_with_last_closed(EntityKind::Test, 10).await;
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE issue_links SET issue_id = 'not-a-number', key = 'not-a-number' \
             WHERE test_case_id = {id}"
        ))
        .await
        .expect("the unusable remembered id writes");
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 40})),
    )
    .await;

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[id],
        &gh_settings(&[]),
        &api(&server),
        &fixture_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(filed.linked.into_iter().collect::<Vec<_>>(), vec![id]);
    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/app/issues"],
        "an unusable remembered id files fresh without a PATCH"
    );
    assert_eq!(link_of(&db, EntityKind::Test, id).await.number, Some(40));
}

#[tokio::test]
async fn a_live_link_that_appears_while_filing_leaves_the_new_issue_open() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    let url = db.url().to_owned();
    let sql = format!(
        "INSERT INTO issue_links (test_case_id, tracker_id, destination, issue_id, key, url, \
         state, filed) SELECT {test}, id, 'acme/app', '99', '99', \
         'https://github.com/acme/app/issues/99', 'open', false FROM trackers WHERE is_default"
    );
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(move |_request: &Request| {
            stage_mid_request(&url, sql.clone());
            ResponseTemplate::new(201).set_body_json(json!({"number": 77}))
        })
        .mount(&server)
        .await;

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(filed.linked.is_empty(), "a raced link is not FlakeRadar's");
    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/app/issues"],
        "the new issue is left open"
    );
    let link = link_of(&db, EntityKind::Test, test).await;
    assert_eq!(link.number, Some(99), "the live link stands");
    assert_eq!(link.filed, Some(false), "the live link is not ours");
}

#[tokio::test]
async fn a_tracker_deleted_while_filing_closes_the_new_issue() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    let url = db.url().to_owned();
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(move |_request: &Request| {
            stage_mid_request(&url, "DELETE FROM trackers WHERE is_default".to_owned());
            ResponseTemplate::new(201).set_body_json(json!({"number": 77}))
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues/77/comments"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/repos/acme/app/issues/77"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(filed.linked.is_empty());
    assert_eq!(
        requested_paths(&server).await,
        vec![
            "/repos/acme/app/issues",
            "/repos/acme/app/issues/77/comments",
            "/repos/acme/app/issues/77",
        ],
        "the issue the vanished Tracker stranded is commented on and closed"
    );
    assert_eq!(link_of(&db, EntityKind::Test, test).await.number, None);
}

#[tokio::test]
async fn a_permanent_create_refusal_clears_the_pending_create_row() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let tracker_id = flakeradar_test_support::ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let target = flakeradar_db::issue_links::IssueTarget {
        entity: EntityKind::Test,
        entity_id: test,
    };
    let _ = flakeradar_db::tracker_write_keys::key_for(
        db.connection(),
        target,
        flakeradar_db::tracker_write_keys::Operation::Create,
        tracker_id,
        "acme/app",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("a pending create row");
    assert_eq!(
        flakeradar_db::tracker_write_keys::pending_creates(db.connection(), FIXTURE_INSTANT)
            .await
            .expect("pending creates read")
            .len(),
        1
    );
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(ResponseTemplate::new(422).set_body_string("refused"))
        .mount(&server)
        .await;

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert!(filed.linked.is_empty());
    assert!(
        flakeradar_db::tracker_write_keys::pending_creates(db.connection(), FIXTURE_INSTANT)
            .await
            .expect("pending creates read")
            .is_empty(),
        "a permanent refusal clears the pending create row"
    );
}

#[tokio::test]
async fn a_permanent_refusal_whose_pending_create_clear_fails_logs_and_skips_the_row() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(ResponseTemplate::new(422).set_body_string("refused"))
        .mount(&server)
        .await;
    let settings = gh_settings(&[]);
    let loaded = crate::support::trackers_for_with_token(
        db.connection(),
        &settings,
        &api(&server),
        Some(TOKEN),
    )
    .await;
    db.connection()
        .execute_unprepared("ALTER TABLE tracker_write_keys RENAME TO tracker_write_keys_hidden")
        .await
        .expect("the table is hidden");

    let (filed, logged) = CapturedLog::during_call(async {
        flakeradar::trackers::filing::file_for_clients(
            db.connection(),
            EntityKind::Test,
            &[test],
            &settings,
            &loaded,
            &system_clock(),
            &unstopped(),
        )
        .await
    })
    .await;
    assert!(filed.linked.is_empty());
    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/app/issues"],
        "the permanent refusal costs only its row"
    );
    assert!(
        logged.contains("Tracker write key could not be cleared after a permanent refusal"),
        "{logged}"
    );
}

#[tokio::test]
async fn a_person_link_during_a_batch_stops_the_next_create() {
    let db = TestDb::new().await.expect("a test database");
    let first = flaky_test_in(&db, "acme/app", "first", "first").await;
    let second = flaky_test_in(&db, "acme/app", "second", "second").await;
    let server = MockServer::start().await;
    let url = db.url().to_owned();
    let sql = format!(
        "INSERT INTO issue_links (test_case_id, tracker_id, destination, issue_id, key, url, \
         state, filed) SELECT {second}, id, 'acme/app', '99', '99', \
         'https://github.com/acme/app/issues/99', 'open', false FROM trackers WHERE is_default"
    );
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(move |_request: &Request| {
            if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                stage_mid_request(&url, sql.clone());
            }
            ResponseTemplate::new(201).set_body_json(json!({"number": 7}))
        })
        .mount(&server)
        .await;

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[first, second],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/app/issues"],
        "the filer sent a create for the second Test after a person linked it"
    );
    assert_eq!(filed.linked.into_iter().collect::<Vec<_>>(), vec![first]);
    assert_eq!(link_of(&db, EntityKind::Test, first).await.number, Some(7));
    let kept = link_of(&db, EntityKind::Test, second).await;
    assert_eq!(kept.number, Some(99), "the person's link was kept");
    assert_eq!(kept.filed, Some(false), "the link is the person's");
}

#[tokio::test]
async fn a_live_link_that_appears_while_reopening_leaves_the_reopened_issue_open() {
    let (db, id) = flaky_with_last_closed(EntityKind::Test, 10).await;
    let server = MockServer::start().await;
    let url = db.url().to_owned();
    let sql = format!(
        "UPDATE issue_links SET state = 'open', closed_at = NULL, issue_id = '99', key = '99', \
         url = 'https://github.com/acme/app/issues/99' WHERE test_case_id = {id}"
    );
    Mock::given(method("PATCH"))
        .and(path("/repos/acme/app/issues/12"))
        .respond_with(move |_request: &Request| {
            stage_mid_request(&url, sql.clone());
            ResponseTemplate::new(200).set_body_json(json!({"number": 12, "state": "open"}))
        })
        .mount(&server)
        .await;
    mount_comment(&server, "acme/app", 12, ResponseTemplate::new(201)).await;

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[id],
        &gh_settings(&[]),
        &api(&server),
        &fixture_clock(),
        &unstopped(),
    )
    .await;
    assert!(filed.linked.is_empty());
    assert_eq!(
        requested_calls(&server).await,
        vec![
            ("PATCH".to_owned(), "/repos/acme/app/issues/12".to_owned()),
            (
                "POST".to_owned(),
                "/repos/acme/app/issues/12/comments".to_owned()
            ),
        ],
        "the reopened issue is commented on and left open"
    );
    assert_eq!(link_of(&db, EntityKind::Test, id).await.number, Some(99));
}

#[tokio::test]
async fn a_tracker_deleted_while_reopening_leaves_the_reopened_issue_open() {
    let (db, id) = flaky_with_last_closed(EntityKind::Test, 10).await;
    let server = MockServer::start().await;
    let url = db.url().to_owned();
    Mock::given(method("PATCH"))
        .and(path("/repos/acme/app/issues/12"))
        .respond_with(move |_request: &Request| {
            stage_mid_request(&url, "DELETE FROM trackers WHERE is_default".to_owned());
            ResponseTemplate::new(200).set_body_json(json!({"number": 12, "state": "open"}))
        })
        .mount(&server)
        .await;
    mount_comment(&server, "acme/app", 12, ResponseTemplate::new(201)).await;

    let filed = file_for(
        db.connection(),
        EntityKind::Test,
        &[id],
        &gh_settings(&[]),
        &api(&server),
        &fixture_clock(),
        &unstopped(),
    )
    .await;
    assert!(filed.linked.is_empty());
    assert_eq!(
        requested_calls(&server).await,
        vec![
            ("PATCH".to_owned(), "/repos/acme/app/issues/12".to_owned()),
            (
                "POST".to_owned(),
                "/repos/acme/app/issues/12/comments".to_owned()
            ),
        ],
        "the reopened issue is left open with no close"
    );
    let link = link_of(&db, EntityKind::Test, id).await;
    assert_eq!(link.number, None);
    assert_eq!(link.last_closed_number, None);
}

#[tokio::test]
async fn a_commit_failure_while_filing_leaves_the_issue_open_and_stops() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    mount_create(
        &server,
        ResponseTemplate::new(201).set_body_json(json!({"number": 77})),
    )
    .await;
    for statement in [
        "CREATE FUNCTION fail_link_commit() RETURNS trigger AS $$ BEGIN \
         RAISE EXCEPTION 'the link insert cannot commit'; END; $$ LANGUAGE plpgsql",
        "CREATE CONSTRAINT TRIGGER fail_link_commit AFTER INSERT ON issue_links \
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
         EXECUTE FUNCTION fail_link_commit()",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the deferred trigger installs");
    }

    let (filed, logged) = CapturedLog::during_call(file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    ))
    .await;
    assert!(filed.linked.is_empty());
    assert_eq!(filed.stopped, Some(github::BatchStop::StoreFailed));
    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/app/issues"],
        "the issue wired before the commit failure stays open"
    );
    assert_eq!(link_of(&db, EntityKind::Test, test).await.number, None);
    assert_eq!(
        lines_with(&logged, "could not store its link").len(),
        1,
        "{logged}"
    );
}

#[tokio::test]
async fn a_pool_closed_while_filing_leaves_the_issue_open_and_stops() {
    let db = TestDb::new().await.expect("a test database");
    let test = flaky_test(&db).await;
    let server = MockServer::start().await;
    let connection = db.connection().clone();
    Mock::given(method("POST"))
        .and(path("/repos/acme/app/issues"))
        .respond_with(move |_request: &Request| {
            close_pool(connection.clone());
            ResponseTemplate::new(201).set_body_json(json!({"number": 77}))
        })
        .mount(&server)
        .await;

    let (filed, logged) = CapturedLog::during_call(file_for(
        db.connection(),
        EntityKind::Test,
        &[test],
        &gh_settings(&[]),
        &api(&server),
        &system_clock(),
        &unstopped(),
    ))
    .await;
    assert!(filed.linked.is_empty());
    assert_eq!(filed.stopped, Some(github::BatchStop::StoreFailed));
    assert_eq!(
        requested_paths(&server).await,
        vec!["/repos/acme/app/issues"],
        "the issue was created before the pool closed"
    );
    let errors = lines_with(&logged, "could not store its link");
    assert_eq!(errors.len(), 1, "{logged}");
    assert!(errors[0].contains("acme/app"), "{logged}");
    assert!(errors[0].contains('7'), "{logged}");
}

#[tokio::test]
async fn a_repo_that_uses_no_tracker_is_not_a_filing_candidate() {
    for kind in [EntityKind::Test, EntityKind::Job] {
        let db = TestDb::new().await.expect("a test database");
        let row = flaky_row(&db, kind, "acme/no-tracker", "ats").await;
        db.connection()
            .execute_unprepared(
                "UPDATE repos SET use_default_tracker = false, tracker_id = NULL \
                 WHERE name = 'acme/no-tracker'",
            )
            .await
            .expect("the Repo uses no Tracker");
        let server = MockServer::start().await;
        let filed = file_for(
            db.connection(),
            kind,
            &[row],
            &gh_settings(&[]),
            &api(&server),
            &system_clock(),
            &unstopped(),
        )
        .await;
        assert!(filed.linked.is_empty(), "{kind:?}");
        assert_eq!(filed.stopped, None, "{kind:?}");
        assert!(
            requested_paths(&server).await.is_empty(),
            "a Repo with no Tracker files nothing: {kind:?}"
        );
    }
}

/// A Tracker whose `201` answer carries the rate-limit verdict.
struct CreatedRateLimited;

impl github::Tracker for CreatedRateLimited {
    fn name(&self) -> &'static str {
        "stub"
    }

    fn kind(&self) -> flakeradar_core::tracker::TrackerKind {
        flakeradar_core::tracker::TrackerKind::GitHub
    }

    fn limits(&self) -> github::TrackerLimits {
        github::TrackerLimits {
            title_max_chars: 100,
            body_max_chars: 100,
            state_batch: 1,
        }
    }

    fn check_connection(&self) -> flakeradar::BoxFuture<'_, Result<String, github::TrackerError>> {
        Box::pin(async { Ok("connected".to_owned()) })
    }

    fn create_issue<'a>(
        &'a self,
        _req: github::CreateIssue<'a>,
    ) -> flakeradar::BoxFuture<'a, Result<github::CreatedIssue, github::TrackerError>> {
        Box::pin(async {
            Err(github::TrackerError {
                verdict: github::Verdict::RateLimited,
                retry_after: Some(std::time::Duration::from_secs(60)),
                detail: "a rate-limited answer with status 201".to_owned(),
                remaining: Some("0".to_owned()),
                status: Some(201),
                unstamped: false,
            })
        })
    }

    fn comment<'a>(
        &'a self,
        _issue: &'a github::IssueRef,
        _body: &'a str,
    ) -> flakeradar::BoxFuture<'a, Result<(), github::TrackerError>> {
        Box::pin(async { Ok(()) })
    }

    fn close<'a>(
        &'a self,
        _issue: &'a github::IssueRef,
        _reason: github::CloseReason,
    ) -> flakeradar::BoxFuture<'a, Result<(), github::TrackerError>> {
        Box::pin(async { Ok(()) })
    }

    fn reopen<'a>(
        &'a self,
        _issue: &'a github::IssueRef,
    ) -> flakeradar::BoxFuture<'a, Result<(), github::TrackerError>> {
        Box::pin(async { Ok(()) })
    }

    fn read_states<'a>(
        &'a self,
        _issues: &'a [github::IssueRef],
    ) -> flakeradar::BoxFuture<'a, Result<Vec<github::IssueOutcome>, github::TrackerError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn find_issue<'a>(
        &'a self,
        _destination: &'a str,
        _key: Option<&'a str>,
        _url: Option<&'a str>,
    ) -> flakeradar::BoxFuture<'a, Result<github::FoundIssue, github::TrackerError>> {
        Box::pin(async {
            Err(github::TrackerError {
                verdict: github::Verdict::Other,
                retry_after: None,
                detail: "not used".to_owned(),
                remaining: None,
                status: None,
                unstamped: false,
            })
        })
    }
}

#[tokio::test]
async fn a_201_with_a_rate_limited_verdict_stops_the_batch() {
    let db = TestDb::new().await.expect("a test database");
    let tracker_id = flakeradar_test_support::ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let test = flaky_test(&db).await;
    let row = flakeradar_db::trackers::tracker_row(db.connection(), tracker_id)
        .await
        .expect("the Tracker reads")
        .expect("the Tracker exists");
    let loaded = github::registry::LoadedTracker {
        tracker: row,
        client: Some(Arc::new(CreatedRateLimited)),
        state: github::registry::TrackerState::Ready,
    };
    let report = github::filing::file_for_clients(
        db.connection(),
        EntityKind::Test,
        &[test],
        &gh_settings(&[]),
        &[loaded],
        &system_clock(),
        &unstopped(),
    )
    .await;
    assert_eq!(report.stopped, Some(github::BatchStop::RateLimited));
    assert!(report.linked.is_empty());
    assert_eq!(link_of(&db, EntityKind::Test, test).await.number, None);
}
