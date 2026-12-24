//! The Issue link routes: link and unlink an issue on a Test or a Job.
//!
//! The Issue link routes and their lifecycle: the response shapes, the rules
//! that refuse a request, and the state the pair leaves behind.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or an answer does not behave"
)]

use std::ops::Deref;
use std::sync::Arc;

use axum::Router;
use axum::http::{Method, StatusCode};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::AccessLevel;
use flakeradar_core::model::EntityKind;
use flakeradar_core::tracker::TrackerKind;
use flakeradar_db::trackers::{self, NewTracker, RepoAssignmentChoice};
use flakeradar_test_support::{
    CapturedLog, Reply, TestDb, ensure_test_default_tracker, link_of, make_job, make_pipeline,
    make_project, make_test_case, make_tracker, request_with_headers, send, settings, sign_in,
    stamp, stamp_link, system_clock, wait_until,
};

use sea_orm::ConnectionTrait as _;
use sea_orm::DbBackend;
use sea_orm::Statement;
use sea_orm::Value as DbValue;
use serde_json::{Value, json};

/// An app over `db` with a write API token for every Repo.
struct TestApp {
    app: Router,
    token: String,
}

impl Deref for TestApp {
    type Target = Router;

    fn deref(&self) -> &Router {
        &self.app
    }
}

/// An app over `db` with a write caller of every Repo.
fn test_app(db: &TestDb) -> TestApp {
    let token = sign_in(db, AccessLevel::Write, None).token;
    TestApp {
        app: flakeradar_test_support::app(db, &[]),
        token,
    }
}

/// A GET as the app's caller.
async fn get_as(app: &TestApp, uri: &str) -> Reply {
    request_with_headers(&app.app, Method::GET, uri, &[("x-api-key", &app.token)]).await
}

/// A request body header pair.
fn json_headers(app: &TestApp) -> [(&'static str, &str); 2] {
    [
        ("X-API-Key", &app.token),
        ("Content-Type", "application/json"),
    ]
}

/// Sends one `PUT` with a JSON body and the token.
async fn put(app: &TestApp, uri: &str, body: &Value) -> Reply {
    let mut builder = axum::http::Request::builder().method(Method::PUT).uri(uri);
    for (name, value) in json_headers(app) {
        builder = builder.header(name, value);
    }
    send(
        &app.app,
        builder
            .body(axum::body::Body::from(body.to_string()))
            .expect("the fixture request builds"),
    )
    .await
}

/// Sends one `DELETE` with the token.
async fn delete(app: &TestApp, uri: &str) -> Reply {
    request_with_headers(&app.app, Method::DELETE, uri, &[("X-API-Key", &app.token)]).await
}

/// A Test whose Repo names the Project, so the derived issue url is `acme/app`.
async fn one_test(db: &TestDb) -> flakeradar_db::entities::test_cases::Model {
    let _ = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let project = make_project()
        .repo("acme/app")
        .project("default")
        .create(db)
        .await;
    make_test_case(&project)
        .name("test_total")
        .classname("tests.test_cart")
        .create(db)
        .await
}

/// A Job whose Pipeline is GitHub's, so a GitHub issue can be linked to it.
async fn one_job(db: &TestDb) -> flakeradar_db::entities::jobs::Model {
    let _ = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let pipeline = make_pipeline()
        .repo("acme/app")
        .provider("github")
        .create(db)
        .await;
    make_job(&pipeline).name("unit").create(db).await
}

/// The link columns of one Job, with its exact check stamp.
#[tokio::test]
async fn linking_a_test_issue_stores_the_pair_and_the_url() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);

    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let body = reply.json();
    let issue = json!({
        "tracker": "GitHub",
        "tracker_kind": "github",
        "key": "12",
        "url": "https://github.com/acme/app/issues/12",
        "state": "open",
    });
    assert_eq!(body["issue"], issue);

    // A front-door link is not FlakeRadar's own, so the admin delete never closes
    // it, and a new link is checked first.
    let link = link_of(&db, EntityKind::Test, test.id).await;
    let (number, filed, checked, closed, noted) = (
        link.number,
        link.filed,
        link.checked(),
        link.closed,
        link.noted(),
    );
    assert_eq!(number, Some(12));
    assert_eq!(filed, Some(false));
    assert!(!checked);
    assert!(!closed);
    assert!(!noted);

    let history = get_as(&app, &format!("/api/tests/{}/history", test.id)).await;
    assert_eq!(history.json()["test"]["issue"], issue);
}

#[tokio::test]
async fn the_same_number_twice_keeps_the_check_stamp() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);

    put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE issue_links SET checked_at = now() WHERE test_case_id = $1",
            [test.id.into()],
        ))
        .await
        .expect("the stamp writes");

    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["issue"]["key"], json!("12"));
    let link = link_of(&db, EntityKind::Test, test.id).await;
    let (_, _, checked, _, _) = (
        link.number,
        link.filed,
        link.checked(),
        link.closed,
        link.noted(),
    );
    assert!(
        checked,
        "the same number was just checked, so its stamp stays"
    );

    let replaced = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"number": 44}),
    )
    .await;
    assert_eq!(replaced.status, StatusCode::OK);
    let link = link_of(&db, EntityKind::Test, test.id).await;
    let (number, _, checked, _, _) = (
        link.number,
        link.filed,
        link.checked(),
        link.closed,
        link.noted(),
    );
    assert_eq!(number, Some(44));
    assert!(!checked, "a different number starts checked-first again");
}

#[tokio::test]
async fn re_linking_a_declined_issue_reports_the_stored_closed_flag() {
    // GitHub reported the issue closed as not planned, so the link was kept and the
    // row flagged: a second link of the same number must answer that flag, not a
    // hard-coded false, or a client is told the filer will speak again.
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);
    put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE issue_links SET checked_at = now(), state = 'declined' \
             WHERE test_case_id = $1",
            [test.id.into()],
        ))
        .await
        .expect("the declined flag writes");

    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.json()["issue"]["state"],
        json!("declined"),
        "the answer reports the stored flag"
    );
    let link = link_of(&db, EntityKind::Test, test.id).await;
    let (_, _, _, closed, _) = (
        link.number,
        link.filed,
        link.checked(),
        link.closed,
        link.noted(),
    );
    assert!(closed, "the stored flag is untouched by the re-link");
}

#[tokio::test]
async fn a_different_number_without_replace_is_a_conflict() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);

    put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 13}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert_eq!(
        reply.json()["detail"],
        json!("Test already links issue #12; pass replace=true to replace it")
    );
    assert_eq!(
        link_of(&db, EntityKind::Test, test.id).await.number,
        Some(12)
    );

    let replaced = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"number": 13}),
    )
    .await;
    assert_eq!(replaced.status, StatusCode::OK);
    assert_eq!(replaced.json()["issue"]["key"], json!("13"));
    assert_eq!(
        link_of(&db, EntityKind::Test, test.id).await.number,
        Some(13)
    );
}

#[tokio::test]
async fn replace_stores_the_new_number_and_resets_everything_that_went_with_the_old_one() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);

    put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE issue_links SET checked_at = now(), state = 'declined', \
             fixed_noted_at = now(), filed = TRUE WHERE test_case_id = $1",
            [test.id.into()],
        ))
        .await
        .expect("the old link's flags write");

    let reply = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"number": 13}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["issue"]["key"], json!("13"));
    let link = link_of(&db, EntityKind::Test, test.id).await;
    let (number, filed, checked, closed, noted) = (
        link.number,
        link.filed,
        link.checked(),
        link.closed,
        link.noted(),
    );
    assert_eq!(number, Some(13));
    assert_eq!(filed, Some(false));
    assert!(
        !checked,
        "a replaced link starts unchecked, so the sync checks it first"
    );
    assert!(!closed);
    assert!(!noted);
}

#[tokio::test]
async fn a_url_must_be_the_issue_in_the_tests_own_repo() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);

    // The trailing slash, the case and the surrounding whitespace all normalize.
    let accepted = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 14, "url": "  HTTPS://GitHub.com/acme/app/issues/14/  "}),
    )
    .await;
    assert_eq!(accepted.status, StatusCode::OK);

    let refused = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"number": 15, "url": "https://github.com/other/repo/issues/15"}),
    )
    .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        refused.json()["detail"],
        json!(
            "url must be https://github.com/acme/app/issues/15: the issue must be in the Test's Destination"
        )
    );

    let not_a_url = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"number": 16, "url": "not a url"}),
    )
    .await;
    assert_eq!(not_a_url.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        not_a_url.json()["detail"],
        json!(
            "url must be https://github.com/acme/app/issues/16: the issue must be in the Test's Destination"
        )
    );
    assert_eq!(
        link_of(&db, EntityKind::Test, test.id).await.number,
        Some(14),
        "a refused url leaves the link alone"
    );
}

#[tokio::test]
async fn a_number_out_of_range_is_the_documented_validation_error() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);

    let too_low = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 0}),
    )
    .await;
    assert_eq!(too_low.status, StatusCode::UNPROCESSABLE_ENTITY);
    let detail = &too_low.json()["detail"][0];
    assert_eq!(detail["type"], json!("greater_than_equal"));
    assert_eq!(detail["loc"], json!(["body", "number"]));
    assert_eq!(detail["input"], json!(0));

    let too_high = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 2_147_483_648_i64}),
    )
    .await;
    assert_eq!(too_high.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        too_high.json()["detail"][0]["type"],
        json!("less_than_equal")
    );

    let not_an_integer = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": "twelve"}),
    )
    .await;
    assert_eq!(not_an_integer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        not_an_integer.json()["detail"][0]["type"],
        json!("int_parsing")
    );
    assert_eq!(
        not_an_integer.json()["detail"][0]["loc"],
        json!(["body", "number"])
    );

    for body in [
        json!({"number": -1}),
        json!({}),
        json!({"number": 1, "url": "x".repeat(2049)}),
    ] {
        let reply = put(&app, &format!("/api/tests/{}/issue", test.id), &body).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
}

#[tokio::test]
async fn a_body_that_is_not_json_is_a_model_attributes_error() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);

    let reply = request_with_headers(
        &app,
        Method::PUT,
        &format!("/api/tests/{}/issue", test.id),
        &json_headers(&app),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let detail = &reply.json()["detail"][0];
    assert_eq!(detail["type"], json!("missing"));
    assert_eq!(detail["loc"], json!(["body"]));
}

#[tokio::test]
async fn unlinking_clears_both_halves_and_every_flag() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);

    put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE issue_links SET checked_at = now(), fixed_noted_at = now(), \
             filed = TRUE, state = 'declined' WHERE test_case_id = $1",
            [test.id.into()],
        ))
        .await
        .expect("the link's flags write");

    let (reply, logged) =
        CapturedLog::during_call(delete(&app, &format!("/api/tests/{}/issue", test.id))).await;
    assert_eq!(reply.status, StatusCode::OK);
    let unlinked = logged
        .lines()
        .find(|line| line.contains("unlinked an issue"))
        .expect("the unlink is logged");
    assert!(unlinked.contains("acme/app"), "{unlinked}");
    assert!(unlinked.contains("number=12"), "{unlinked}");
    let body = reply.json();
    assert_eq!(body["issue"], Value::Null);
    let link = link_of(&db, EntityKind::Test, test.id).await;
    let (number, filed, checked, closed, noted) = (
        link.number,
        link.filed,
        link.checked(),
        link.closed,
        link.noted(),
    );
    assert_eq!(number, None);
    assert_eq!(filed, None, "an unlinked row carries no provenance");
    assert!(!checked);
    assert!(!closed);
    assert!(!noted);

    // A Test with no link unlinks just as well, and logs nothing.
    let again = delete(&app, &format!("/api/tests/{}/issue", test.id)).await;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.json()["issue"], Value::Null);
}

#[tokio::test]
async fn an_unknown_test_or_job_is_a_404_naming_its_kind() {
    let db = TestDb::new().await.expect("a test database");
    let app = test_app(&db);

    let missing_test = put(&app, "/api/tests/999/issue", &json!({"number": 12})).await;
    assert_eq!(missing_test.status, StatusCode::NOT_FOUND);
    assert_eq!(missing_test.json()["detail"], json!("Test not found"));

    let missing_test_delete = delete(&app, "/api/tests/999/issue").await;
    assert_eq!(missing_test_delete.status, StatusCode::NOT_FOUND);
    assert_eq!(
        missing_test_delete.json()["detail"],
        json!("Test not found")
    );

    let missing_job = delete(&app, "/api/jobs/999/issue").await;
    assert_eq!(missing_job.status, StatusCode::NOT_FOUND);
    assert_eq!(missing_job.json()["detail"], json!("Job not found"));

    let missing_job_put = put(&app, "/api/jobs/999/issue", &json!({"number": 1})).await;
    assert_eq!(missing_job_put.status, StatusCode::NOT_FOUND);
    assert_eq!(missing_job_put.json()["detail"], json!("Job not found"));
}

#[tokio::test]
async fn a_job_of_another_pipeline_provider_can_link_an_issue() {
    let db = TestDb::new().await.expect("a test database");
    let _ = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let github = make_pipeline()
        .repo("acme/app")
        .provider("github")
        .create(&db)
        .await;
    let job = make_job(&github).name("unit").create(&db).await;
    let gitlab = make_pipeline()
        .repo("acme/app")
        .provider("gitlab")
        .name(".gitlab-ci.yml")
        .create(&db)
        .await;
    let other = make_job(&gitlab).name("deploy").create(&db).await;
    let app = test_app(&db);

    let linked = put(
        &app,
        &format!("/api/jobs/{}/issue", job.id),
        &json!({"number": 20}),
    )
    .await;
    assert_eq!(linked.status, StatusCode::OK);
    assert_eq!(
        linked.json()["issue"]["url"],
        json!("https://github.com/acme/app/issues/20")
    );

    let linked_other = put(
        &app,
        &format!("/api/jobs/{}/issue", other.id),
        &json!({"number": 22}),
    )
    .await;
    assert_eq!(linked_other.status, StatusCode::OK);
    assert_eq!(
        link_of(&db, EntityKind::Job, other.id).await.number,
        Some(22),
        "a Job from another CI provider links too"
    );

    let unlinked = delete(&app, &format!("/api/jobs/{}/issue", other.id)).await;
    assert_eq!(unlinked.status, StatusCode::OK);
    assert_eq!(unlinked.json()["issue"], Value::Null);
}

#[tokio::test]
async fn a_linked_test_is_what_the_leaderboard_and_its_filter_list() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);

    put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;

    let listed = get_as(
        &app,
        "/api/tests?repo=acme/app&has_issue=true&include_stable=true",
    )
    .await;
    assert_eq!(listed.status, StatusCode::OK);
    assert_eq!(listed.json()["total"], json!(1));
    assert_eq!(listed.json()["items"][0]["issue"]["key"], json!("12"));

    delete(&app, &format!("/api/tests/{}/issue", test.id)).await;
    let after = get_as(
        &app,
        "/api/tests?repo=acme/app&has_issue=true&include_stable=true",
    )
    .await;
    assert_eq!(after.json()["total"], json!(0));
    assert_eq!(after.json()["items"], json!([]));
}

#[tokio::test]
async fn a_linked_and_an_unlinked_test_are_answered_as_they_are_stored() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);

    // The entry for `test_id` in one leaderboard page.
    let stored_row_of = |page: &Value, test_id: i32| -> Value {
        page.get("items")
            .and_then(|value| value.as_array())
            .expect("items is a list")
            .iter()
            .find(|item| item.get("id") == Some(&json!(test_id)))
            .expect("the written Test still lists")
            .clone()
    };

    let linked = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 42}),
    )
    .await;
    assert_eq!(linked.status, StatusCode::OK, "{}", linked.text());
    assert_eq!(
        linked.json()["issue"],
        json!({
            "tracker": "GitHub",
            "tracker_kind": "github",
            "key": "42",
            "url": "https://github.com/acme/app/issues/42",
            "state": "open",
        })
    );

    // The whole answer, not just the three columns: the leaderboard reads the
    // same row after the write, and the two must agree field for field. The
    // factory leaves the score at 0 with no Score history, so `trend` is null
    // on both sides.
    let page = get_as(&app, "/api/tests?repo=acme/app&include_stable=true").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text());
    let page = page.json();
    assert_eq!(
        linked.json(),
        stored_row_of(&page, test.id),
        "the link answers the row the leaderboard then serves"
    );

    let unlinked = delete(&app, &format!("/api/tests/{}/issue", test.id)).await;
    assert_eq!(unlinked.status, StatusCode::OK, "{}", unlinked.text());
    assert_eq!(unlinked.json()["issue"], Value::Null);

    let page = get_as(&app, "/api/tests?repo=acme/app&include_stable=true").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text());
    let page = page.json();
    assert_eq!(
        unlinked.json(),
        stored_row_of(&page, test.id),
        "the unlink answers the row the leaderboard then serves"
    );
}

/// Waits until the background refusal write records the denied entry for `action`.
async fn wait_for_denied_audit(db: &TestDb, action: &'static str, test_id: i32) {
    let sql = "SELECT count(*) AS total FROM audit_events \
               WHERE action = $1 AND outcome = 'denied' AND target = $2";
    wait_until("the refused write's audit entry lands", || async move {
        let row = db
            .connection()
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [
                    DbValue::from(action.to_owned()),
                    DbValue::from(format!("test:{test_id}")),
                ],
            ))
            .await
            .expect("the audit count runs")
            .expect("one row");
        row.try_get::<i64>("", "total").expect("a total") == 1
    })
    .await;
}

/// Whether the Test's own row is present.
async fn test_row_exists(db: &TestDb, id: i32) -> bool {
    db.connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT id FROM test_cases WHERE id = $1",
            [DbValue::from(id)],
        ))
        .await
        .expect("the Test row reads")
        .is_some()
}

/// Makes the Test vanish after a link write's own audit entry lands: the delete
/// that commits between a write and the row that write reads back. Only the
/// success entry matches: a refused write's denied entry is written later on
/// another connection, and its delete would commit. The link engines' re-read
/// is then the read that finds nothing.
async fn vanish_after_issue_write(db: &TestDb, test_id: i32) {
    for statement in [
        format!(
            "CREATE FUNCTION drop_issue_test() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN IF NEW.action IN ('issue.link', 'issue.unlink') \
               AND NEW.outcome = 'ok' AND NEW.target = 'test:{test_id}' THEN \
               DELETE FROM test_cases WHERE id = {test_id}; END IF; \
             RETURN NULL; END; $$"
        ),
        "CREATE TRIGGER drop_issue_test AFTER INSERT ON audit_events \
         FOR EACH ROW EXECUTE FUNCTION drop_issue_test()"
            .to_owned(),
    ] {
        db.connection()
            .execute_unprepared(statement.as_str())
            .await
            .expect("the vanish trigger installs");
    }
}

/// The link write's re-read answering no row is the same 404 the first read gives,
/// and its transaction rolls back: nothing is stored and nothing is deleted.
#[tokio::test]
async fn a_link_whose_row_vanishes_before_the_read_back_is_a_404_that_stores_nothing() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);
    vanish_after_issue_write(&db, test.id).await;

    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 42}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
    assert_eq!(reply.json()["detail"], json!("Test not found"));
    wait_for_denied_audit(&db, "issue.link", test.id).await;
    // The re-read found no row, so the engine rolled its transaction back: the row
    // the trigger deleted is back, and it holds no link.
    assert_eq!(
        link_of(&db, EntityKind::Test, test.id).await.number,
        None,
        "the rolled-back link stores no number"
    );
    assert!(
        test_row_exists(&db, test.id).await,
        "the Test is still there to say so"
    );
}

#[tokio::test]
async fn an_unlink_whose_row_vanishes_before_the_read_back_leaves_the_link_standing() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    // Stamped before the trigger, so the staged link is what the rolled-back
    // unlink must leave behind.
    stamp_link(&db, EntityKind::Test, test.id, stamp().number(42)).await;
    let app = test_app(&db);
    vanish_after_issue_write(&db, test.id).await;

    let reply = delete(&app, &format!("/api/tests/{}/issue", test.id)).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
    assert_eq!(reply.json()["detail"], json!("Test not found"));
    wait_for_denied_audit(&db, "issue.unlink", test.id).await;
    assert_eq!(
        link_of(&db, EntityKind::Test, test.id).await.number,
        Some(42),
        "the rolled-back unlink clears nothing"
    );
}

#[tokio::test]
async fn the_link_routes_need_the_token() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);

    for (method, uri) in [
        (Method::PUT, format!("/api/tests/{}/issue", test.id)),
        (Method::DELETE, format!("/api/tests/{}/issue", test.id)),
        (Method::PUT, format!("/api/jobs/{}/issue", test.id)),
        (Method::DELETE, format!("/api/jobs/{}/issue", test.id)),
    ] {
        let reply = flakeradar_test_support::request(&app.app, method, &uri).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{uri}");
        assert_eq!(reply.json()["detail"], json!("Authentication required"));
    }

    let wrong = request_with_headers(
        &app,
        Method::PUT,
        &format!("/api/tests/{}/issue", test.id),
        &[("X-API-Key", "wrong")],
    )
    .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert_eq!(link_of(&db, EntityKind::Test, test.id).await.number, None);
}

#[tokio::test]
async fn a_path_parameter_that_is_not_an_id_is_the_path_validation_error() {
    let db = TestDb::new().await.expect("a test database");
    let app = test_app(&db);

    let reply = put(&app, "/api/tests/abc/issue", &json!({"number": 12})).await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let detail = &reply.json()["detail"][0];
    assert_eq!(detail["type"], json!("int_parsing"));
    assert_eq!(detail["loc"], json!(["path", "test_id"]));
    assert!(
        detail["input"].is_string(),
        "the refused path value is reported"
    );
}

#[tokio::test]
async fn replacing_a_link_puts_it_back_at_the_front_of_the_sync_rotation() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);

    put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    let tracker_id = trackers::list_trackers(db.connection())
        .await
        .expect("trackers read")
        .into_iter()
        .find(|tracker| tracker.is_default)
        .expect("a default Tracker")
        .id;
    let rows = flakeradar_db::issue_links::linked_for_check(
        db.connection(),
        EntityKind::Test,
        tracker_id,
        10,
    )
    .await
    .expect("the rotation list reads");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, "12");
    assert_eq!(rows[0].destination, "acme/app");

    delete(&app, &format!("/api/tests/{}/issue", test.id)).await;
    let empty = flakeradar_db::issue_links::linked_for_check(
        db.connection(),
        EntityKind::Test,
        tracker_id,
        10,
    )
    .await
    .expect("the rotation list reads");
    assert!(empty.is_empty(), "an unlinked row has nothing to look up");
}

#[tokio::test]
async fn the_same_number_in_another_destination_is_a_conflict_unless_replaced() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);
    let first = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    trackers::assign_repo(
        db.connection(),
        "acme/app",
        &RepoAssignmentChoice {
            use_default_tracker: true,
            tracker_id: None,
            destination: Some("acme/triage".to_owned()),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the Repo destination changes");

    let conflict = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(conflict.status, StatusCode::CONFLICT, "{}", conflict.text());
    let replaced = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.text());
    assert_eq!(
        replaced.json()["issue"]["url"],
        json!("https://github.com/acme/triage/issues/12")
    );
}

#[tokio::test]
async fn the_same_number_on_another_tracker_is_a_conflict_unless_replaced() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);
    let other = make_tracker()
        .name("Other")
        .is_default(false)
        .create(&db)
        .await;
    let first = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    trackers::assign_repo(
        db.connection(),
        "acme/app",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(other.id),
            destination: Some("acme/app".to_owned()),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the Repo assignment changes");
    let conflict = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(conflict.status, StatusCode::CONFLICT, "{}", conflict.text());
    let replaced = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.text());
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT tracker_id FROM issue_links WHERE test_case_id = $1",
            [test.id.into()],
        ))
        .await
        .expect("the link row reads")
        .expect("the link row exists");
    let stored: i32 = sea_orm::TryGetable::try_get(&row, "", "tracker_id").expect("a tracker id");
    assert_eq!(
        stored, other.id,
        "the replacement moves to the assigned Tracker"
    );
}

#[tokio::test]
async fn a_mixed_case_destination_accepts_its_own_issue_url() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);
    trackers::assign_repo(
        db.connection(),
        "acme/app",
        &RepoAssignmentChoice {
            use_default_tracker: true,
            tracker_id: None,
            destination: Some("Acme/Triage".to_owned()),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the Repo destination changes");
    let expected = "https://github.com/Acme/Triage/issues/12";
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12, "url": expected}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["issue"]["url"], json!(expected));
}

#[tokio::test]
async fn a_link_route_refuses_a_disabled_tracker_with_422() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    trackers::set_tracker_enabled(
        db.connection(),
        tracker_id,
        false,
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("disables")
    .expect("exists");
    let app = test_app(&db);
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        reply.text().contains("the Repo's Tracker is disabled"),
        "{}",
        reply.text()
    );
}

#[tokio::test]
async fn a_link_route_builds_the_url_on_a_stub_tracker_address() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);
    let id = trackers::reserve_tracker_id(db.connection())
        .await
        .expect("an id is reserved");
    let tracker = trackers::insert_tracker(
        db.connection(),
        id,
        &NewTracker {
            name: "Stub".to_owned(),
            kind: TrackerKind::GitHub,
            address: "http://127.0.0.1:9/prefix/".to_owned(),
            issue_label: "flakeradar".to_owned(),
            declined_label: "wontfix".to_owned(),
            default_destination: None,
            enabled: true,
            is_default: false,
            credential: None,
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the Tracker inserts");
    trackers::assign_repo(
        db.connection(),
        "acme/app",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(tracker.id),
            destination: None,
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the Repo assignment stores");
    let expected = "http://127.0.0.1:9/prefix/acme/app/issues/9";
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 9, "url": expected}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["issue"]["url"], json!(expected));
}

#[tokio::test]
async fn posting_to_a_link_route_is_a_method_error_with_the_allow_header() {
    let db = TestDb::new().await.expect("a test database");
    let app = test_app(&db);

    let reply = flakeradar_test_support::post(
        &app.app,
        "/api/tests/1/issue",
        &[("X-API-Key", &app.token)],
        "",
    )
    .await;
    assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(reply.json()["detail"], json!("Method Not Allowed"));
}

#[tokio::test]
async fn linking_a_job_issue_stores_the_number_and_url() {
    let db = TestDb::new().await.expect("a test database");
    let job = one_job(&db).await;
    let app = test_app(&db);

    let reply = put(
        &app,
        &format!("/api/jobs/{}/issue", job.id),
        &json!({"number": 42}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let body = reply.json();
    assert_eq!(body["id"], json!(job.id));
    assert_eq!(
        body["issue"],
        json!({
            "tracker": "GitHub",
            "tracker_kind": "github",
            "key": "42",
            "url": "https://github.com/acme/app/issues/42",
            "state": "open",
        })
    );

    let link = link_of(&db, EntityKind::Job, job.id).await;
    let (number, filed, checked, closed, noted) = (
        link.number,
        link.filed,
        link.checked(),
        link.closed,
        link.noted(),
    );
    assert_eq!(number, Some(42));
    assert_eq!(filed, Some(false), "a human linked it, not FlakeRadar");
    assert!(!checked, "a fresh link is checked first");
    assert!(!closed);
    assert!(!noted);

    let history = get_as(&app, &format!("/api/jobs/{}/history", job.id)).await;
    assert_eq!(history.json()["job"]["issue"]["key"], json!("42"));
}

#[tokio::test]
async fn a_job_link_conflict_needs_replace() {
    let db = TestDb::new().await.expect("a test database");
    let job = one_job(&db).await;
    stamp_link(
        &db,
        EntityKind::Job,
        job.id,
        stamp().number_filed_elsewhere(4),
    )
    .await;
    let app = test_app(&db);

    let conflict = put(
        &app,
        &format!("/api/jobs/{}/issue", job.id),
        &json!({"number": 5}),
    )
    .await;
    assert_eq!(conflict.status, StatusCode::CONFLICT);
    assert_eq!(
        conflict.json()["detail"],
        json!("Job already links issue #4; pass replace=true to replace it")
    );

    let replaced = put(
        &app,
        &format!("/api/jobs/{}/issue?replace=true", job.id),
        &json!({"number": 5}),
    )
    .await;
    assert_eq!(replaced.status, StatusCode::OK);
    assert_eq!(replaced.json()["issue"]["key"], json!("5"));
    assert_eq!(link_of(&db, EntityKind::Job, job.id).await.number, Some(5));
}

#[tokio::test]
async fn the_same_job_number_keeps_the_check_stamp() {
    let db = TestDb::new().await.expect("a test database");
    let job = one_job(&db).await;
    stamp_link(
        &db,
        EntityKind::Job,
        job.id,
        stamp().number_filed_elsewhere(5).checked(),
    )
    .await;
    let app = test_app(&db);
    let before = link_of(&db, EntityKind::Job, job.id).await;
    assert!(before.checked(), "a seeded link is already checked");

    let reply = put(
        &app,
        &format!("/api/jobs/{}/issue", job.id),
        &json!({"number": 5}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["issue"]["key"], json!("5"));
    let after = link_of(&db, EntityKind::Job, job.id).await;
    assert_eq!(after.number, Some(5));
    assert_eq!(
        after.checked_at, before.checked_at,
        "a same-number link keeps the stamp it just checked"
    );
}

#[tokio::test]
async fn a_job_url_must_be_the_issue_in_its_own_repo() {
    let db = TestDb::new().await.expect("a test database");
    let job = one_job(&db).await;
    let app = test_app(&db);

    let refused = put(
        &app,
        &format!("/api/jobs/{}/issue", job.id),
        &json!({"number": 6, "url": "https://github.com/other/repo/issues/6"}),
    )
    .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        refused.json()["detail"],
        json!(
            "url must be https://github.com/acme/app/issues/6: the issue must be in the Job's Destination"
        )
    );
    assert_eq!(link_of(&db, EntityKind::Job, job.id).await.number, None);

    let accepted = put(
        &app,
        &format!("/api/jobs/{}/issue", job.id),
        &json!({"number": 6, "url": "https://github.com/acme/app/issues/6"}),
    )
    .await;
    assert_eq!(accepted.status, StatusCode::OK);
}

#[tokio::test]
async fn unlinking_a_job_clears_both_halves_and_its_provenance() {
    let db = TestDb::new().await.expect("a test database");
    let job = one_job(&db).await;
    stamp_link(
        &db,
        EntityKind::Job,
        job.id,
        stamp().number_filed_elsewhere(8).checked().closed(),
    )
    .await;
    let app = test_app(&db);

    let reply = delete(&app, &format!("/api/jobs/{}/issue", job.id)).await;
    assert_eq!(reply.status, StatusCode::OK);
    let body = reply.json();
    assert_eq!(body["issue"], Value::Null);
    let link = link_of(&db, EntityKind::Job, job.id).await;
    let (number, filed, checked, closed, noted) = (
        link.number,
        link.filed,
        link.checked(),
        link.closed,
        link.noted(),
    );
    assert_eq!(number, None);
    assert_eq!(filed, None, "an unlinked row carries no provenance");
    assert!(!checked);
    assert!(!closed);
    assert!(!noted);

    let again = delete(&app, &format!("/api/jobs/{}/issue", job.id)).await;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.json()["issue"], Value::Null);
}

#[tokio::test]
#[expect(
    clippy::panic,
    reason = "the test names the arm that must not happen when the engine answers"
)]
async fn the_link_engine_refuses_with_its_status_and_links() {
    use flakeradar_core::model::EntityKind;
    use flakeradar_db::issue_links::LinkError;
    use flakeradar_db::issue_links::{IssueLinkError, link_issue};

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let reads = settings(&[]).reads(system_clock());

    let refused = link_issue(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        EntityKind::Test,
        i64::from(test.id),
        0,
        None,
        false,
        &reads,
    )
    .await;
    let LinkError::Refused(error) = refused.expect_err("a zero number is refused") else {
        panic!("the engine refuses, not fails");
    };
    assert_eq!(
        error,
        IssueLinkError::NotLinkable("number must be between 1 and 2147483647".to_owned())
    );
    // The refusal's kind decides the status at the front door, not in the engine.
    assert_eq!(
        flakeradar::error::RouteError::Refused(error).status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        flakeradar::error::RouteError::Refused(IssueLinkError::NotFound(String::new())).status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        flakeradar::error::RouteError::Refused(IssueLinkError::Conflict(String::new())).status(),
        StatusCode::CONFLICT
    );

    let (linked, logged) = CapturedLog::during_call(link_issue(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        EntityKind::Test,
        i64::from(test.id),
        11,
        None,
        false,
        &reads,
    ))
    .await;
    let linked = linked.expect("a valid number links");
    let linked_line = logged
        .lines()
        .find(|line| line.contains("linked an issue"))
        .expect("the link is logged");
    assert!(linked_line.contains("acme/app"), "{linked_line}");
    assert!(linked_line.contains("number=11"), "{linked_line}");
    let flakeradar_db::issue_links::LinkedOut::Test(out) = linked else {
        panic!("a Test target answers a Test");
    };
    assert_eq!(
        out.issue.as_ref().map(|issue| issue.key.as_str()),
        Some("11")
    );
}

#[tokio::test]
async fn a_failed_link_query_answers_the_plain_text_500() {
    let db = TestDb::new().await.expect("a test database");
    db.connection()
        .execute_unprepared("DROP TABLE test_cases CASCADE")
        .await
        .expect("the table is dropped");
    let reply = put(&test_app(&db), "/api/tests/1/issue", &json!({"number": 3})).await;
    assert_eq!(reply.status, 500);
    assert_eq!(reply.text(), "Internal Server Error");
    assert_eq!(
        reply.header("content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
}

#[tokio::test]
async fn a_link_write_that_fails_midway_is_a_500() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    // The reads all succeed and only the write is refused: a trigger that raises
    // on the row's UPDATE is what a write the server rejects behaves as.
    for statement in [
        "CREATE FUNCTION refuse_link_write() RETURNS trigger AS $$ BEGIN \
         RAISE EXCEPTION 'the link write is broken'; END; $$ LANGUAGE plpgsql",
        "CREATE TRIGGER refuse_link_write BEFORE INSERT ON issue_links \
         FOR EACH ROW EXECUTE FUNCTION refuse_link_write()",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the trigger installs");
    }

    let reply = put(
        &test_app(&db),
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(reply.status, 500);
    assert_eq!(reply.text(), "Internal Server Error");
    assert_eq!(
        link_of(&db, EntityKind::Test, test.id).await.number,
        None,
        "the refused write stores no link"
    );
}

#[tokio::test]
async fn a_link_body_that_fails_while_it_is_read_is_a_500() {
    let db = TestDb::new().await.expect("a test database");
    let stream = futures_util::stream::iter(vec![
        Ok(axum::body::Bytes::from_static(b"{\"number\":")),
        Err(std::io::Error::other("the client went away")),
    ]);
    let app = test_app(&db);
    let request = axum::http::Request::builder()
        .method(Method::PUT)
        .uri("/api/tests/1/issue")
        .header("X-API-Key", &app.token)
        .header("Content-Type", "application/json")
        .body(axum::body::Body::from_stream(stream))
        .expect("the fixture request builds");
    let reply = send(&app.app, request).await;
    assert_eq!(reply.status, 500);
    assert!(
        reply.text().contains("Reading the request body failed"),
        "{}",
        reply.text()
    );
}

/// A stored close survives until a new link clears it, and `reopenable` answers
/// only the rows that still hold one.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test stages three Repos and checks both clearing a close and the reopen read"
)]
async fn a_new_link_clears_a_stored_close_and_reopenable_reads_what_remains() {
    use std::collections::BTreeMap;

    use chrono::{TimeZone as _, Utc};
    use flakeradar_db::issue_links::{
        IssueTarget, NewFiledLink, ReopenTarget, reopenable, store_filed_link,
    };

    let db = TestDb::new().await.expect("a test database");
    let mut rows = Vec::new();
    for repo in ["acme/kept", "acme/refiled", "acme/relinked"] {
        let project = make_project()
            .repo(repo)
            .project("default")
            .create(&db)
            .await;
        let test = make_test_case(&project)
            .name("test_total")
            .classname("tests.test_cart")
            .create(&db)
            .await;
        rows.push(test.id);
    }
    let kept = rows[0];
    let refiled = rows[1];
    let relinked = rows[2];
    let instant = Utc.with_ymd_and_hms(2001, 2, 3, 4, 5, 6).unwrap();
    for id in [kept, refiled, relinked] {
        stamp_link(
            &db,
            EntityKind::Test,
            id,
            stamp().last_closed(12, instant.fixed_offset()),
        )
        .await;
    }

    // FlakeRadar files a new issue over the stored close.
    store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: refiled,
        },
        NewFiledLink::from_number(13),
        instant,
    )
    .await
    .expect("the filed link stores");
    // A person links a new issue over the stored close.
    let reply = put(
        &test_app(&db),
        &format!("/api/tests/{relinked}/issue?replace=true"),
        &json!({"number": 14}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);

    for (id, what) in [(refiled, "a filed link"), (relinked, "a person's link")] {
        let link = link_of(&db, EntityKind::Test, id).await;
        assert_eq!(
            link.last_closed_number, None,
            "{what} clears the stored close"
        );
        assert_eq!(
            link.last_closed_at, None,
            "{what} clears the close's instant"
        );
    }
    assert_eq!(
        link_of(&db, EntityKind::Test, kept)
            .await
            .last_closed_number,
        Some(12),
        "a row nobody re-links keeps its stored close"
    );

    let tracker_id = trackers::list_trackers(db.connection())
        .await
        .expect("trackers read")
        .into_iter()
        .find(|tracker| tracker.is_default)
        .expect("a default Tracker")
        .id;
    let targets: BTreeMap<i32, ReopenTarget> = [
        (kept, "acme/kept"),
        (refiled, "acme/refiled"),
        (relinked, "acme/relinked"),
    ]
    .into_iter()
    .map(|(id, destination)| {
        (
            id,
            ReopenTarget {
                tracker_id,
                destination: destination.to_owned(),
            },
        )
    })
    .collect();
    let found = reopenable(db.connection(), EntityKind::Test, &targets, 7, instant)
        .await
        .expect("the read answers");
    assert_eq!(
        found.keys().copied().collect::<Vec<_>>(),
        vec![kept],
        "only the row nobody relinked keeps its close"
    );
    assert_eq!(found[&kept].key, "12");

    let empty = reopenable(
        db.connection(),
        EntityKind::Test,
        &BTreeMap::new(),
        7,
        instant,
    )
    .await
    .expect("the empty read answers");
    assert!(empty.is_empty());
}

#[tokio::test]
async fn a_failed_unlink_query_answers_the_plain_text_500() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    db.connection()
        .execute_unprepared("DROP TABLE issue_links CASCADE")
        .await
        .expect("the table is dropped");
    let reply = delete(&test_app(&db), &format!("/api/tests/{}/issue", test.id)).await;
    assert_eq!(reply.status, 500);
    assert_eq!(reply.text(), "Internal Server Error");
}

#[tokio::test]
async fn linking_a_repo_that_uses_no_tracker_is_not_linkable() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    db.connection()
        .execute_unprepared(
            "UPDATE repos SET use_default_tracker = false, tracker_id = NULL \
             WHERE name = 'acme/app'",
        )
        .await
        .expect("the Repo uses no Tracker");
    let reply = put(
        &test_app(&db),
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(reply.json()["detail"], json!("the Repo uses no Tracker"));
}

/// An app over `db` with an encryption key and a write token.
fn credential_app(db: &TestDb) -> TestApp {
    let token = sign_in(db, AccessLevel::Write, None).token;
    TestApp {
        app: flakeradar_test_support::app(
            db,
            &[(
                "FLAKERADAR_ENCRYPTION_KEY",
                flakeradar_test_support::TEST_KEY,
            )],
        ),
        token,
    }
}

/// Configures the default GitHub Tracker with `address` and a credential.
async fn credential_tracker(db: &TestDb, address: &str) {
    use flakeradar::totp_key::TotpKeys;
    use flakeradar::trackers::credential::{self, TrackerToken};
    use flakeradar_db::trackers::TrackerPatch;
    use flakeradar_test_support::{FIXTURE_INSTANT, TEST_KEY};

    let id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let _ = trackers::update_tracker(
        db.connection(),
        id,
        &TrackerPatch {
            address: Some(address.trim_end_matches('/').to_owned()),
            ..TrackerPatch::default()
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the Tracker updates")
    .expect("the Tracker exists");
    let keys = TotpKeys::from_map(
        &std::iter::once(("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect(),
    )
    .expect("the test keys");
    let key = keys.current.as_ref().expect("the current key");
    let sealed = credential::seal(key, id, &TrackerToken::new("ghs_link_secret"))
        .expect("the credential seals");
    let _ = trackers::replace_tracker_credential(db.connection(), id, &sealed, FIXTURE_INSTANT)
        .await
        .expect("the credential stores");
}

#[tokio::test]
async fn a_credentialled_link_reads_the_issue_by_key_or_url_before_storing() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = MockServer::start().await;
    let url = format!("{}/acme/app/issues/12", server.uri());
    let issue_body = json!({"number": 12, "state": "open", "html_url": url});
    for _ in 0..4 {
        Mock::given(method("GET"))
            .and(path("/repos/acme/app/issues/12"))
            .respond_with(ResponseTemplate::new(200).set_body_json(issue_body.clone()))
            .mount(&server)
            .await;
    }
    credential_tracker(&db, &server.uri()).await;
    let app = credential_app(&db);

    let by_key = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"key": "#12"}),
    )
    .await;
    assert_eq!(by_key.status, StatusCode::OK, "{}", by_key.text());
    assert_eq!(by_key.json()["issue"]["key"], json!("12"));
    assert_eq!(by_key.json()["issue"]["url"], json!(url));
    assert_eq!(
        server.received_requests().await.expect("record").len(),
        1,
        "the credentialled link reads the issue first"
    );

    let by_url = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"url": url}),
    )
    .await;
    assert_eq!(by_url.status, StatusCode::OK, "{}", by_url.text());
    assert_eq!(by_url.json()["issue"]["key"], json!("12"));
    assert_eq!(server.received_requests().await.expect("record").len(), 2);

    let outside = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"url": format!("{}/other/repo/issues/12", server.uri())}),
    )
    .await;
    assert_eq!(
        outside.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        outside.text()
    );
    assert_eq!(
        server.received_requests().await.expect("record").len(),
        2,
        "an issue outside the Repo sends no request"
    );
}

#[tokio::test]
async fn a_credentialled_link_answers_503_when_the_tracker_is_down() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues/12"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"message": "boom"})))
        .mount(&server)
        .await;
    credential_tracker(&db, &server.uri()).await;
    let app = credential_app(&db);
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"key": "12"}),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.text()
    );
    assert!(reply.text().contains("not stored"), "{}", reply.text());
    assert_eq!(link_of(&db, EntityKind::Test, test.id).await.number, None);
}

#[tokio::test]
async fn a_link_route_accepts_a_url_without_a_number_on_a_forge_without_credential() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"url": "https://github.com/acme/app/issues/14/"}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["issue"]["key"], json!("14"));
    assert_eq!(
        reply.json()["issue"]["url"],
        json!("https://github.com/acme/app/issues/14")
    );
}

/// Configures the default Tracker as a credentialled plugin for Destination QA.
async fn credential_plugin_tracker(db: &TestDb, address: &str) -> i32 {
    use flakeradar::totp_key::TotpKeys;
    use flakeradar::trackers::credential::{self, TrackerToken};
    use flakeradar_db::trackers::TrackerPatch;
    use flakeradar_test_support::{FIXTURE_INSTANT, TEST_KEY};

    let id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let _ = trackers::update_tracker(
        db.connection(),
        id,
        &TrackerPatch {
            kind: Some(TrackerKind::Plugin),
            address: Some(address.trim_end_matches('/').to_owned()),
            default_destination: Some(Some("QA".to_owned())),
            ..TrackerPatch::default()
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the Tracker updates")
    .expect("the Tracker exists");
    let keys = TotpKeys::from_map(
        &std::iter::once(("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect(),
    )
    .expect("the test keys");
    let key = keys.current.as_ref().expect("the current key");
    let sealed = credential::seal(key, id, &TrackerToken::new("plugin-link-secret"))
        .expect("the credential seals");
    let _ = trackers::replace_tracker_credential(db.connection(), id, &sealed, FIXTURE_INSTANT)
        .await
        .expect("the credential stores");
    id
}

struct PluginFindResponder;

impl wiremock::Respond for PluginFindResponder {
    fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
        use wiremock::ResponseTemplate;
        let body: Value = serde_json::from_slice(&request.body).expect("JSON find body");
        let inside = body.get("key") == Some(&json!("QA-12"))
            || body.get("url") == Some(&json!("https://jira.example/browse/QA-12"));
        if inside {
            ResponseTemplate::new(200).set_body_json(json!({
                "id": "100",
                "key": "QA-12",
                "url": "https://jira.example/browse/QA-12",
                "state": "open",
                "close_reason": "none"
            }))
        } else {
            ResponseTemplate::new(404).set_body_json(json!({
                "type": "about:blank",
                "title": "Not Found",
                "status": 404,
                "detail": "the issue is outside QA"
            }))
        }
    }
}

#[tokio::test]
async fn a_plugin_link_uses_find_by_key_or_url_without_another_project_call() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer};

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/issues/find"))
        .respond_with(PluginFindResponder)
        .mount(&server)
        .await;
    credential_plugin_tracker(&db, &server.uri()).await;
    let app = credential_app(&db);

    let by_key = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"key": "QA-12"}),
    )
    .await;
    assert_eq!(by_key.status, StatusCode::OK, "{}", by_key.text());
    assert_eq!(by_key.json()["issue"]["tracker_kind"], json!("plugin"));
    assert_eq!(by_key.json()["issue"]["key"], json!("QA-12"));
    assert_eq!(
        by_key.json()["issue"]["url"],
        json!("https://jira.example/browse/QA-12")
    );
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).expect("JSON");
    assert_eq!(body, json!({"destination": "QA", "key": "QA-12"}));

    let by_url = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"url": "https://jira.example/browse/QA-12"}),
    )
    .await;
    assert_eq!(by_url.status, StatusCode::OK, "{}", by_url.text());
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 2);
    let body: Value = serde_json::from_slice(&requests[1].body).expect("JSON");
    assert_eq!(
        body,
        json!({"destination": "QA", "url": "https://jira.example/browse/QA-12"})
    );

    let outside = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"key": "missing"}),
    )
    .await;
    assert_eq!(
        outside.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        outside.text()
    );
    assert!(
        outside.text().contains("the issue is outside QA"),
        "{}",
        outside.text()
    );
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 3, "no second project call is sent");
    let body: Value = serde_json::from_slice(&requests[2].body).expect("JSON");
    assert_eq!(body, json!({"destination": "QA", "key": "missing"}));
}

#[tokio::test]
async fn a_plugin_link_by_number_sends_the_number_as_its_key() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/issues/find"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "100",
            "key": "QA-12",
            "url": "https://jira.example/browse/QA-12",
            "state": "open",
            "close_reason": "none"
        })))
        .mount(&server)
        .await;
    credential_plugin_tracker(&db, &server.uri()).await;
    let app = credential_app(&db);
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["issue"]["key"], json!("QA-12"));
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).expect("JSON");
    assert_eq!(body, json!({"destination": "QA", "key": "12"}));
}

#[tokio::test]
#[expect(
    clippy::panic,
    reason = "the test names the arm that must not happen when the service answers"
)]
async fn a_plugin_link_refuses_a_blank_url_and_an_out_of_range_number() {
    use flakeradar::trackers::links::{LinkInput, LinkServiceError};
    use flakeradar_db::issue_links::IssueLinkError;
    use flakeradar_db::issue_links::LinkError;
    use wiremock::MockServer;

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = MockServer::start().await;
    credential_plugin_tracker(&db, &server.uri()).await;
    let app = credential_app(&db);
    let blank = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"url": "   "}),
    )
    .await;
    assert_eq!(
        blank.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        blank.text()
    );
    assert_eq!(blank.json()["detail"], json!("a key or a url is required"));

    let settings = settings(&[(
        "FLAKERADAR_ENCRYPTION_KEY",
        flakeradar_test_support::TEST_KEY,
    )]);
    let reads = settings.reads(system_clock());
    let refused = flakeradar::trackers::links::link_issue(
        db.connection(),
        &settings,
        &flakeradar::trackers::http::Http::new().expect("http"),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::cli(),
        None,
        EntityKind::Test,
        i64::from(test.id),
        LinkInput {
            number: Some(0),
            key: None,
            url: None,
        },
        false,
        &reads,
    )
    .await;
    let LinkServiceError::Link(LinkError::Refused(IssueLinkError::NotLinkable(detail))) =
        refused.expect_err("a zero number is refused")
    else {
        panic!("the service refuses");
    };
    assert_eq!(detail, "number must be between 1 and 2147483647");
    assert!(server.received_requests().await.expect("record").is_empty());
}

#[tokio::test]
async fn a_plugin_link_without_a_credential_is_refused_without_a_request() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = wiremock::MockServer::start().await;
    credential_plugin_tracker(&db, &server.uri()).await;
    db.connection()
        .execute_unprepared(
            "UPDATE trackers SET credential_key_id = NULL, credential_nonce = NULL, \
             credential_ciphertext = NULL WHERE is_default",
        )
        .await
        .expect("the credential clears");
    let app = credential_app(&db);
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"key": "QA-12"}),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    assert_eq!(
        reply.json()["detail"],
        json!("the Tracker has no credential")
    );
    assert!(server.received_requests().await.expect("record").is_empty());
}

#[tokio::test]
async fn a_plugin_link_refuses_a_url_that_is_not_absolute_http() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/issues/find"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    credential_plugin_tracker(&db, &server.uri()).await;
    let app = credential_app(&db);
    for (index, bad) in [
        "example.com/QA-1",
        "javascript:alert(1)",
        "ftp://jira.example/browse/QA-12",
        "https://jira.example/browse/QA-12\u{1}",
    ]
    .into_iter()
    .enumerate()
    {
        let reply = put(
            &app,
            &format!("/api/tests/{}/issue?replace=true", test.id),
            &json!({"url": bad}),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{bad}: {}",
            reply.text()
        );
        assert!(
            reply
                .text()
                .contains("url must be an absolute http:// or https:// URL"),
            "case {index}: {}",
            reply.text()
        );
    }
    assert!(server.received_requests().await.expect("record").is_empty());
}

#[tokio::test]
async fn a_gitlab_link_builds_gitlab_urls_and_accepts_work_items_links() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let _ = trackers::update_tracker(
        db.connection(),
        tracker_id,
        &trackers::TrackerPatch {
            kind: Some(TrackerKind::GitLab),
            address: Some("https://gitlab.com".to_owned()),
            ..trackers::TrackerPatch::default()
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the Tracker updates")
    .expect("the Tracker exists");
    let app = test_app(&db);
    let by_key = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"key": "#12"}),
    )
    .await;
    assert_eq!(by_key.status, StatusCode::OK, "{}", by_key.text());
    assert_eq!(by_key.json()["issue"]["key"], json!("#12"));
    assert_eq!(
        by_key.json()["issue"]["url"],
        json!("https://gitlab.com/acme/app/-/issues/12")
    );

    let work_item = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"url": "https://gitlab.com/acme/app/-/work_items/13"}),
    )
    .await;
    assert_eq!(work_item.status, StatusCode::OK, "{}", work_item.text());
    assert_eq!(work_item.json()["issue"]["key"], json!("#13"));

    let outside = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"url": "https://gitlab.com/other/project/-/issues/14"}),
    )
    .await;
    assert_eq!(outside.status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_gitlab_link_by_key_reads_a_nested_destination_and_keeps_its_work_item_url() {
    use flakeradar::totp_key::TotpKeys;
    use flakeradar::trackers::credential::{self, TrackerToken};
    use flakeradar_db::trackers::TrackerPatch;
    use flakeradar_test_support::{FIXTURE_INSTANT, TEST_KEY};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = MockServer::start().await;
    let url = format!("{}/group/sub/app/-/work_items/12", server.uri());
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/group%2Fsub%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 10012,
            "iid": 12,
            "project_id": 4,
            "state": "opened",
            "labels": [],
            "moved_to_id": null,
            "web_url": url,
            "references": {"short": "#12"},
        })))
        .mount(&server)
        .await;
    let id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let _ = trackers::update_tracker(
        db.connection(),
        id,
        &TrackerPatch {
            kind: Some(TrackerKind::GitLab),
            address: Some(server.uri()),
            ..TrackerPatch::default()
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the Tracker updates")
    .expect("the Tracker exists");
    let keys = TotpKeys::from_map(
        &std::iter::once(("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect(),
    )
    .expect("the test keys");
    let sealed = credential::seal(
        keys.current.as_ref().expect("the current key"),
        id,
        &TrackerToken::new("glpat_link_secret"),
    )
    .expect("the credential seals");
    let _ = trackers::replace_tracker_credential(db.connection(), id, &sealed, FIXTURE_INSTANT)
        .await
        .expect("the credential stores");
    trackers::assign_repo(
        db.connection(),
        "acme/app",
        &RepoAssignmentChoice {
            use_default_tracker: true,
            tracker_id: None,
            destination: Some("group/sub/app".to_owned()),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the Repo destination changes");
    let app = credential_app(&db);
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"key": "#12"}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["issue"]["key"], json!("#12"));
    assert_eq!(reply.json()["issue"]["url"], json!(url));
    assert_eq!(
        server.received_requests().await.expect("record")[0]
            .url
            .path(),
        "/api/v4/projects/group%2Fsub%2Fapp/issues/12"
    );
}

#[tokio::test]
async fn a_gitlab_nested_repo_link_accepts_urls_and_strips_the_rest_suffix() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("group/sub/app")
        .project("default")
        .create(&db)
        .await;
    let test = make_test_case(&project)
        .name("nested")
        .classname("tests.test_cart")
        .create(&db)
        .await;
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let _ = trackers::update_tracker(
        db.connection(),
        tracker_id,
        &trackers::TrackerPatch {
            kind: Some(TrackerKind::GitLab),
            address: Some("https://gitlab.example/api/v4".to_owned()),
            ..trackers::TrackerPatch::default()
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the Tracker updates")
    .expect("the Tracker exists");
    let app = test_app(&db);
    let by_url = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"url": "https://gitlab.example/group/sub/app/-/issues/12"}),
    )
    .await;
    assert_eq!(by_url.status, StatusCode::OK, "{}", by_url.text());
    assert_eq!(by_url.json()["issue"]["key"], json!("#12"));
    assert_eq!(
        by_url.json()["issue"]["url"],
        json!("https://gitlab.example/group/sub/app/-/issues/12")
    );
    let work_item = put(
        &app,
        &format!("/api/tests/{}/issue?replace=true", test.id),
        &json!({"url": "https://gitlab.example/group/sub/app/-/work_items/13"}),
    )
    .await;
    assert_eq!(work_item.status, StatusCode::OK, "{}", work_item.text());
    assert_eq!(work_item.json()["issue"]["key"], json!("#13"));
    assert_eq!(
        work_item.json()["issue"]["url"],
        json!("https://gitlab.example/group/sub/app/-/issues/13")
    );
}

#[tokio::test]
async fn a_moved_gitlab_issue_named_by_key_is_not_linked_in_the_repo_destination() {
    use flakeradar::totp_key::TotpKeys;
    use flakeradar::trackers::credential::{self, TrackerToken};
    use flakeradar_db::trackers::TrackerPatch;
    use flakeradar_test_support::{FIXTURE_INSTANT, TEST_KEY};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/group%2Fsub%2Fapp/issues/12"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 10012,
            "iid": 12,
            "project_id": 4,
            "state": "closed",
            "labels": [],
            "moved_to_id": 99,
            "web_url": format!("{}/group/sub/app/-/issues/12", server.uri()),
            "references": {"short": "#12"},
        })))
        .mount(&server)
        .await;
    let id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let _ = trackers::update_tracker(
        db.connection(),
        id,
        &TrackerPatch {
            kind: Some(TrackerKind::GitLab),
            address: Some(server.uri()),
            ..TrackerPatch::default()
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the Tracker updates")
    .expect("the Tracker exists");
    let keys = TotpKeys::from_map(
        &std::iter::once(("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect(),
    )
    .expect("the test keys");
    let sealed = credential::seal(
        keys.current.as_ref().expect("the current key"),
        id,
        &TrackerToken::new("glpat_link_secret"),
    )
    .expect("the credential seals");
    let _ = trackers::replace_tracker_credential(db.connection(), id, &sealed, FIXTURE_INSTANT)
        .await
        .expect("the credential stores");
    trackers::assign_repo(
        db.connection(),
        "acme/app",
        &RepoAssignmentChoice {
            use_default_tracker: true,
            tracker_id: None,
            destination: Some("group/sub/app".to_owned()),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the Repo destination changes");
    let app = credential_app(&db);
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"key": "#12"}),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    let requests = server.received_requests().await.expect("record");
    assert_eq!(requests.len(), 1, "the Repo fallback is not tried");
    assert_eq!(
        requests[0].url.path(),
        "/api/v4/projects/group%2Fsub%2Fapp/issues/12"
    );
    assert_eq!(link_of(&db, EntityKind::Test, test.id).await.number, None);
}

#[tokio::test]
async fn a_rate_limited_gitlab_find_answers_503_on_the_link_route() {
    use flakeradar::totp_key::TotpKeys;
    use flakeradar::trackers::credential::{self, TrackerToken};
    use flakeradar_db::trackers::TrackerPatch;
    use flakeradar_test_support::{FIXTURE_INSTANT, TEST_KEY};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fapp/issues/12"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "60")
                .insert_header("ratelimit-remaining", "0")
                .set_body_json(json!({"message": "slow down"})),
        )
        .mount(&server)
        .await;
    let id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let _ = trackers::update_tracker(
        db.connection(),
        id,
        &TrackerPatch {
            kind: Some(TrackerKind::GitLab),
            address: Some(server.uri()),
            ..TrackerPatch::default()
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the Tracker updates")
    .expect("the Tracker exists");
    let keys = TotpKeys::from_map(
        &std::iter::once(("FLAKERADAR_ENCRYPTION_KEY", TEST_KEY))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect(),
    )
    .expect("the test keys");
    let sealed = credential::seal(
        keys.current.as_ref().expect("the current key"),
        id,
        &TrackerToken::new("glpat_link_secret"),
    )
    .expect("the credential seals");
    let _ = trackers::replace_tracker_credential(db.connection(), id, &sealed, FIXTURE_INSTANT)
        .await
        .expect("the credential stores");
    let app = credential_app(&db);
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"key": "#12"}),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.text()
    );
    assert!(reply.text().contains("not stored"), "{}", reply.text());
    assert_eq!(link_of(&db, EntityKind::Test, test.id).await.number, None);
}

#[tokio::test]
async fn a_credential_refusal_on_find_answers_503_and_records_the_tracker_error() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = MockServer::start().await;
    for status in [401, 403] {
        Mock::given(method("GET"))
            .and(path("/repos/acme/app/issues/12"))
            .respond_with(
                ResponseTemplate::new(status).set_body_json(json!({"message": "refused"})),
            )
            .mount(&server)
            .await;
    }
    credential_tracker(&db, &server.uri()).await;
    let app = credential_app(&db);
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"key": "12"}),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.text()
    );
    let tracker = trackers::list_trackers(db.connection())
        .await
        .expect("trackers read")
        .into_iter()
        .find(|tracker| tracker.is_default)
        .expect("a default Tracker");
    assert!(tracker.last_error.is_some(), "{tracker:?}");
    assert_eq!(link_of(&db, EntityKind::Test, test.id).await.number, None);
}

#[tokio::test]
async fn a_cross_origin_link_check_answers_503_and_records_the_tracker_error() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues/12"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "https://elsewhere.example/other/app/issues/12"),
        )
        .mount(&server)
        .await;
    credential_tracker(&db, &server.uri()).await;
    let app = credential_app(&db);
    let reply = put(
        &app,
        &format!("/api/tests/{}/issue", test.id),
        &json!({"key": "12"}),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.text()
    );
    let tracker = trackers::list_trackers(db.connection())
        .await
        .expect("trackers read")
        .into_iter()
        .find(|tracker| tracker.is_default)
        .expect("a default Tracker");
    assert!(
        tracker
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("Redirected to another origin")),
        "{tracker:?}"
    );
    assert_eq!(link_of(&db, EntityKind::Test, test.id).await.number, None);
}

/// What one refused link request answers, and that it stored nothing.
async fn assert_refused(app: &TestApp, db: &TestDb, test_id: i32, body: &Value, needle: &str) {
    let reply = put(app, &format!("/api/tests/{test_id}/issue"), body).await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{body}: {}",
        reply.text()
    );
    assert!(reply.text().contains(needle), "{body}: {}", reply.text());
    assert_eq!(
        link_of(db, EntityKind::Test, test_id).await.number,
        None,
        "{body} stored a link"
    );
}

#[tokio::test]
async fn a_wrong_key_or_url_is_refused_without_a_credential() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let app = test_app(&db);
    let url = "https://github.com/acme/app/issues/12";
    for (body, needle) in [
        (json!({"key": "abc"}), "the issue key must name"),
        (json!({"key": "#0"}), "the issue key must name"),
        (json!({"key": "2147483648"}), "the issue key must name"),
        (
            json!({"key": "13", "url": url}),
            "the key and url name different issues",
        ),
        (json!({"key": "12", "url": "/"}), "url must be"),
        (json!({"url": ""}), "a key or a url is required"),
        (
            json!({"url": "https://github.com/acme/app/issues/new"}),
            "a key or a url is required",
        ),
    ] {
        assert_refused(&app, &db, test.id, &body, needle).await;
    }
}

/// Makes `acme/app` file into `acme/triage` on the default Tracker.
async fn triage_destination(db: &TestDb) {
    trackers::assign_repo(
        db.connection(),
        "acme/app",
        &RepoAssignmentChoice {
            use_default_tracker: true,
            tracker_id: None,
            destination: Some("acme/triage".to_owned()),
        },
        flakeradar_test_support::FIXTURE_INSTANT,
    )
    .await
    .expect("the Repo destination changes");
}

#[tokio::test]
async fn a_url_in_the_repo_itself_is_stored_beside_another_destination() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    triage_destination(&db).await;
    let url = "https://github.com/acme/app/issues/12";
    let reply = put(
        &test_app(&db),
        &format!("/api/tests/{}/issue", test.id),
        &json!({"url": url}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["issue"]["url"], json!(url));
}

#[tokio::test]
async fn a_credentialled_link_refuses_wrong_input_before_asking_the_tracker() {
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = wiremock::MockServer::start().await;
    credential_tracker(&db, &server.uri()).await;
    let app = credential_app(&db);
    for (body, needle) in [
        (json!({"url": ""}), "a key or a url is required"),
        (
            json!({"url": format!("{}/acme/app/issues/new", server.uri())}),
            "a key or a url is required",
        ),
    ] {
        assert_refused(&app, &db, test.id, &body, needle).await;
    }
    assert!(
        server.received_requests().await.expect("record").is_empty(),
        "a refused request reaches no Tracker"
    );
}

#[tokio::test]
async fn a_number_outside_the_issue_range_is_refused_by_the_link_service() {
    use flakeradar::trackers::http::Http;
    use flakeradar::trackers::links::{LinkInput, LinkServiceError, link_issue};
    use flakeradar_core::auth::{Caller, Scope};
    use flakeradar_db::reads::ReadSettings;

    // The MCP tool hands its number to the service unchecked.
    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = wiremock::MockServer::start().await;
    let http = Http::new().expect("the HTTP client builds");
    let settings = settings(&[(
        "FLAKERADAR_ENCRYPTION_KEY",
        flakeradar_test_support::TEST_KEY,
    )]);
    let range = "number must be between 1 and 2147483647";
    for credentialled in [false, true] {
        if credentialled {
            credential_tracker(&db, &server.uri()).await;
        }
        for (number, needle) in [
            (Some(0), range),
            (Some(-3), range),
            (Some(2_147_483_648), "number"),
            (None, "a key or a url is required"),
        ] {
            let error = link_issue(
                db.connection(),
                &settings,
                &http,
                &Scope::all(),
                &Caller::cli(),
                None,
                EntityKind::Test,
                i64::from(test.id),
                LinkInput {
                    number,
                    ..LinkInput::default()
                },
                false,
                &ReadSettings::default(),
            )
            .await
            .expect_err("the input is refused");
            assert!(
                matches!(error, LinkServiceError::Link(_)),
                "{number:?}: {error:?}"
            );
            assert!(error.to_string().contains(needle), "{number:?}: {error}");
        }
    }
    assert!(
        server.received_requests().await.expect("record").is_empty(),
        "a refused request reaches no Tracker"
    );
}

#[tokio::test]
async fn a_credentialled_link_takes_the_legacy_number() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let db = TestDb::new().await.expect("a test database");
    let test = one_test(&db).await;
    let server = MockServer::start().await;
    let url = format!("{}/acme/app/issues/12", server.uri());
    Mock::given(method("GET"))
        .and(path("/repos/acme/app/issues/12"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"number": 12, "state": "open", "html_url": url})),
        )
        .mount(&server)
        .await;
    credential_tracker(&db, &server.uri()).await;
    let reply = put(
        &credential_app(&db),
        &format!("/api/tests/{}/issue", test.id),
        &json!({"number": 12}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["issue"]["url"], json!(url));
}

#[tokio::test]
async fn an_issue_missing_from_the_destination_is_looked_up_in_the_repo() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // (found in the Repo, the request names a url, status, requests sent)
    for (in_repo, by_url, status, requests) in [
        (true, false, StatusCode::OK, 2),
        (false, false, StatusCode::UNPROCESSABLE_ENTITY, 2),
        (true, true, StatusCode::UNPROCESSABLE_ENTITY, 1),
    ] {
        let db = TestDb::new().await.expect("a test database");
        let test = one_test(&db).await;
        triage_destination(&db).await;
        let server = MockServer::start().await;
        let url = format!("{}/acme/app/issues/12", server.uri());
        if in_repo {
            Mock::given(method("GET"))
                .and(path("/repos/acme/app/issues/12"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({"number": 12, "state": "open", "html_url": url})),
                )
                .mount(&server)
                .await;
        }
        credential_tracker(&db, &server.uri()).await;
        let body = if by_url {
            json!({"url": format!("{}/acme/triage/issues/12", server.uri())})
        } else {
            json!({"key": "12"})
        };
        let reply = put(
            &credential_app(&db),
            &format!("/api/tests/{}/issue", test.id),
            &body,
        )
        .await;
        assert_eq!(reply.status, status, "{body}: {}", reply.text());
        assert_eq!(
            server.received_requests().await.expect("record").len(),
            requests,
            "{body}"
        );
        if status == StatusCode::OK {
            assert_eq!(reply.json()["issue"]["url"], json!(url));
        } else {
            assert_eq!(link_of(&db, EntityKind::Test, test.id).await.number, None);
        }
    }
}

/// An app over `db` whose connections read `shadow.trackers` for `trackers`.
///
/// The view picks by the statement's text, so one read sees another row than the
/// reads before it, as when an admin changes the Tracker during the request.
async fn shadowed_app(db: &TestDb, view: &str) -> TestApp {
    for statement in ["CREATE SCHEMA shadow", view] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the shadow view installs");
    }
    let pool = sea_orm::Database::connect(format!(
        "{}?options=-c%20search_path%3Dshadow%2Cpublic",
        db.url()
    ))
    .await
    .expect("the shadow connection opens");
    let config = Arc::new(settings(&[(
        "FLAKERADAR_ENCRYPTION_KEY",
        flakeradar_test_support::TEST_KEY,
    )]));
    TestApp {
        app: build_app(AppState::new(pool, config).expect("app state")),
        token: sign_in(db, AccessLevel::Write, None).token,
    }
}

#[tokio::test]
async fn a_tracker_that_changes_under_the_link_request_stores_nothing() {
    // The first view hides the row from the client load, the second disables it,
    // the third fails the credential read.
    for (view, status, needle) in [
        (
            "CREATE VIEW shadow.trackers AS SELECT * FROM public.trackers \
             WHERE current_query() NOT LIKE '%FROM trackers WHERE id = $1'",
            StatusCode::NOT_FOUND,
            "Tracker not found",
        ),
        (
            "CREATE VIEW shadow.trackers AS SELECT id, name, kind, address, issue_label, \
             declined_label, default_destination, \
             (enabled AND current_query() NOT LIKE '%FROM trackers WHERE id = $1') AS enabled, \
             is_default, credential_key_id, credential_nonce, credential_ciphertext, \
             last_success_at, last_error_at, last_error, created_at, updated_at \
             FROM public.trackers",
            StatusCode::UNPROCESSABLE_ENTITY,
            "the Repo's Tracker is disabled",
        ),
        (
            "CREATE VIEW shadow.trackers AS SELECT * FROM public.trackers WHERE CASE \
             WHEN current_query() LIKE 'SELECT credential_key_id%' \
             THEN current_query()::integer > 0 ELSE true END",
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
        ),
    ] {
        let db = TestDb::new().await.expect("a test database");
        let test = one_test(&db).await;
        credential_tracker(&db, "http://127.0.0.1:9").await;
        let app = shadowed_app(&db, view).await;
        let reply = put(
            &app,
            &format!("/api/tests/{}/issue", test.id),
            &json!({"key": "12"}),
        )
        .await;
        assert_eq!(reply.status, status, "{needle}: {}", reply.text());
        assert!(reply.text().contains(needle), "{}", reply.text());
        assert_eq!(link_of(&db, EntityKind::Test, test.id).await.number, None);
    }
}

#[tokio::test]
async fn a_tracker_without_a_usable_client_answers_why() {
    for (change, status, needle) in [
        (
            "UPDATE trackers SET credential_ciphertext = decode('00', 'hex')",
            StatusCode::SERVICE_UNAVAILABLE,
            "cannot be decrypted",
        ),
        (
            "UPDATE trackers SET kind = 'plugin', default_destination = 'QA', \
             credential_key_id = NULL, credential_nonce = NULL, credential_ciphertext = NULL",
            StatusCode::UNPROCESSABLE_ENTITY,
            "the Tracker has no credential",
        ),
    ] {
        let db = TestDb::new().await.expect("a test database");
        let test = one_test(&db).await;
        credential_tracker(&db, "http://127.0.0.1:9").await;
        db.connection()
            .execute_unprepared(change)
            .await
            .expect("the Tracker changes");
        let reply = put(
            &credential_app(&db),
            &format!("/api/tests/{}/issue", test.id),
            &json!({"key": "12"}),
        )
        .await;
        assert_eq!(reply.status, status, "{change}: {}", reply.text());
        assert!(reply.text().contains(needle), "{}", reply.text());
        assert_eq!(link_of(&db, EntityKind::Test, test.id).await.number, None);
    }
}
