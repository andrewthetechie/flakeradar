//! Ingest: validate an upload, queue a pending Report, answer 202.
//!
//! What the queue holds after an upload, what a retried upload answers, and every
//! refusal `POST /api/ingest` gives.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when ingest answers something else"
)]

use std::ops::Deref;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, StatusCode};
use chrono::{DateTime, FixedOffset, TimeZone as _, Utc};
use flakeradar_core::auth::AccessLevel;
use flakeradar_core::model::ReportStatus;
use flakeradar_db::entities::{projects, reports, repos};
use flakeradar_test_support::{
    FIXTURE_INSTANT, FixedClock, Reply, TestDb, app_with, get, make_junit, make_project, post,
    request, request_with_headers, send, settings, sign_in,
};

use sea_orm::{
    ColumnTrait, ConnectionTrait as _, DbBackend, EntityTrait, PaginatorTrait as _, QueryFilter,
    QueryOrder, Statement,
};
use serde_json::{Value, json};

/// An app over a test database with a write caller.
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

/// A new write caller's API token for every Repo.
fn write_token(db: &TestDb) -> String {
    sign_in(db, AccessLevel::Write, None).token
}

/// An app over `db`.
fn test_app(db: &TestDb) -> TestApp {
    TestApp {
        app: app_with(db, settings(&[])),
        token: write_token(db),
    }
}

/// A GET as an all-Repos write caller.
async fn get_as(app: &TestApp, uri: &str) -> Reply {
    request_with_headers(&app.app, Method::GET, uri, &[("x-api-key", &app.token)]).await
}

/// The app over `db`, on a clock that always reads `instant`.
fn app_at(db: &TestDb, instant: DateTime<FixedOffset>) -> TestApp {
    let state =
        flakeradar::app::AppState::new(db.connection().clone(), std::sync::Arc::new(settings(&[])))
            .expect("the app state builds")
            .with_clock(std::sync::Arc::new(FixedClock::new(instant)));
    TestApp {
        app: flakeradar::app::build_app(state),
        token: write_token(db),
    }
}

/// One ingest request, before its body and headers are chosen.
fn ingest_uri(params: &[(&str, &str)]) -> String {
    let mut base: Vec<(&str, &str)> = vec![("repo", "Acme/App"), ("commit_sha", "sha1")];
    for (key, value) in params {
        base.retain(|(existing, _)| existing != key);
        base.push((key, value));
    }
    let query: Vec<String> = base
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                form_urlencoded::byte_serialize(key.as_bytes()).collect::<String>(),
                form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
            )
        })
        .collect();
    format!("/api/ingest?{}", query.join("&"))
}

/// Uploads `body` to `/api/ingest` with the app's token.
async fn ingest(app: &TestApp, params: &[(&str, &str)], body: Vec<u8>) -> Reply {
    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri(ingest_uri(params))
        .header("x-api-key", &app.token)
        .body(Body::from(body))
        .expect("the fixture request builds");
    send(&app.app, request).await
}

/// One uploaded report: a single passing Test.
fn passing_report() -> Vec<u8> {
    make_junit(&[("t1", "passed")])
}

/// One refused upload Forge pair, with the `loc` field and message it must answer.
struct ForgeCase {
    params: &'static [(&'static str, &'static str)],
    field: &'static str,
    message: &'static str,
}

/// The Repo row named `name`.
async fn stored_repo(db: &TestDb, name: &str) -> repos::Model {
    repos::Entity::find()
        .filter(repos::Column::Name.eq(name))
        .one(db.connection())
        .await
        .expect("the Repo row reads")
        .expect("the Repo exists")
}

/// Every Report the database holds, oldest first.
async fn stored_reports(db: &TestDb) -> Vec<reports::Model> {
    reports::Entity::find()
        .filter(reports::Column::Id.gte(0))
        .order_by_asc(reports::Column::Id)
        .all(db.connection())
        .await
        .expect("the Report rows")
}

/// The detail of the newest accepted `report.upload` Audit row.
async fn latest_upload_audit_detail(db: &TestDb) -> Option<Value> {
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT detail::text AS detail FROM audit_events \
             WHERE action = 'report.upload' AND outcome = 'ok' \
             ORDER BY id DESC LIMIT 1"
                .to_owned(),
        ))
        .await
        .expect("the audit row reads")
        .expect("an audit row exists");
    let detail: Option<String> = row.try_get("", "detail").expect("a detail");
    detail.map(|text| serde_json::from_str(&text).expect("JSON detail"))
}

#[tokio::test]
async fn ingest_requires_token() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = post(&test_app(&db), &ingest_uri(&[]), &[], passing_report()).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.json(), json!({"detail": "Authentication required"}));
    assert_eq!(stored_reports(&db).await.len(), 0);
}

/// The instant the clock stops at, which no wall clock would agree with.
fn stopped_instant() -> DateTime<FixedOffset> {
    Utc.with_ymd_and_hms(2001, 2, 3, 4, 5, 6)
        .unwrap()
        .fixed_offset()
}

#[tokio::test]
async fn a_report_is_stamped_with_the_states_clock() {
    let db = TestDb::new().await.expect("a test database is available");
    let instant = stopped_instant();
    let reply = ingest(&app_at(&db, instant), &[], passing_report()).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());

    let stored = stored_reports(&db).await;
    let report = stored.first().expect("one Report");
    assert_eq!(
        report.created_at, instant,
        "the Report was stamped with the state's clock, not the wall clock"
    );
}

#[tokio::test]
async fn a_pipeline_report_is_stamped_with_the_states_clock() {
    let db = TestDb::new().await.expect("a test database is available");
    let instant = stopped_instant();
    let reply = post(
        &app_at(&db, instant),
        "/api/ingest/pipeline",
        &[
            ("x-api-key", write_token(&db).as_str()),
            ("content-type", "application/json"),
        ],
        pipeline_report_body(&json!({})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());

    let stored = stored_reports(&db).await;
    let report = stored.first().expect("one Report");
    assert_eq!(report.created_at, instant);
}

#[tokio::test]
async fn ingest_queues_report() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(
        &test_app(&db),
        &[
            ("project", "Backend"),
            ("root", "./server/"),
            ("branch", "feat"),
            ("ci_run_id", "42-1"),
        ],
        passing_report(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    assert_eq!(reply.json()["status"], json!("pending"));
    assert_eq!(reply.json()["duplicate"], json!(false));

    let stored = stored_reports(&db).await;
    assert_eq!(stored.len(), 1);
    let report = stored.first().expect("one Report");
    assert_eq!(report.status, ReportStatus::Pending.as_str());
    assert_eq!(report.commit_sha, "sha1");
    assert_eq!(report.branch, "feat");
    assert_eq!(report.ci_run_id, "42-1");
    assert_eq!(report.root.as_deref(), Some("server"));
    assert_eq!(report.body, passing_report());
    assert_eq!(report.kind, "junit");
    assert_eq!(reply.json()["report_id"], json!(report.id));

    let project = projects::Entity::find_by_id(report.project_id.expect("a Project id"))
        .one(db.connection())
        .await
        .expect("the Project query")
        .expect("the Project");
    let repo = repos::Entity::find_by_id(project.repo_id)
        .one(db.connection())
        .await
        .expect("the Repo query")
        .expect("the Repo");
    assert_eq!(
        (repo.name.as_str(), project.name.as_str()),
        ("acme/app", "backend")
    );
}

#[tokio::test]
async fn ingest_accepts_a_nested_repo_for_junit_and_pipeline() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let junit = ingest(
        &app,
        &[("repo", "Group/Sub/App"), ("project", "Backend")],
        passing_report(),
    )
    .await;
    assert_eq!(junit.status, StatusCode::ACCEPTED, "{}", junit.text());
    let pipeline = pipeline(
        &app,
        &json!({"repo": "Group/Sub/App", "pipeline": ".gitlab-ci.yml", "provider": "gitlab"}),
    )
    .await;
    assert_eq!(pipeline.status, StatusCode::ACCEPTED, "{}", pipeline.text());
    let stored = stored_reports(&db).await;
    assert_eq!(stored.len(), 2);
    let repo = repos::Entity::find()
        .all(db.connection())
        .await
        .expect("the Repo rows")
        .into_iter()
        .map(|repo| repo.name)
        .collect::<Vec<_>>();
    assert_eq!(repo, vec!["group/sub/app"]);
}

#[tokio::test]
async fn ingest_defaults_project_to_default() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(&test_app(&db), &[], passing_report()).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);

    let names: Vec<String> = projects::Entity::find()
        .all(db.connection())
        .await
        .expect("the Project rows")
        .into_iter()
        .map(|project| project.name)
        .collect();
    assert_eq!(names, vec!["default".to_owned()]);
}

#[tokio::test]
async fn ingest_stores_and_trims_default_branch() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(
        &test_app(&db),
        &[("default_branch", "  main  ")],
        passing_report(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    let stored = stored_reports(&db).await;
    assert_eq!(
        stored
            .first()
            .expect("one Report")
            .default_branch
            .as_deref(),
        Some("main")
    );
}

#[tokio::test]
async fn ingest_empty_default_branch_becomes_none() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(
        &test_app(&db),
        &[("default_branch", "   ")],
        passing_report(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    let stored = stored_reports(&db).await;
    assert_eq!(stored.first().expect("one Report").default_branch, None);
}

#[tokio::test]
async fn ingest_attribution_params_round_trip() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(
        &test_app(&db),
        &[
            ("ci_job_id", "  42 "),
            ("ci_run_attempt", "2"),
            ("pipeline", ".github/workflows/ci.yml"),
        ],
        passing_report(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    let stored = stored_reports(&db).await;
    let report = stored.first().expect("one Report");
    assert_eq!(report.ci_job_id.as_deref(), Some("42"));
    assert_eq!(report.ci_run_attempt, Some(2));
    assert_eq!(report.pipeline.as_deref(), Some(".github/workflows/ci.yml"));
}

#[tokio::test]
async fn ingest_empty_attribution_params_become_none() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(
        &test_app(&db),
        &[("ci_job_id", "   "), ("pipeline", "   ")],
        passing_report(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    let report = stored_reports(&db).await;
    let report = report.first().expect("one Report");
    assert_eq!(report.ci_job_id, None);
    assert_eq!(report.pipeline, None);
    assert_eq!(report.ci_run_attempt, None);
}

#[tokio::test]
async fn ingest_rejects_ci_run_attempt_zero() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(&test_app(&db), &[("ci_run_attempt", "0")], passing_report()).await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        reply.json()["detail"][0]["type"],
        json!("greater_than_equal")
    );
    assert_eq!(
        reply.json()["detail"][0]["loc"],
        json!(["query", "ci_run_attempt"])
    );
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn ingest_rejects_a_ci_run_attempt_past_the_column() {
    // The column is `int4`: a bigger number reached the driver, which raised and
    // answered 500 after creating rows. A value the column cannot hold is refused
    // with 400 and queues nothing, as an unparsable `time` is.
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(
        &test_app(&db),
        &[("ci_run_attempt", "2147483648")],
        passing_report(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text());
    assert_eq!(
        reply.json(),
        json!({"detail": "ci_run_attempt must be at most 2147483647"})
    );
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn ingest_rejects_a_ci_run_attempt_past_i64() {
    // An integer type with no ceiling would let this reach the driver and answer
    // 500. It is past the column by any reading, so it is a 400.
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(
        &test_app(&db),
        &[("ci_run_attempt", "9223372036854775808")],
        passing_report(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text());
    assert_eq!(
        reply.json(),
        json!({"detail": "ci_run_attempt must be at most 2147483647"})
    );
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn ingest_stores_the_largest_ci_run_attempt() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(
        &test_app(&db),
        &[("ci_run_attempt", "2147483647")],
        passing_report(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    assert_eq!(
        stored_reports(&db)
            .await
            .first()
            .expect("one Report")
            .ci_run_attempt,
        Some(i32::MAX)
    );
}

#[tokio::test]
async fn ingest_rejects_an_empty_ci_run_attempt() {
    // An empty string is no integer at all, not a missing value.
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(&test_app(&db), &[("ci_run_attempt", "")], passing_report()).await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(reply.json()["detail"][0]["type"], json!("int_parsing"));
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn ingest_rejects_a_ci_run_attempt_that_is_a_word() {
    // The `int_parsing` kind, which is what keeps a word apart from a number past
    // the column's range.
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(
        &test_app(&db),
        &[("ci_run_attempt", "first")],
        passing_report(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(reply.json()["detail"][0]["type"], json!("int_parsing"));
    assert_eq!(
        reply.json()["detail"][0]["loc"],
        json!(["query", "ci_run_attempt"])
    );
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn ingest_defaults_branch_and_ci_run_id() {
    // `build_junit_report`'s defaults, which the route supplies now that the
    // builder is a struct: an upload that names no attribution is on `main`
    // with an empty CI run id, pending, and without a Job or attempt.
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let reply = ingest(&app, &[], passing_report()).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());

    let stored = stored_reports(&db).await;
    let report = stored.first().expect("one Report");
    assert_eq!(
        (report.branch.as_str(), report.ci_run_id.as_str()),
        ("main", "")
    );
    assert_eq!(report.status, ReportStatus::Pending.as_str());
    assert_eq!(
        (report.ci_job_id.as_deref(), report.ci_run_attempt),
        (None, None)
    );

    // The served Report carries the same two defaults.
    let served = get_as(&app, &format!("/api/reports/{}", report.id)).await;
    assert_eq!(served.status, StatusCode::OK);
    assert_eq!(served.json()["branch"], json!("main"));
    assert_eq!(served.json()["ci_run_id"], json!(""));
    assert_eq!(served.json()["status"], json!("pending"));
}

#[tokio::test]
async fn a_failed_ingest_leaves_no_repo_or_project() {
    // The Repo, Project and Report are committed once, at the end, so a failure
    // after the get-or-create leaves none of them. Here the insert is what fails: a
    // CHECK the row cannot satisfy refuses it after the Repo and Project are in the
    // transaction.
    let db = TestDb::new().await.expect("a test database is available");
    db.connection()
        .execute_unprepared("ALTER TABLE reports ADD CONSTRAINT ingest_always_fails CHECK (false)")
        .await
        .expect("the fixture constraint is installed");
    let reply = ingest(&test_app(&db), &[], passing_report()).await;
    assert_eq!(
        reply.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        reply.text()
    );
    assert_eq!(stored_reports(&db).await.len(), 0);
    assert_eq!(
        repos::Entity::find()
            .count(db.connection())
            .await
            .expect("the Repo count"),
        0
    );
    assert_eq!(
        projects::Entity::find()
            .count(db.connection())
            .await
            .expect("the Project count"),
        0
    );
}

#[tokio::test]
async fn a_duplicate_upload_creates_no_extra_rows() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let content = passing_report();
    let first = ingest(&app, &[("ci_run_id", "9")], content.clone()).await;
    let second = ingest(&app, &[("ci_run_id", "9")], content).await;
    assert_eq!(first.json()["duplicate"], json!(false));
    assert_eq!(second.json()["duplicate"], json!(true));
    assert_eq!(stored_reports(&db).await.len(), 1);
    assert_eq!(
        repos::Entity::find()
            .count(db.connection())
            .await
            .expect("the Repo count"),
        1
    );
    assert_eq!(
        projects::Entity::find()
            .count(db.connection())
            .await
            .expect("the Project count"),
        1
    );
}

#[tokio::test]
async fn ingest_rejects_line_base_two() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(&test_app(&db), &[("line_base", "2")], passing_report()).await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(reply.json()["detail"][0]["type"], json!("less_than_equal"));
    assert_eq!(
        reply.json()["detail"][0]["loc"],
        json!(["query", "line_base"])
    );
}

#[tokio::test]
async fn ingest_rejects_line_base_below_zero() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(&test_app(&db), &[("line_base", "-1")], passing_report()).await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        reply.json()["detail"][0]["type"],
        json!("greater_than_equal")
    );
}

#[tokio::test]
async fn ingest_stores_line_base() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(&test_app(&db), &[("line_base", "0")], passing_report()).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    assert_eq!(
        stored_reports(&db)
            .await
            .first()
            .expect("one Report")
            .line_base,
        Some(0)
    );
}

#[tokio::test]
async fn ingest_line_base_defaults_to_one() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(&test_app(&db), &[], passing_report()).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    assert_eq!(
        stored_reports(&db)
            .await
            .first()
            .expect("one Report")
            .line_base,
        Some(1)
    );
}

#[tokio::test]
async fn ingest_multipart_upload() {
    let db = TestDb::new().await.expect("a test database is available");
    let boundary = "----flakeradar-ingest-test";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"report\"; filename=\"junit.xml\"\r\n\
          Content-Type: text/xml\r\n\r\n",
    );
    body.extend_from_slice(&passing_report());
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri(ingest_uri(&[
            ("forge_kind", "gitlab"),
            ("forge_address", "https://gitlab.example/"),
        ]))
        .header("x-api-key", write_token(&db))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .expect("the fixture request builds");
    let reply = send(&test_app(&db), request).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    assert_eq!(
        stored_reports(&db).await.first().expect("one Report").body,
        passing_report()
    );
    let repo = stored_repo(&db, "acme/app").await;
    assert_eq!(repo.upload_forge_kind.as_deref(), Some("gitlab"));
    assert_eq!(
        repo.upload_forge_address.as_deref(),
        Some("https://gitlab.example")
    );
}

#[tokio::test]
async fn ingest_refuses_a_bad_upload_forge_pair_or_address() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let cases = [
        ForgeCase {
            params: &[("forge_kind", "gitlab")],
            field: "forge_kind",
            message: "forge_kind and forge_address must be set together",
        },
        ForgeCase {
            params: &[("forge_address", "https://gitlab.example")],
            field: "forge_kind",
            message: "forge_kind and forge_address must be set together",
        },
        ForgeCase {
            params: &[
                ("forge_kind", "bitbucket"),
                ("forge_address", "https://bitbucket.example"),
            ],
            field: "forge_kind",
            message: "Input should be 'github', 'gitlab' or 'forgejo'",
        },
        ForgeCase {
            params: &[
                ("forge_kind", "gitlab"),
                ("forge_address", "gitlab.example"),
            ],
            field: "forge_address",
            message: "address must be an absolute",
        },
        ForgeCase {
            params: &[
                ("forge_kind", "gitlab"),
                ("forge_address", "https://user:pass@gitlab.example"),
            ],
            field: "forge_address",
            message: "address must not contain a username or password",
        },
        ForgeCase {
            params: &[
                ("forge_kind", "gitlab"),
                ("forge_address", "https://gitlab.example?x=1"),
            ],
            field: "forge_address",
            message: "address must not contain a query or fragment",
        },
    ];
    for case in cases {
        let reply = ingest(&app, case.params, passing_report()).await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{:?}",
            case.params
        );
        let body = reply.json();
        assert_eq!(body["detail"][0]["loc"], json!(["query", case.field]));
        let msg = body["detail"][0]["msg"].as_str().unwrap_or_default();
        assert!(msg.contains(case.message), "{:?}: {msg}", case.params);
    }
    assert!(
        stored_reports(&db).await.is_empty(),
        "a refused upload stores no Report"
    );
    let blank = ingest(
        &app,
        &[("forge_kind", " "), ("forge_address", "")],
        passing_report(),
    )
    .await;
    assert_eq!(blank.status, StatusCode::ACCEPTED, "{}", blank.text());
    let repo = stored_repo(&db, "acme/app").await;
    assert_eq!(repo.upload_forge_kind, None);
    assert_eq!(repo.upload_forge_address, None);
    assert_eq!(stored_reports(&db).await.len(), 1);
}

#[tokio::test]
async fn ingest_refuses_unsafe_upload_forge_addresses() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let prefix = "https://gitlab.example/";
    let too_long = format!("{prefix}{}", "a".repeat(2049 - prefix.len()));
    assert_eq!(too_long.chars().count(), 2049);
    let cases = [
        (
            "https://gitlab.example/#top",
            "address must not contain a query or fragment",
        ),
        (
            "javascript:alert(1)",
            "address must start with http:// or https://",
        ),
        (
            "https://gitlab.example/a\u{0007}b",
            "address must not contain whitespace or control characters",
        ),
        (too_long.as_str(), "address must be at most 2048 characters"),
    ];
    for (address, message) in cases {
        let reply = ingest(
            &app,
            &[("forge_kind", "gitlab"), ("forge_address", address)],
            passing_report(),
        )
        .await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{address}");
        let body = reply.json();
        assert_eq!(body["detail"][0]["loc"], json!(["query", "forge_address"]));
        let msg = body["detail"][0]["msg"].as_str().unwrap_or_default();
        assert!(msg.contains(message), "{address}: {msg}");
    }
    assert!(
        stored_reports(&db).await.is_empty(),
        "a refused upload stores no Report"
    );
}

#[tokio::test]
async fn an_upload_audit_names_the_upload_forge_only_when_it_changed() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let first = ingest(
        &app,
        &[
            ("commit_sha", "sha-one"),
            ("forge_kind", "gitlab"),
            ("forge_address", "https://gitlab.example"),
        ],
        passing_report(),
    )
    .await;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.text());
    assert_eq!(
        latest_upload_audit_detail(&db).await,
        Some(json!({
            "upload_forge": {"kind": "gitlab", "address": "https://gitlab.example"}
        }))
    );

    let same = ingest(
        &app,
        &[
            ("commit_sha", "sha-two"),
            ("forge_kind", "gitlab"),
            ("forge_address", "https://gitlab.example"),
        ],
        passing_report(),
    )
    .await;
    assert_eq!(same.status, StatusCode::ACCEPTED, "{}", same.text());
    assert_eq!(
        latest_upload_audit_detail(&db).await,
        None,
        "an upload that keeps the same Forge does not name it"
    );

    let changed = ingest(
        &app,
        &[
            ("commit_sha", "sha-three"),
            ("forge_kind", "forgejo"),
            ("forge_address", "https://codeberg.org"),
        ],
        passing_report(),
    )
    .await;
    assert_eq!(changed.status, StatusCode::ACCEPTED, "{}", changed.text());
    assert_eq!(
        latest_upload_audit_detail(&db).await,
        Some(json!({
            "upload_forge": {"kind": "forgejo", "address": "https://codeberg.org"}
        }))
    );

    let no_forge = ingest(&app, &[("commit_sha", "sha-four")], passing_report()).await;
    assert_eq!(no_forge.status, StatusCode::ACCEPTED, "{}", no_forge.text());
    assert_eq!(latest_upload_audit_detail(&db).await, None);
}

#[tokio::test]
async fn the_newest_upload_forge_wins_and_forge_less_or_duplicate_uploads_leave_it() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let first = ingest(
        &app,
        &[
            ("commit_sha", "sha-one"),
            ("forge_kind", "gitlab"),
            ("forge_address", "https://gitlab.example/"),
        ],
        passing_report(),
    )
    .await;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.text());
    let repo = stored_repo(&db, "acme/app").await;
    assert_eq!(repo.upload_forge_kind.as_deref(), Some("gitlab"));
    assert_eq!(
        repo.upload_forge_address.as_deref(),
        Some("https://gitlab.example")
    );

    let second = ingest(
        &app,
        &[
            ("commit_sha", "sha-two"),
            ("forge_kind", "forgejo"),
            ("forge_address", "https://codeberg.org"),
        ],
        passing_report(),
    )
    .await;
    assert_eq!(second.status, StatusCode::ACCEPTED, "{}", second.text());
    assert_eq!(second.json()["duplicate"], json!(false));
    let repo = stored_repo(&db, "acme/app").await;
    assert_eq!(repo.upload_forge_kind.as_deref(), Some("forgejo"));
    assert_eq!(
        repo.upload_forge_address.as_deref(),
        Some("https://codeberg.org")
    );

    let no_forge = ingest(&app, &[("commit_sha", "sha-three")], passing_report()).await;
    assert_eq!(no_forge.status, StatusCode::ACCEPTED, "{}", no_forge.text());
    let repo = stored_repo(&db, "acme/app").await;
    assert_eq!(
        repo.upload_forge_kind.as_deref(),
        Some("forgejo"),
        "an upload without a Forge leaves the stored upload Forge"
    );

    let duplicate = ingest(
        &app,
        &[
            ("commit_sha", "sha-one"),
            ("forge_kind", "github"),
            ("forge_address", "https://github.example"),
        ],
        passing_report(),
    )
    .await;
    assert_eq!(
        duplicate.status,
        StatusCode::ACCEPTED,
        "{}",
        duplicate.text()
    );
    assert_eq!(duplicate.json()["duplicate"], json!(true));
    let repo = stored_repo(&db, "acme/app").await;
    assert_eq!(
        repo.upload_forge_kind.as_deref(),
        Some("forgejo"),
        "a duplicate retry does not overwrite the newest upload Forge"
    );

    process_all(&db).await;
    let repo = stored_repo(&db, "acme/app").await;
    assert_eq!(
        repo.upload_forge_kind.as_deref(),
        Some("forgejo"),
        "processing an older Report cannot overwrite the newest upload Forge"
    );
}

#[tokio::test]
async fn ingest_multipart_without_the_file_field_is_an_empty_report() {
    let db = TestDb::new().await.expect("a test database is available");
    let boundary = "----flakeradar-ingest-test";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"note\"\r\n\r\nhello\r\n");
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri(ingest_uri(&[]))
        .header("x-api-key", write_token(&db))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .expect("the fixture request builds");
    let reply = send(&test_app(&db), request).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.json(), json!({"detail": "Empty report body"}));
}

#[tokio::test]
async fn ingest_multipart_with_a_garbage_header_is_a_bad_request() {
    // A header line that is not `name: value` (a field name may hold no spaces) is
    // a malformed body, which answers 400 with `Invalid multipart data.` and queues
    // nothing.
    let db = TestDb::new().await.expect("a test database is available");
    let boundary = "----flakeradar-ingest-test";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        b"This is not a header\r\n\
          Content-Disposition: form-data; name=\"report\"; filename=\"junit.xml\"\r\n\
          Content-Type: text/xml\r\n\r\n",
    );
    body.extend_from_slice(&passing_report());
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri(ingest_uri(&[]))
        .header("x-api-key", write_token(&db))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .expect("the fixture request builds");
    let reply = send(&test_app(&db), request).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text());
    assert_eq!(reply.json(), json!({"detail": "Invalid multipart data."}));
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn ingest_raw_body_any_content_type() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    for content_type in [
        "application/x-www-form-urlencoded",
        "application/xml",
        "text/plain",
    ] {
        let request = axum::http::Request::builder()
            .method(Method::POST)
            .uri(ingest_uri(&[("commit_sha", content_type)]))
            .header("x-api-key", write_token(&db))
            .header("content-type", content_type)
            .body(Body::from(passing_report()))
            .expect("the fixture request builds");
        let reply = send(&app, request).await;
        assert_eq!(
            reply.status,
            StatusCode::ACCEPTED,
            "{content_type}: {}",
            reply.text()
        );
    }
}

#[tokio::test]
async fn ingest_rejects_missing_repo() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = post(
        &test_app(&db),
        "/api/ingest?commit_sha=s",
        &[("x-api-key", write_token(&db).as_str())],
        passing_report(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(reply.json()["detail"][0]["type"], json!("missing"));
    assert_eq!(reply.json()["detail"][0]["loc"], json!(["query", "repo"]));
}

#[tokio::test]
async fn ingest_rejects_bad_names() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let cases: [(&[(&str, &str)], &str); 4] = [
        (
            &[("repo", "writers-app")],
            "repo must look like 'owner/name' or 'group/subgroup/name', got 'writers-app'",
        ),
        (
            &[("project", "front end")],
            "project must be 1-100 chars of a-z, 0-9, '.', '_' or '-', got 'front end'",
        ),
        (
            &[("root", "../x")],
            "root must not contain '..', got '../x'",
        ),
        (
            &[("repo", "o/r"), ("project", "Bad Project")],
            "project must be 1-100 chars of a-z, 0-9, '.', '_' or '-', got 'Bad Project'",
        ),
    ];
    for (params, detail) in cases {
        let reply = ingest(&app, params, passing_report()).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{params:?}");
        assert_eq!(reply.json(), json!({"detail": detail}), "{params:?}");
    }
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn ingest_rejects_empty_and_garbage() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let empty = post(
        &app,
        &ingest_uri(&[]),
        &[("x-api-key", write_token(&db).as_str())],
        Body::empty(),
    )
    .await;
    assert_eq!(empty.status, StatusCode::BAD_REQUEST);
    assert_eq!(empty.json(), json!({"detail": "Empty report body"}));

    let garbage = ingest(&app, &[], b"not xml at all".to_vec()).await;
    assert_eq!(garbage.status, StatusCode::UNPROCESSABLE_ENTITY);
    let detail = garbage.json()["detail"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        detail.starts_with("Not a valid JUnit XML report: "),
        "{detail}"
    );
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn a_deeply_nested_report_is_refused_and_the_server_stays_up() {
    // The parser recursed per level once, and 5,000 nested suites overflowed the
    // process. Both depths answer the 422 a bad report gets, and the next upload is
    // served, so the parser neither overflowed nor stopped.
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    for depth in [5_000_usize, 200_000] {
        let mut body = Vec::new();
        for _ in 0..depth {
            body.extend_from_slice(b"<testsuite name=\"s\">");
        }
        body.extend_from_slice(b"<testcase classname=\"c\" name=\"t\"/>");
        for _ in 0..depth {
            body.extend_from_slice(b"</testsuite>");
        }
        let reply = ingest(&app, &[], body).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{depth}");
        let detail = reply.json()["detail"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(
            detail.starts_with("Not a valid JUnit XML report: "),
            "{depth}: {detail}"
        );
        // The server still answers health, and the next upload is still judged.
        let healthy = get(&app, "/api/health").await;
        assert_eq!(healthy.status, StatusCode::OK, "{depth}");
        let refused = ingest(&app, &[], b"not xml at all".to_vec()).await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{depth}");
    }
    // Nothing was queued for a refused parse, and a good upload still is.
    assert_eq!(stored_reports(&db).await.len(), 0);
    let queued = ingest(&app, &[], passing_report()).await;
    assert_eq!(queued.status, StatusCode::ACCEPTED);
    assert_eq!(stored_reports(&db).await.len(), 1);
}

#[tokio::test]
async fn ingest_refuses_a_report_whose_identities_exceed_the_budget() {
    // H3: one long suite name copied once per case is the quadratic case.
    let db = TestDb::new().await.expect("a test database is available");
    let mut body = b"<testsuite name=\"".to_vec();
    body.extend(std::iter::repeat_n(b'n', 10 * 1024 * 1024));
    body.extend_from_slice(b"\">");
    for _ in 0..10 {
        body.extend_from_slice(b"<testcase name=\"a\"/>");
    }
    body.extend_from_slice(b"</testsuite>");
    let reply = ingest(&test_app(&db), &[], body).await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let detail = reply.json()["detail"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(detail.contains("byte budget"), "{detail}");
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn ingest_rejects_a_report_with_no_test_cases() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(
        &test_app(&db),
        &[],
        br#"<testsuites name="empty"/>"#.to_vec(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        reply.json(),
        json!({"detail": "Report parsed but contained no test cases."})
    );
}

#[tokio::test]
async fn ingest_rejects_a_testcase_time_that_is_not_a_number() {
    // The user approved this: an unparsable `time` used to be an unhandled error
    // that answered 500, and the server now validates the attribute and answers
    // 400.
    let db = TestDb::new().await.expect("a test database is available");
    let body = br#"<testsuite><testcase classname="c" name="t" time="abc"/></testsuite>"#;
    let reply = ingest(&test_app(&db), &[], body.to_vec()).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        reply.json(),
        json!({"detail": "Not a valid JUnit XML report: testcase time 'abc' is not a number"})
    );
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn ingest_rejects_oversized_report() {
    let db = TestDb::new().await.expect("a test database is available");
    // The limit cannot be lowered from a test, so the body is one byte over it.
    let body = vec![b'a'; flakeradar::routes::reports::MAX_REPORT_BYTES + 1];
    let reply = ingest(&test_app(&db), &[], body).await;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(reply.json()["detail"], json!("Report exceeds 20 MB limit"));
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn ingest_accepts_exactly_the_limit() {
    let db = TestDb::new().await.expect("a test database is available");
    // Exactly 20 MiB of XML is accepted, judged and refused for its content, not
    // for its size: the size check is the boundary the contract names.
    let suffix = b"--></testsuite>";
    let mut body = b"<testsuite name=\"big\"><testcase classname=\"c\" name=\"t\"/><!--".to_vec();
    body.resize(
        flakeradar::routes::reports::MAX_REPORT_BYTES - suffix.len(),
        b'x',
    );
    body.extend_from_slice(suffix);
    assert_eq!(body.len(), flakeradar::routes::reports::MAX_REPORT_BYTES);
    let reply = ingest(&test_app(&db), &[], body).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    assert_eq!(stored_reports(&db).await.len(), 1);
}

#[tokio::test]
async fn ingest_cuts_off_a_body_far_past_the_limit() {
    let db = TestDb::new().await.expect("a test database is available");
    let body = vec![b'a'; flakeradar::routes::reports::INGEST_BODY_LIMIT + 1];
    let reply = ingest(&test_app(&db), &[], body).await;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(reply.json()["detail"], json!("Report exceeds 20 MB limit"));
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn ingest_retried_upload_is_a_duplicate() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let params = [
        ("ci_run_id", "55"),
        ("ci_job_id", "7"),
        ("ci_run_attempt", "1"),
    ];
    let content = make_junit(&[("t1", "failed")]);
    let first = ingest(&app, &params, content.clone()).await;
    let second = ingest(&app, &params, content).await;
    assert_eq!(first.status, StatusCode::ACCEPTED);
    assert_eq!(second.status, StatusCode::ACCEPTED);
    assert_eq!(first.json()["report_id"], second.json()["report_id"]);
    assert_eq!(first.json()["duplicate"], json!(false));
    assert_eq!(second.json()["duplicate"], json!(true));
    assert_eq!(stored_reports(&db).await.len(), 1);
}

#[tokio::test]
async fn ingest_duplicate_check_keys_on_job_and_project() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let content = passing_report();
    let responses = [
        ingest(&app, &[("ci_job_id", "1")], content.clone()).await,
        ingest(&app, &[("ci_job_id", "2")], content.clone()).await,
        ingest(
            &app,
            &[("ci_job_id", "1"), ("project", "other")],
            content.clone(),
        )
        .await,
    ];
    for reply in &responses {
        assert_eq!(reply.status, StatusCode::ACCEPTED);
        assert_eq!(reply.json()["duplicate"], json!(false));
    }
    let ids: Vec<Value> = responses
        .iter()
        .map(|reply| reply.json()["report_id"].clone())
        .collect();
    let unique: std::collections::BTreeSet<String> = ids.iter().map(ToString::to_string).collect();
    assert_eq!(unique.len(), 3, "{ids:?}");

    // The very same upload again is the retry of the first one.
    let retry = ingest(&app, &[("ci_job_id", "1")], content).await;
    assert_eq!(retry.json()["duplicate"], json!(true));
    assert_eq!(retry.json()["report_id"], responses[0].json()["report_id"]);
    assert_eq!(stored_reports(&db).await.len(), 3);
}

#[tokio::test]
async fn ingest_duplicate_check_keys_on_line_base() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let content = make_junit(&[("t1", "failed")]);
    let default = ingest(&app, &[("ci_run_id", "61")], content.clone()).await;
    let corrected = ingest(
        &app,
        &[("ci_run_id", "61"), ("line_base", "0")],
        content.clone(),
    )
    .await;
    assert_eq!(default.status, StatusCode::ACCEPTED);
    assert_eq!(corrected.status, StatusCode::ACCEPTED);
    assert_eq!(corrected.json()["duplicate"], json!(false));
    assert_ne!(corrected.json()["report_id"], default.json()["report_id"]);

    let retry = ingest(&app, &[("ci_run_id", "61"), ("line_base", "0")], content).await;
    assert_eq!(retry.json()["duplicate"], json!(true));
    assert_eq!(retry.json()["report_id"], corrected.json()["report_id"]);
    assert_eq!(stored_reports(&db).await.len(), 2);
}

#[tokio::test]
async fn ingest_answers_a_database_failure_as_a_server_error() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    db.connection()
        .execute_raw(Statement::from_string(
            DbBackend::Postgres,
            "DROP TABLE reports",
        ))
        .await
        .expect("the reports table is dropped");
    let reply = ingest(&app, &[], passing_report()).await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(reply.text(), "Internal Server Error");
}

#[tokio::test]
async fn a_valid_pipeline_report_is_queued() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = post(
        &test_app(&db),
        "/api/ingest/pipeline",
        &[
            ("x-api-key", write_token(&db).as_str()),
            ("content-type", "application/json"),
        ],
        pipeline_report_body(&json!({})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    assert_eq!(reply.json()["status"], json!("pending"));

    let stored = stored_reports(&db).await;
    let report = stored.first().expect("one Report");
    assert_eq!(report.kind, "pipeline");
    assert_eq!(report.project_id, None);
    assert_eq!(report.pipeline.as_deref(), Some(".github/workflows/ci.yml"));
    assert_eq!(report.ci_run_attempt, Some(2));
    assert_eq!(report.body_sha256, None);
    let repo = repos::Entity::find_by_id(report.repo_id)
        .one(db.connection())
        .await
        .expect("the Repo query")
        .expect("the Repo");
    assert_eq!(repo.name, "acme/app");

    // The stored body is the normalized Report.
    let body: Value = serde_json::from_slice(&report.body).expect("the stored Report body is JSON");
    assert_eq!(body["repo"], json!("acme/app"));
    assert_eq!(body["provider"], json!("github"));
}

/// A Pipeline Report body, with `over` overriding its fields.
fn pipeline_report_body(over: &Value) -> Vec<u8> {
    let mut body = json!({
        "repo": "Acme/App",
        "provider": "github",
        "pipeline": ".github/workflows/ci.yml",
        "commit_sha": "deadbeef",
        "branch": "main",
        "default_branch": "main",
        "ci_run_id": "42",
        "ci_run_attempt": 2,
        "jobs": [{
            "ci_job_id": "100",
            "name": "test (ubuntu, 3.12)",
            "status": "passed",
            "url": "https://github.com/acme/app/actions/runs/42/jobs/100",
            "runner_name": "GitHub Actions 4",
            "runner_labels": ["ubuntu-latest", "3.12"]
        }]
    });
    if let (Some(target), Some(source)) = (body.as_object_mut(), over.as_object()) {
        for (key, value) in source {
            let _ = target.insert(key.clone(), value.clone());
        }
    }
    serde_json::to_vec(&body).expect("the fixture serializes")
}

/// Posts a Pipeline report body to the route.
async fn pipeline(app: &TestApp, over: &Value) -> Reply {
    post(
        &app.app,
        "/api/ingest/pipeline",
        &[
            ("x-api-key", &app.token),
            ("content-type", "application/json"),
        ],
        pipeline_report_body(over),
    )
    .await
}

#[tokio::test]
async fn pipeline_ingest_strips_names() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = pipeline(
        &test_app(&db),
        &json!({
            "pipeline": "  ci.yml ",
            "branch": " feat ",
            "default_branch": "  ",
            "jobs": [{"ci_job_id": "100", "name": " build ", "status": "passed"}]
        }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    let stored = stored_reports(&db).await;
    let report = stored.first().expect("one Report");
    let body: Value = serde_json::from_slice(&report.body).expect("the stored Report body is JSON");
    assert_eq!(body["pipeline"], json!("ci.yml"));
    assert_eq!(body["branch"], json!("feat"));
    assert_eq!(body["default_branch"], Value::Null);
    assert_eq!(body["jobs"][0]["name"], json!("build"));
    assert_eq!(report.pipeline.as_deref(), Some("ci.yml"));
    assert_eq!(report.branch, "feat");
    assert_eq!(report.default_branch, None);
}

#[tokio::test]
async fn non_http_job_urls_are_dropped_and_the_report_is_kept() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = pipeline(
        &test_app(&db),
        &json!({
            "jobs": [
                {
                    "ci_job_id": "1",
                    "name": "script",
                    "status": "passed",
                    "url": "javascript:alert(1)"
                },
                {
                    "ci_job_id": "2",
                    "name": "data",
                    "status": "passed",
                    "url": "data:text/html,<script>alert(1)</script>"
                },
                {
                    "ci_job_id": "3",
                    "name": "relative",
                    "status": "passed",
                    "url": "//evil.example/job"
                },
                {
                    "ci_job_id": "4",
                    "name": "http",
                    "status": "passed",
                    "url": "http://ci.example/job/4"
                },
                {
                    "ci_job_id": "5",
                    "name": "https",
                    "status": "passed",
                    "url": "https://ci.example/job/5"
                }
            ]
        }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    let stored = stored_reports(&db).await;
    let report = stored.first().expect("the Report is kept");
    let body: Value = serde_json::from_slice(&report.body).expect("the stored Report body is JSON");
    let urls: Vec<&str> = body["jobs"]
        .as_array()
        .expect("jobs")
        .iter()
        .map(|job| job["url"].as_str().expect("a url"))
        .collect();
    assert_eq!(
        urls,
        [
            "",
            "",
            "",
            "http://ci.example/job/4",
            "https://ci.example/job/5"
        ]
    );
}

#[tokio::test]
async fn pipeline_ingest_requires_token() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = post(
        &test_app(&db),
        "/api/ingest/pipeline",
        &[("content-type", "application/json")],
        pipeline_report_body(&json!({})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn pipeline_ingest_validation() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let cases = [
        json!({"repo": "bad"}),
        json!({"provider": "has space"}),
        json!({"jobs": []}),
        json!({"jobs": [{"ci_job_id": "1", "name": "n", "status": "bogus"}]}),
        json!({"pipeline": "   "}),
        json!({"branch": " "}),
        json!({"jobs": [{"ci_job_id": "1", "name": "  ", "status": "passed"}]}),
        json!({"jobs": [{"ci_job_id": " ", "name": "n", "status": "passed"}]}),
    ];
    for over in cases {
        let reply = pipeline(&app, &over).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{over}");
    }
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn pipeline_ingest_rejects_duplicate_ci_job_id() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = pipeline(
        &test_app(&db),
        &json!({
            "jobs": [
                {"ci_job_id": "9", "name": "a", "status": "passed"},
                {"ci_job_id": "9", "name": "b", "status": "passed"}
            ]
        }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        reply.text().contains("duplicate ci_job_id in jobs"),
        "{}",
        reply.text()
    );
}

#[tokio::test]
async fn pipeline_report_auto_creates_repo() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = pipeline(&test_app(&db), &json!({"repo": "brand/NewRepo"})).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    let names: Vec<String> = repos::Entity::find()
        .all(db.connection())
        .await
        .expect("the Repo rows")
        .into_iter()
        .map(|repo| repo.name)
        .collect();
    assert_eq!(names, vec!["brand/newrepo".to_owned()]);
}

#[tokio::test]
async fn pipeline_ingest_rejects_a_body_that_is_not_json() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = post(
        &test_app(&db),
        "/api/ingest/pipeline",
        &[("x-api-key", write_token(&db).as_str())],
        Body::from("not json"),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        reply.json()["detail"][0]["type"],
        json!("model_attributes_type")
    );
    assert_eq!(reply.json()["detail"][0]["loc"], json!(["body"]));
}

#[tokio::test]
async fn ingest_rejects_a_commit_sha_outside_its_lengths() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let short = ingest(&app, &[("commit_sha", "")], passing_report()).await;
    assert_eq!(short.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(short.json()["detail"][0]["type"], json!("string_too_short"));
    assert_eq!(
        short.json()["detail"][0]["loc"],
        json!(["query", "commit_sha"])
    );

    let long = ingest(&app, &[("commit_sha", &"x".repeat(65))], passing_report()).await;
    assert_eq!(long.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(long.json()["detail"][0]["type"], json!("string_too_long"));
}

#[tokio::test]
async fn ingest_rejects_a_root_that_climbs_out() {
    let db = TestDb::new().await.expect("a test database is available");
    let reply = ingest(&test_app(&db), &[("root", "../etc")], passing_report()).await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        reply.json(),
        json!({"detail": "root must not contain '..', got '../etc'"})
    );
}

#[tokio::test]
async fn ingest_rejects_a_query_that_is_not_an_integer() {
    // `line_base` is an integer in the query, so `abc` and an empty value are
    // `int_parsing` with the published sentence, and `1.0` is the integer 1 rather
    // than a refusal.
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    for value in ["abc", ""] {
        let reply = ingest(&app, &[("line_base", value)], passing_report()).await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "line_base={value}"
        );
        assert_eq!(
            reply.json()["detail"],
            json!([{
                "type": "int_parsing",
                "loc": ["query", "line_base"],
                "msg": "Input should be a valid integer, unable to parse string as an integer",
                "input": value,
            }]),
            "line_base={value}"
        );
    }
    let reply = ingest(&app, &[("line_base", "1.0")], passing_report()).await;
    assert_eq!(
        reply.status,
        StatusCode::ACCEPTED,
        "line_base=1.0: {}",
        reply.text()
    );
    assert_eq!(reply.json()["status"], json!("pending"));
}

#[tokio::test]
async fn the_writers_app_request_shape_is_accepted() {
    // actions/report/report.sh: a raw XML body typed application/xml, with the
    // attribution its workflow knows.
    let db = TestDb::new().await.expect("a test database is available");
    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri(
            "/api/ingest?repo=andrewthetechie%2Fwriters-app&project=backend&\
             commit_sha=9f8e7d6&branch=main&root=backend&\
             pipeline=.github%2Fworkflows%2Fci.yml&ci_run_id=12345&\
             ci_run_attempt=1&ci_job_id=100&default_branch=main",
        )
        .header("x-api-key", write_token(&db))
        .header("content-type", "application/xml")
        .body(Body::from(passing_report()))
        .expect("the fixture request builds");
    let reply = send(&test_app(&db), request).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    let stored = stored_reports(&db).await;
    let report = stored.first().expect("one Report");
    assert_eq!(report.root.as_deref(), Some("backend"));
    assert_eq!(report.ci_job_id.as_deref(), Some("100"));
    assert_eq!(report.default_branch.as_deref(), Some("main"));
}

#[tokio::test]
async fn the_reports_routes_answer_an_empty_queue() {
    // The summary route is registered before the id route, so "summary" is never
    // read as an id.
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let summary = get_as(&app, "/api/reports/summary").await;
    assert_eq!(summary.status, StatusCode::OK);
    assert_eq!(summary.json(), json!({"pending": 0, "failed": 0}));
    let list = get_as(&app, "/api/reports").await;
    assert_eq!(list.json(), json!([]));
    let missing = get_as(&app, "/api/reports/999").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.json(), json!({"detail": "Report not found"}));
    let request_reply = request(&app, Method::DELETE, "/api/reports/999").await;
    assert_eq!(request_reply.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn pipeline_ingest_cuts_off_an_oversized_body() {
    // The route keeps the app's JSON body limit, so a body past it is refused
    // while it is read rather than buffered.
    let db = TestDb::new().await.expect("a test database is available");
    let body = vec![b'a'; flakeradar::app::JSON_BODY_LIMIT + 1];
    let reply = post(
        &test_app(&db),
        "/api/ingest/pipeline",
        &[
            ("x-api-key", write_token(&db).as_str()),
            ("content-type", "application/json"),
        ],
        Body::from(body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        reply.json()["detail"],
        json!("Request body exceeds the size limit")
    );
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn refused_uploads_answer_before_reading_the_body() {
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let read_only = sign_in(&db, AccessLevel::Read, None).token;
    let out_of_scope = sign_in(&db, AccessLevel::Write, Some(&["acme/other"])).token;
    let failing = || {
        futures_util::stream::iter(vec![Err::<axum::body::Bytes, _>(std::io::Error::other(
            "the body was read",
        ))])
    };

    for token in [&read_only, &out_of_scope] {
        let request = axum::http::Request::builder()
            .method(Method::POST)
            .uri(ingest_uri(&[("repo", "acme/app")]))
            .header("x-api-key", token.as_str())
            .header("content-type", "application/xml")
            .body(Body::from_stream(failing()))
            .expect("the fixture request builds");
        let reply = send(&app.app, request).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text());
    }

    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri("/api/ingest/pipeline")
        .header("x-api-key", read_only.as_str())
        .header("content-type", "application/json")
        .body(Body::from_stream(failing()))
        .expect("the fixture request builds");
    let reply = send(&app.app, request).await;
    assert_eq!(
        reply.status,
        StatusCode::FORBIDDEN,
        "the pipeline upload refuses a read-only token before the body: {}",
        reply.text()
    );
}

#[tokio::test]
async fn ingest_answers_a_body_that_fails_while_it_is_read() {
    // A client that goes away mid-upload is not a size problem, so it must not be
    // reported as one.
    let db = TestDb::new().await.expect("a test database is available");
    let stream = futures_util::stream::iter(vec![
        Ok(axum::body::Bytes::from_static(b"<testsuite>")),
        Err(std::io::Error::other("the client went away")),
    ]);
    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri(ingest_uri(&[]))
        .header("x-api-key", write_token(&db))
        .body(Body::from_stream(stream))
        .expect("the fixture request builds");
    let reply = send(&test_app(&db), request).await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        reply.text().contains("Reading the report body failed"),
        "{}",
        reply.text()
    );
    assert_eq!(stored_reports(&db).await.len(), 0);
}

#[tokio::test]
async fn pipeline_ingest_answers_a_body_that_fails_while_it_is_read() {
    let db = TestDb::new().await.expect("a test database is available");
    let stream = futures_util::stream::iter(vec![
        Ok(axum::body::Bytes::from_static(b"{\"repo\":")),
        Err(std::io::Error::other("the client went away")),
    ]);
    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri("/api/ingest/pipeline")
        .header("x-api-key", write_token(&db))
        .header("content-type", "application/json")
        .body(Body::from_stream(stream))
        .expect("the fixture request builds");
    let reply = send(&test_app(&db), request).await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        reply.text().contains("Reading the request body failed"),
        "{}",
        reply.text()
    );
}

#[tokio::test]
async fn a_reports_list_counts_only_the_rows_it_holds() {
    let db = TestDb::new().await.expect("a test database is available");
    let project = make_project().create(&db).await;
    reports::Entity::insert(
        flakeradar_db::NewJunitReport {
            project_id: project.id,
            repo_id: project.repo_id,
            body: b"<testsuite/>".to_vec(),
            commit_sha: "abc".to_owned(),
            branch: "main".to_owned(),
            ci_run_id: String::new(),
            root: None,
            line_base: Some(1),
            ci_job_id: None,
            ci_run_attempt: None,
            pipeline: None,
            default_branch: None,
            trace_context: None,
            upload_forge: None,
        }
        .into_active_model(FIXTURE_INSTANT.fixed_offset()),
    )
    .exec(db.connection())
    .await
    .expect("a Report");
    let summary = get_as(&test_app(&db), "/api/reports/summary").await;
    assert_eq!(summary.json(), json!({"pending": 1, "failed": 0}));
    assert_eq!(
        reports::Entity::find()
            .filter(reports::Column::Status.eq("pending"))
            .count(db.connection())
            .await
            .expect("a count"),
        1
    );
}

/// Drains the queue the way the worker does.
async fn process_all(db: &TestDb) {
    let settings = flakeradar_db::processing::ProcessingSettings::default();
    while flakeradar_db::processing::process_next(db.connection(), &settings)
        .await
        .expect("processing a queued Report succeeds")
        .is_some()
    {}
}

#[tokio::test]
async fn a_processed_report_agrees_with_the_route() {
    // The route parses the upload to decide whether to accept it, and the
    // processor parses the same bytes again through the same function. So a
    // Report the route accepted must process cleanly: `processed`, with no
    // `RuntimeError:` or `ParseError:` text stored on the row.
    let db = TestDb::new().await.expect("a test database is available");
    let app = test_app(&db);
    let reply = ingest(&app, &[], passing_report()).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    process_all(&db).await;

    let report = stored_reports(&db).await;
    let report = report.first().expect("one Report");
    let served = get_as(&app, &format!("/api/reports/{}", report.id)).await;
    assert_eq!(served.status, StatusCode::OK);
    assert_eq!(served.json()["status"], json!("processed"));
    assert_eq!(served.json()["error"], Value::Null);
}

#[tokio::test]
async fn an_ingested_failure_in_an_empty_namespace_is_stored_as_failed() {
    // `xmlns=""` means no namespace, so the `<failure>` is the JUnit one and the
    // Test's stored `last_status` is `failed`.
    let db = TestDb::new().await.expect("a test database is available");
    let body = br#"<testsuite name="unit"><testcase classname="c" name="ns"><failure xmlns="" message="boom">x</failure></testcase></testsuite>"#.to_vec();
    let reply = ingest(&test_app(&db), &[], body).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    process_all(&db).await;

    let statuses: Vec<String> = flakeradar_db::entities::test_cases::Entity::find()
        .all(db.connection())
        .await
        .expect("the Test rows")
        .into_iter()
        .map(|test| test.last_status)
        .collect();
    assert_eq!(statuses, ["failed"]);
}

#[tokio::test]
async fn a_millisecond_timestamp_reaches_the_stored_job_execution() {
    // `1767225600000` is the shape `Date.now()` gives, and a number past 2e10 is
    // read as milliseconds, so this Job started at 2026-01-01. An unbounded
    // reading put the year past 9999, which no datetime holds, and the Report then
    // failed its own re-read: the Job's `started_at` was never stored at all.
    let db = TestDb::new().await.expect("a test database is available");
    let reply = pipeline(
        &test_app(&db),
        &json!({"jobs": [{"ci_job_id": "100", "name": "test", "status": "passed",
                          "started_at": 1_767_225_600_000_i64}]}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.text());
    process_all(&db).await;

    let executions = flakeradar_db::entities::job_executions::Entity::find()
        .all(db.connection())
        .await
        .expect("the Job execution rows");
    let started: Vec<Option<DateTime<FixedOffset>>> = executions
        .into_iter()
        .map(|execution| execution.started_at)
        .collect();
    assert_eq!(
        started,
        [Some(
            DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").expect("the fixture instant")
        )]
    );
}
