//! The dashboard read APIs: Repos, the Tests leaderboard, summaries, Test detail
//! and quarantine.
//!
//! The Test leaderboard, a Test's detail page and the filters they take. Every
//! assertion reads the response
//! the way the frontend and the actions do.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or an answer does not behave"
)]

use std::ops::Deref;

use axum::Router;
use axum::http::{HeaderValue, header};
use chrono::{DateTime, Duration, FixedOffset, NaiveDateTime, Utc};
use flakeradar_core::auth::AccessLevel;
use flakeradar_db::trackers::{self, RepoAssignmentChoice};
use flakeradar_test_support::{
    FixedClock, Reply, SignedIn, TestDb, get, make_execution, make_project, make_run,
    make_test_case, make_test_score, make_tracker, request_with_headers, send, settings, sign_in,
};

use sea_orm::ConnectionTrait as _;
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use serde_json::{Value, json};

/// The app over `db`, with `pairs` of settings.
fn raw_app(db: &TestDb, pairs: &[(&str, &str)]) -> Router {
    flakeradar_test_support::app(db, pairs)
}

/// Inserts a signed-in write user's cookie when the request names no credential.
fn with_caller(router: Router, caller: SignedIn) -> Router {
    router.layer(axum::middleware::from_fn(
        move |mut request: axum::extract::Request, next: axum::middleware::Next| {
            let caller = caller.clone();
            async move {
                let headers = request.headers_mut();
                if !headers.contains_key(header::COOKIE)
                    && !headers.contains_key(header::AUTHORIZATION)
                    && !headers.contains_key("x-api-key")
                {
                    headers.insert(
                        header::COOKIE,
                        HeaderValue::from_str(&caller.cookie).expect("a cookie value"),
                    );
                    headers.insert(
                        header::ORIGIN,
                        HeaderValue::from_static("http://localhost:5173"),
                    );
                    headers.insert(header::HOST, HeaderValue::from_static("localhost:5173"));
                }
                next.run(request).await
            }
        },
    ))
}

/// An app over `db` with a write User caller of every Repo.
fn app(db: &TestDb, pairs: &[(&str, &str)]) -> Router {
    let caller = sign_in(db, AccessLevel::Write, None);
    with_caller(raw_app(db, pairs), caller)
}

/// A timestamp `hours` before now, as the database stores it.
fn hours_ago(hours: i64) -> DateTimeWithTimeZone {
    (Utc::now() - Duration::hours(hours)).fixed_offset()
}

/// The UTC day `days` before today.
fn day(days: i64) -> chrono::NaiveDate {
    (Utc::now() - Duration::days(days)).date_naive()
}

/// The `(repo, project, name)` triples of a leaderboard page.
fn names(page: &Value) -> Vec<(String, String, String)> {
    page["items"]
        .as_array()
        .expect("items is a list")
        .iter()
        .map(|item| {
            (
                item["repo"].as_str().expect("a repo").to_owned(),
                item["project"].as_str().expect("a project").to_owned(),
                item["name"].as_str().expect("a name").to_owned(),
            )
        })
        .collect()
}

/// The names of a page's items, in the order it lists them.
fn item_names(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .expect("items is a list")
        .iter()
        .map(|item| item["name"].as_str().expect("a name").to_owned())
        .collect()
}

/// The writers-app / fantasy fixture the read tests are asserted over.
async fn seed(db: &TestDb) {
    let connection = db.connection();
    let wb = make_project()
        .repo("andrewthetechie/writers-app")
        .project("backend")
        .root("server")
        .build(connection)
        .await
        .expect("the backend project");
    let wf = make_project()
        .repo("andrewthetechie/writers-app")
        .project("frontend")
        .build(connection)
        .await
        .expect("the frontend project");
    let fb = make_project()
        .repo("andrewthetechie/fantasy")
        .project("backend")
        .build(connection)
        .await
        .expect("the fantasy project");
    make_test_case(&wb)
        .name("test_flaky")
        .flakiness_score(0.8)
        .confirmed_flake_count(2)
        .last_seen_at(hours_ago(3))
        .build(connection)
        .await
        .expect("the flaky test");
    make_test_case(&wb)
        .name("test_suspect")
        .flakiness_score(0.1)
        .last_seen_at(hours_ago(2))
        .build(connection)
        .await
        .expect("the suspect test");
    let stable = make_test_case(&wb)
        .name("test_stable")
        .flakiness_score(0.0)
        .build(connection)
        .await
        .expect("the stable test");
    make_test_case(&wf)
        .name("renders")
        .classname("src/app.test.ts")
        .file("src/app.test.ts")
        .line(4)
        .flakiness_score(0.2)
        .last_seen_at(hours_ago(1))
        .build(connection)
        .await
        .expect("the frontend test");
    make_test_case(&fb)
        .name("test_flaky")
        .flakiness_score(0.5)
        .last_seen_at(hours_ago(5))
        .build(connection)
        .await
        .expect("the fantasy flaky test");
    let run = make_run(&wb).build(connection).await.expect("a run");
    make_execution(&stable, &run)
        .build(connection)
        .await
        .expect("an execution");
}

/// The plain-text 500 a read layer gives for a row it cannot type.
const UNUSABLE_ROW: (u16, &str) = (500, "Internal Server Error");

#[tokio::test]
async fn a_stored_score_that_is_no_score_refuses_the_row() {
    // `flakiness_score` is a plain `double precision`, so a row written by hand can
    // hold `NaN`. No rule of this server computes a score outside 0 to 1, so the
    // read has no truthful number to serve and refuses the row instead of answering
    // the JSON `null` its own schema says is not a number.
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    sea_orm::ConnectionTrait::execute_unprepared(
        db.connection(),
        "UPDATE test_cases SET flakiness_score = 'NaN'",
    )
    .await
    .expect("the score is written");
    let reply = get(
        &app(&db, &[]),
        "/api/tests?repo=andrewthetechie/writers-app",
    )
    .await;
    let (status, body) = UNUSABLE_ROW;
    assert_eq!(reply.status, status, "{}", reply.text());
    assert_eq!(reply.text(), body);
}

#[tokio::test]
async fn a_stored_fingerprint_that_is_no_digest_refuses_the_row() {
    // A fingerprint is the SHA-1 of a Test identity, so a 4-character word is not
    // one: serving it would hand a consumer an id no lookup can repeat.
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    sea_orm::ConnectionTrait::execute_unprepared(
        db.connection(),
        "UPDATE test_cases SET fingerprint = 'nope' WHERE id = (SELECT min(id) FROM test_cases)",
    )
    .await
    .expect("the fingerprint is written");
    let reply = get(
        &app(&db, &[]),
        "/api/tests?repo=andrewthetechie/writers-app",
    )
    .await;
    let (status, body) = UNUSABLE_ROW;
    assert_eq!(reply.status, status, "{}", reply.text());
    assert_eq!(reply.text(), body);
}

#[tokio::test]
async fn repos_endpoint_lists_each_repo_with_its_projects() {
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    let reply = get(&app(&db, &[]), "/api/repos").await;
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.json(),
        json!([
            {"name": "andrewthetechie/fantasy", "projects": [{"name": "backend", "root": ""}]},
            {
                "name": "andrewthetechie/writers-app",
                "projects": [
                    {"name": "backend", "root": "server"},
                    {"name": "frontend", "root": ""}
                ]
            }
        ])
    );
}

#[tokio::test]
async fn default_leaderboard_hides_stable_and_sorts_by_score() {
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    let page = get(&app(&db, &[]), "/api/tests").await.json();
    assert_eq!(page["total"], 4);
    assert_eq!(page["page"], 1);
    assert_eq!(page["page_size"], 50);
    assert_eq!(
        names(&page),
        vec![
            (
                "andrewthetechie/writers-app".to_owned(),
                "backend".to_owned(),
                "test_flaky".to_owned()
            ),
            (
                "andrewthetechie/fantasy".to_owned(),
                "backend".to_owned(),
                "test_flaky".to_owned()
            ),
            (
                "andrewthetechie/writers-app".to_owned(),
                "frontend".to_owned(),
                "renders".to_owned()
            ),
            (
                "andrewthetechie/writers-app".to_owned(),
                "backend".to_owned(),
                "test_suspect".to_owned()
            ),
        ]
    );
    let tiers: Vec<&str> = page["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["tier"].as_str().expect("a tier"))
        .collect();
    assert_eq!(tiers, ["flaky", "flaky", "suspect", "suspect"]);
    assert_eq!(page["items"][2]["file"], json!("src/app.test.ts"));
    assert_eq!(page["items"][2]["line"], json!(4));
}

#[tokio::test]
async fn scope_takes_a_repo_and_a_project_that_needs_it() {
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    let app = app(&db, &[]);
    let repo = get(&app, "/api/tests?repo=AndrewTheTechie/Writers-App")
        .await
        .json();
    assert_eq!(
        repo["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["repo"].as_str().expect("a repo"))
            .collect::<Vec<_>>(),
        ["andrewthetechie/writers-app"; 3]
    );
    assert_eq!(repo["total"], 3);

    let project = get(
        &app,
        "/api/tests?repo=andrewthetechie/writers-app&project=backend&include_stable=true",
    )
    .await
    .json();
    assert_eq!(
        item_names(&project),
        ["test_flaky", "test_suspect", "test_stable"]
    );

    assert_eq!(get(&app, "/api/tests?project=backend").await.status, 422);
    assert_eq!(get(&app, "/api/tests?repo=nope").await.status, 422);
    let unknown = get(&app, "/api/tests?repo=someone/else").await.json();
    assert_eq!(
        unknown,
        json!({"items": [], "total": 0, "page": 1, "page_size": 50})
    );
}

#[tokio::test]
async fn sorting_and_pagination_follow_the_order_keys() {
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    let app = app(&db, &[]);
    let proven = get(&app, "/api/tests?sort=proven").await.json();
    assert_eq!(proven["items"][0]["confirmed_flake_count"], 2);
    let seen = get(&app, "/api/tests?sort=last_seen").await.json();
    assert_eq!(
        item_names(&seen),
        ["renders", "test_suspect", "test_flaky", "test_flaky"]
    );
    let second = get(&app, "/api/tests?page=2&page_size=3").await.json();
    assert_eq!(second["total"], 4);
    assert_eq!(second["items"].as_array().expect("items").len(), 1);
    assert_eq!(get(&app, "/api/tests?page_size=101").await.status, 422);
    assert_eq!(get(&app, "/api/tests?sort=name").await.status, 422);

    // The impact order is accepted on both leaderboards; the order itself is
    // proven at the db level, where the fixtures can set the impact. Here nothing
    // is in the window, so every row ties at zero and the score order stands.
    let impact = get(&app, "/api/tests?sort=impact").await;
    assert_eq!(impact.status, 200, "{}", impact.text());
    assert_eq!(
        item_names(&impact.json()),
        ["test_flaky", "test_flaky", "renders", "test_suspect"]
    );
    let jobs = get(&app, "/api/jobs?sort=impact").await;
    assert_eq!(jobs.status, 200, "{}", jobs.text());

    // The 422 and the OpenAPI parameter name all four values.
    let bogus = get(&app, "/api/tests?sort=bogus").await.json();
    assert_eq!(
        bogus["detail"][0],
        json!({
            "type": "literal_error",
            "loc": ["query", "sort"],
            "msg": "Input should be 'score', 'last_seen', 'proven' or 'impact'",
            "input": "bogus",
            "ctx": {"expected": "'score', 'last_seen', 'proven' or 'impact'"},
        })
    );
    let document = get(&app, "/openapi.json").await.json();
    for path in ["/api/tests", "/api/jobs"] {
        let sort = document["paths"][path]["get"]["parameters"]
            .as_array()
            .expect("the operation has parameters")
            .iter()
            .find(|parameter| parameter["name"] == json!("sort"))
            .expect("the sort parameter");
        assert_eq!(
            sort["description"],
            json!("score, last_seen, proven or impact"),
            "{path}"
        );
    }
}

#[tokio::test]
async fn a_page_past_the_end_is_empty_but_still_counts() {
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    let page = get(&app(&db, &[]), "/api/tests?page=5&page_size=2")
        .await
        .json();
    assert_eq!(page["items"], json!([]));
    assert_eq!(page["total"], 4);
    assert_eq!(page["page"], 5);
}

#[tokio::test]
async fn the_file_filter_is_a_literal_substring() {
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    let app = app(&db, &[]);
    let page = get(&app, "/api/tests?file=app.test").await.json();
    assert_eq!(item_names(&page), ["renders"]);
    // A wildcard in the filter matches itself, not everything.
    assert_eq!(get(&app, "/api/tests?file=%25").await.json()["total"], 0);
    // An underscore is literal too, so "app.test" does not match "appXtest".
    assert_eq!(
        get(&app, "/api/tests?file=app_test").await.json()["total"],
        0
    );
    // A backslash is literal.
    assert_eq!(get(&app, "/api/tests?file=%5C").await.json()["total"], 0);
}

#[tokio::test]
async fn the_broken_filter_lists_broken_stable_tests() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("andrewthetechie/writers-app")
        .project("backend")
        .create(&db)
        .await;
    make_test_case(&project)
        .name("test_broken")
        .fail_streak(5)
        .create(&db)
        .await;
    make_test_case(&project)
        .name("test_passing")
        .create(&db)
        .await;

    let app = app(&db, &[]);
    let default = get(&app, "/api/tests?repo=andrewthetechie/writers-app")
        .await
        .json();
    assert_eq!(default["total"], 0);

    let broken = get(
        &app,
        "/api/tests?repo=andrewthetechie/writers-app&broken=true",
    )
    .await
    .json();
    assert_eq!(item_names(&broken), ["test_broken"]);
    assert_eq!(broken["items"][0]["broken"], true);
    assert_eq!(broken["items"][0]["fail_streak"], 5);
}

/// The app over `db`, on a clock that always reads `instant`.
fn app_at(db: &TestDb, instant: DateTime<FixedOffset>) -> Router {
    let state =
        flakeradar::app::AppState::new(db.connection().clone(), std::sync::Arc::new(settings(&[])))
            .expect("the app state builds")
            .with_clock(std::sync::Arc::new(FixedClock::new(instant)));
    let caller = sign_in(db, AccessLevel::Write, None);
    with_caller(flakeradar::app::build_app(state), caller)
}

#[tokio::test]
async fn the_new_filter_lists_only_tests_first_seen_in_the_window() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("andrewthetechie/writers-app")
        .project("backend")
        .create(&db)
        .await;
    let seen = |at: &str| DateTime::parse_from_rfc3339(at).expect("a fixed instant");
    // Both rows keep the factory's default score of 0, so they are Stable: listing
    // the fresh one is the `new` filter's own stable keep, not a flaky row's.
    make_test_case(&project)
        .name("fresh")
        .first_seen_at(seen("2026-10-15T00:00:00+00:00"))
        .create(&db)
        .await;
    make_test_case(&project)
        .name("old")
        .first_seen_at(seen("2026-10-01T00:00:00+00:00"))
        .create(&db)
        .await;

    let app = app_at(&db, seen("2026-10-20T09:00:00+00:00"));
    let fresh = get(&app, "/api/tests?repo=andrewthetechie/writers-app&new=true").await;
    assert_eq!(fresh.status, 200);
    let fresh = fresh.json();
    assert_eq!(item_names(&fresh), ["fresh"]);
    assert_eq!(fresh["items"][0]["new"], true);
    // Without the filter, the stable-hiding default still hides both rows, as it
    // does today.
    let default = get(&app, "/api/tests?repo=andrewthetechie/writers-app")
        .await
        .json();
    assert_eq!(default["total"], 0);
    assert_eq!(default["items"], json!([]));
    // A lax bool that is not a bool is refused like every other.
    let maybe = get(
        &app,
        "/api/tests?repo=andrewthetechie/writers-app&new=maybe",
    )
    .await;
    assert_eq!(maybe.status, 422);
    assert_eq!(
        maybe.json()["detail"],
        json!([{
            "type": "bool_parsing",
            "loc": ["query", "new"],
            "msg": "Input should be a valid boolean, unable to interpret input",
            "input": "maybe",
        }]),
        "{}",
        maybe.text()
    );
    // The served OpenAPI document lists the parameter.
    let document = get(&app, "/openapi.json").await.json();
    let parameters: Vec<&str> = document["paths"]["/api/tests"]["get"]["parameters"]
        .as_array()
        .expect("the operation has parameters")
        .iter()
        .map(|parameter| parameter["name"].as_str().expect("a parameter name"))
        .collect();
    assert!(parameters.contains(&"new"), "{parameters:?}");
}

#[tokio::test]
async fn the_broken_filter_lists_nothing_when_detection_is_disabled() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("andrewthetechie/writers-app")
        .project("backend")
        .create(&db)
        .await;
    make_test_case(&project)
        .name("test_broken")
        .fail_streak(5)
        .create(&db)
        .await;
    let broken = get(
        &app(&db, &[("FLAKERADAR_BROKEN_STREAK", "0")]),
        "/api/tests?repo=andrewthetechie/writers-app&broken=true",
    )
    .await
    .json();
    assert_eq!(
        broken,
        json!({"items": [], "total": 0, "page": 1, "page_size": 50})
    );
}

#[tokio::test]
async fn the_summary_counts_one_scope() {
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    let app = app(&db, &[]);
    let everything = get(&app, "/api/summary").await.json();
    assert_eq!(
        everything,
        json!({
            "total_tests": 5,
            "flaky_tests": 2,
            "suspect_tests": 2,
            "confirmed_flaky_tests": 1,
            "new_flaky_7d": 2,
            "total_runs": 1,
            "executions_30d": 0,
            "failures_30d": 0,
            "flake_threshold": 0.3,
            "category_counts": {
                "network": 0, "environment": 0, "timing": 0, "assertion": 0, "other": 0
            }
        })
    );
    let one = get(&app, "/api/summary?repo=andrewthetechie/fantasy")
        .await
        .json();
    assert_eq!(one["total_tests"], 1);
    assert_eq!(one["flaky_tests"], 1);
    assert_eq!(one["total_runs"], 0);
}

#[tokio::test]
async fn the_summary_sums_the_last_thirty_days_in_scope() {
    let db = TestDb::new().await.expect("a test database");
    let backend = make_project()
        .repo("acme/app")
        .project("backend")
        .create(&db)
        .await;
    let elsewhere = make_project()
        .repo("acme/other")
        .project("backend")
        .create(&db)
        .await;
    let test = make_test_case(&backend)
        .name("test_flaky")
        .flakiness_score(0.6)
        .create(&db)
        .await;
    let other = make_test_case(&elsewhere)
        .name("test_elsewhere")
        .flakiness_score(0.6)
        .create(&db)
        .await;
    for (entity, days, executions, failures) in
        [(&test, 0, 10, 2), (&test, 3, 5, 1), (&test, 31, 100, 50)]
    {
        make_test_score(entity, day(days), 0.6)
            .executions(executions)
            .failures(failures)
            .create(&db)
            .await;
    }
    make_test_score(&other, day(0), 0.6)
        .executions(7)
        .failures(7)
        .create(&db)
        .await;

    let app = app(&db, &[]);
    let everything = get(&app, "/api/summary").await.json();
    assert_eq!(everything["executions_30d"], 22);
    assert_eq!(everything["failures_30d"], 10);
    let scoped = get(&app, "/api/summary?repo=acme/app").await.json();
    assert_eq!(scoped["executions_30d"], 15);
    assert_eq!(scoped["failures_30d"], 3);
    let other_repo = get(&app, "/api/summary?repo=acme/other").await.json();
    assert_eq!(other_repo["executions_30d"], 7);
    assert_eq!(other_repo["failures_30d"], 7);
}

#[tokio::test]
async fn new_flaky_seven_days_counts_a_test_with_no_old_history() {
    let db = TestDb::new().await.expect("a test database");
    let backend = make_project()
        .repo("acme/app")
        .project("backend")
        .create(&db)
        .await;
    let frontend = make_project()
        .repo("acme/app")
        .project("frontend")
        .create(&db)
        .await;
    let other = make_project()
        .repo("acme/other")
        .project("backend")
        .create(&db)
        .await;
    let mut made = Vec::new();
    for name in [
        "crossed",
        "at_threshold",
        "old_flaky",
        "boundary",
        "recent",
        "newest_old_low",
        "newest_old_high",
    ] {
        made.push(
            make_test_case(&backend)
                .name(name)
                .flakiness_score(0.6)
                .create(&db)
                .await,
        );
    }
    make_test_case(&backend)
        .name("suspect")
        .flakiness_score(0.1)
        .create(&db)
        .await;
    make_test_case(&frontend)
        .name("fresh")
        .flakiness_score(0.6)
        .create(&db)
        .await;
    make_test_case(&other)
        .name("elsewhere")
        .flakiness_score(0.6)
        .create(&db)
        .await;
    let crossed = &made[0];
    let at_threshold = &made[1];
    let old_flaky = &made[2];
    let boundary = &made[3];
    let recent = &made[4];
    let newest_old_low = &made[5];
    let newest_old_high = &made[6];
    for (entity, days, score) in [
        (crossed, 20, 0.1),
        (crossed, 3, 0.6),
        (at_threshold, 10, 0.3),
        (old_flaky, 30, 0.6),
        (boundary, 7, 0.6),
        (recent, 6, 0.6),
        (newest_old_low, 25, 0.6),
        (newest_old_low, 10, 0.1),
        (newest_old_high, 25, 0.1),
        (newest_old_high, 10, 0.6),
    ] {
        make_test_score(entity, day(days), score).create(&db).await;
    }

    let app = app(&db, &[]);
    let scoped = get(&app, "/api/summary?repo=acme/app&project=backend")
        .await
        .json();
    assert_eq!(scoped["flaky_tests"], 7);
    assert_eq!(scoped["new_flaky_7d"], 3);
    let repo = get(&app, "/api/summary?repo=acme/app").await.json();
    assert_eq!(repo["flaky_tests"], 8);
    assert_eq!(repo["new_flaky_7d"], 4);
    assert_eq!(
        get(&app, "/api/summary?repo=acme/other").await.json()["new_flaky_7d"],
        1
    );
    assert_eq!(get(&app, "/api/summary").await.json()["new_flaky_7d"], 5);
}

#[tokio::test]
async fn the_category_filter_and_the_counts_agree() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/app")
        .project("backend")
        .create(&db)
        .await;
    for (name, score, category) in [
        ("A", 0.8, "timing"),
        ("B", 0.2, "network"),
        ("C", 0.5, "timing"),
        ("D", 0.0, "timing"),
    ] {
        make_test_case(&project)
            .name(name)
            .flakiness_score(score)
            .failure_category(category)
            .create(&db)
            .await;
    }

    let app = app(&db, &[]);
    let timing = get(&app, "/api/tests?repo=acme/app&category=timing")
        .await
        .json();
    assert_eq!(item_names(&timing), ["A", "C"]);
    assert_eq!(timing["total"], 2);
    let with_stable = get(
        &app,
        "/api/tests?repo=acme/app&category=timing&include_stable=true",
    )
    .await
    .json();
    assert_eq!(item_names(&with_stable), ["A", "C", "D"]);
    assert_eq!(get(&app, "/api/tests?category=bogus").await.status, 422);
    let summary = get(&app, "/api/summary?repo=acme/app").await.json();
    assert_eq!(
        summary["category_counts"],
        json!({"network": 1, "environment": 0, "timing": 2, "assertion": 0, "other": 0})
    );
}

#[tokio::test]
async fn the_trend_comes_from_the_score_history() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/app")
        .project("backend")
        .create(&db)
        .await;
    let a = make_test_case(&project)
        .name("A")
        .flakiness_score(0.5)
        .create(&db)
        .await;
    let b = make_test_case(&project)
        .name("B")
        .flakiness_score(0.5)
        .create(&db)
        .await;
    make_test_score(&a, day(20), 0.1).create(&db).await;
    make_test_score(&b, day(3), 0.5).create(&db).await;

    let page = get(&app(&db, &[]), "/api/tests?repo=acme/app").await.json();
    let by_name: std::collections::BTreeMap<String, Value> = page["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            (
                item["name"].as_str().expect("a name").to_owned(),
                item.clone(),
            )
        })
        .collect();
    assert_eq!(by_name["A"]["trend"], "worsening");
    assert_eq!(by_name["B"]["trend"], Value::Null);
    assert!(by_name["A"].get("clean_streak").is_some());
}

#[tokio::test]
async fn new_within_days_filters_before_paging() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/app")
        .project("backend")
        .create(&db)
        .await;
    let crossed = make_test_case(&project)
        .name("crossed")
        .flakiness_score(0.6)
        .create(&db)
        .await;
    let old_flaky = make_test_case(&project)
        .name("old_flaky")
        .flakiness_score(0.6)
        .create(&db)
        .await;
    let brand_new = make_test_case(&project)
        .name("brand_new")
        .flakiness_score(0.6)
        .create(&db)
        .await;
    make_test_case(&project)
        .name("no_history")
        .flakiness_score(0.6)
        .create(&db)
        .await;
    make_test_case(&project)
        .name("suspect")
        .flakiness_score(0.1)
        .create(&db)
        .await;
    for (entity, days, score) in [
        (&crossed, 20, 0.1),
        (&crossed, 3, 0.6),
        (&old_flaky, 30, 0.6),
        (&brand_new, 1, 0.6),
    ] {
        make_test_score(entity, day(days), score).create(&db).await;
    }

    let app = app(&db, &[]);
    let week = get(&app, "/api/tests?repo=acme/app&new_within_days=7")
        .await
        .json();
    let mut found = item_names(&week);
    found.sort();
    assert_eq!(found, ["brand_new", "crossed", "no_history"]);
    assert_eq!(week["total"], 3);
    let first = get(
        &app,
        "/api/tests?repo=acme/app&new_within_days=7&page_size=2&page=1",
    )
    .await
    .json();
    assert_eq!(first["items"].as_array().expect("items").len(), 2);
    assert_eq!(first["total"], 3);
    let second = get(
        &app,
        "/api/tests?repo=acme/app&new_within_days=7&page_size=2&page=2",
    )
    .await
    .json();
    let mut both = item_names(&first);
    both.extend(item_names(&second));
    both.sort();
    assert_eq!(both, ["brand_new", "crossed", "no_history"]);

    let two = get(&app, "/api/tests?repo=acme/app&new_within_days=2")
        .await
        .json();
    let mut recent = item_names(&two);
    recent.sort();
    assert_eq!(recent, ["brand_new", "no_history"]);
    assert_eq!(two["total"], 2);
    assert_eq!(
        get(&app, "/api/tests?repo=acme/app&new_within_days=0")
            .await
            .status,
        422
    );
    assert_eq!(
        get(&app, "/api/tests?repo=acme/app&new_within_days=91")
            .await
            .status,
        422
    );
}

#[tokio::test]
async fn q_matches_a_name_across_repos() {
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    let page = get(&app(&db, &[]), "/api/tests?q=flaky").await.json();
    assert_eq!(item_names(&page), ["test_flaky", "test_flaky"]);
    assert_eq!(page["total"], 2);
}

#[tokio::test]
async fn q_is_a_case_insensitive_literal_substring() {
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    let app = app(&db, &[]);
    // Matches the file and the classname.
    let page = get(&app, "/api/tests?q=APP.TEST").await.json();
    assert_eq!(item_names(&page), ["renders"]);
    // "%" and "_" and "\" match themselves.
    assert_eq!(get(&app, "/api/tests?q=%25").await.json()["total"], 0);
    // "_test" would match ".test_mod" if "_" were a wildcard; it is literal.
    assert_eq!(get(&app, "/api/tests?q=_test").await.json()["total"], 0);
    assert_eq!(get(&app, "/api/tests?q=test_").await.json()["total"], 4);
    assert_eq!(get(&app, "/api/tests?q=%5C").await.json()["total"], 0);
}

#[tokio::test]
async fn q_includes_stable_tests_and_composes_with_a_project() {
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    let app = app(&db, &[]);
    // A search term keeps stable rows visible without include_stable.
    let page = get(&app, "/api/tests?q=stable").await.json();
    assert_eq!(item_names(&page), ["test_stable"]);
    assert_eq!(page["total"], 1);
    let scoped = get(
        &app,
        "/api/tests?repo=andrewthetechie/writers-app&project=backend&q=stable",
    )
    .await
    .json();
    assert_eq!(item_names(&scoped), ["test_stable"]);
    // An empty q behaves as absent.
    assert_eq!(get(&app, "/api/tests?q=").await.json()["total"], 4);
}

#[tokio::test]
async fn q_rejects_a_query_over_two_hundred_characters() {
    let db = TestDb::new().await.expect("a test database");
    seed(&db).await;
    let overlong = "a".repeat(201);
    let reply = get(&app(&db, &[]), &format!("/api/tests?q={overlong}")).await;
    assert_eq!(reply.status, 422);
    assert_eq!(reply.json()["detail"][0]["type"], "string_too_long");
    assert_eq!(reply.json()["detail"][0]["loc"], json!(["query", "q"]));
}

/// The fixture the quarantine tests are asserted over.
async fn seed_quarantine(db: &TestDb) {
    let project = make_project()
        .repo("acme/app")
        .project("backend")
        .create(db)
        .await;
    make_test_case(&project)
        .name("quarantined_stable")
        .quarantined()
        .github_issue_number(3)
        .create(db)
        .await;
    make_test_case(&project).name("stable").create(db).await;
    make_test_case(&project)
        .name("quarantined_flaky")
        .flakiness_score(0.8)
        .quarantined()
        .create(db)
        .await;
    make_test_case(&project)
        .name("flaky")
        .flakiness_score(0.6)
        .github_issue_number(4)
        .create(db)
        .await;
}

#[tokio::test]
async fn the_quarantined_filter_includes_stable_tests() {
    let db = TestDb::new().await.expect("a test database");
    seed_quarantine(&db).await;
    let app = app(&db, &[]);
    let page = get(&app, "/api/tests?repo=acme/app&quarantined=true")
        .await
        .json();
    assert_eq!(
        item_names(&page),
        ["quarantined_flaky", "quarantined_stable"]
    );
    assert_eq!(page["total"], 2);
    let default = get(&app, "/api/tests?repo=acme/app").await.json();
    assert_eq!(item_names(&default), ["quarantined_flaky", "flaky"]);
}

/// A timestamp `days` from now, as the database stores it.
fn days_from_now(days: i64) -> DateTimeWithTimeZone {
    (Utc::now() + Duration::days(days)).fixed_offset()
}

/// The acknowledgement fixture: a stable and a flaky Test acknowledged for a
/// week, a flaky Test nobody acknowledged, and one acknowledged in the past.
async fn seed_acknowledge(db: &TestDb) {
    let project = make_project()
        .repo("acme/app")
        .project("backend")
        .create(db)
        .await;
    make_test_case(&project)
        .name("acked_stable")
        .acknowledged_until(days_from_now(7))
        .acknowledge_reason("known")
        .create(db)
        .await;
    make_test_case(&project)
        .name("acked_flaky")
        .flakiness_score(0.8)
        .acknowledged_until(days_from_now(7))
        .acknowledge_reason("known")
        .create(db)
        .await;
    make_test_case(&project)
        .name("flaky")
        .flakiness_score(0.6)
        .create(db)
        .await;
    make_test_case(&project)
        .name("lapsed")
        .flakiness_score(0.5)
        .acknowledged_until(days_from_now(-1))
        .acknowledge_reason("known")
        .create(db)
        .await;
}

#[tokio::test]
async fn the_acknowledged_filter_includes_stable_tests() {
    let db = TestDb::new().await.expect("a test database");
    seed_acknowledge(&db).await;
    let app = app(&db, &[]);
    let page = get(&app, "/api/tests?repo=acme/app&acknowledged=true")
        .await
        .json();
    assert_eq!(item_names(&page), ["acked_flaky", "acked_stable"]);
    assert_eq!(page["total"], 2);
    let lapsed = get(&app, "/api/tests?repo=acme/app&acknowledged=false")
        .await
        .json();
    assert_eq!(item_names(&lapsed), ["flaky", "lapsed"]);
    assert_eq!(lapsed["total"], 2);
}

#[tokio::test]
async fn quarantined_false_excludes_quarantined_tests() {
    let db = TestDb::new().await.expect("a test database");
    seed_quarantine(&db).await;
    let app = app(&db, &[]);
    let page = get(&app, "/api/tests?repo=acme/app&quarantined=false")
        .await
        .json();
    assert_eq!(item_names(&page), ["flaky"]);
    let with_stable = get(
        &app,
        "/api/tests?repo=acme/app&quarantined=false&include_stable=true",
    )
    .await
    .json();
    assert_eq!(item_names(&with_stable), ["flaky", "stable"]);
}

#[tokio::test]
async fn the_issue_filter_and_the_quarantine_filter_compose() {
    let db = TestDb::new().await.expect("a test database");
    seed_quarantine(&db).await;
    let app = app(&db, &[]);
    let linked = get(
        &app,
        "/api/tests?repo=acme/app&has_issue=true&include_stable=true",
    )
    .await
    .json();
    assert_eq!(item_names(&linked), ["flaky", "quarantined_stable"]);
    let unlinked = get(
        &app,
        "/api/tests?repo=acme/app&has_issue=false&include_stable=true",
    )
    .await
    .json();
    assert_eq!(item_names(&unlinked), ["quarantined_flaky", "stable"]);
    let page = get(
        &app,
        "/api/tests?repo=acme/app&quarantined=true&has_issue=false",
    )
    .await
    .json();
    assert_eq!(item_names(&page), ["quarantined_flaky"]);
    assert_eq!(page["total"], 1);
    let only_linked = get(
        &app,
        "/api/tests?repo=acme/app&quarantined=true&has_issue=true",
    )
    .await
    .json();
    assert_eq!(item_names(&only_linked), ["quarantined_stable"]);
}

#[tokio::test]
async fn q_composes_with_a_category_and_keeps_a_stable_match() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/app")
        .project("backend")
        .create(&db)
        .await;
    // No classname carries a "d", so q=D can only hit a name.
    for (name, score, category) in [
        ("A", 0.8, "timing"),
        ("B", 0.2, "network"),
        ("C", 0.5, "timing"),
        ("D", 0.0, "timing"),
    ] {
        make_test_case(&project)
            .name(name)
            .classname("grp")
            .flakiness_score(score)
            .failure_category(category)
            .create(&db)
            .await;
    }
    let page = get(
        &app(&db, &[]),
        "/api/tests?repo=acme/app&category=timing&q=D",
    )
    .await
    .json();
    assert_eq!(item_names(&page), ["D"]);
    assert_eq!(page["total"], 1);
}

/// A test's history fixture: a failing then a passing execution.
async fn seed_detail(db: &TestDb, file: Option<&str>, line: Option<i32>, root: &str) -> i32 {
    let project = make_project()
        .repo("andrewthetechie/writers-app")
        .project("frontend")
        .root(root)
        .forge("github", "https://github.com")
        .create(db)
        .await;
    let mut builder = make_test_case(&project)
        .name("renders")
        .classname("src/app.test.ts")
        .flakiness_score(0.6)
        .confirmed_flake_count(1)
        .failure_category("assertion");
    if let Some(file) = file {
        builder = builder.file(file);
    }
    if let Some(line) = line {
        builder = builder.line(line);
    }
    let test = builder.create(db).await;
    let failing = make_run(&project)
        .commit_sha("aaa111")
        .ci_run_id("1")
        .create(db)
        .await;
    make_execution(&test, &failing)
        .status("failed")
        .message("expected 3")
        .details("Traceback\n  at src/app.test.ts:14")
        .failure_category("assertion")
        .create(db)
        .await;
    let passing = make_run(&project)
        .commit_sha("bbb222")
        .branch("feat")
        .ci_run_id("2")
        .create(db)
        .await;
    make_execution(&test, &passing)
        .status("passed")
        .attempt(1)
        .create(db)
        .await;
    test.id
}

#[tokio::test]
async fn history_includes_the_location_permalink_and_details() {
    let db = TestDb::new().await.expect("a test database");
    let test_id = seed_detail(&db, Some("src/app.test.ts"), Some(12), "frontend").await;
    let body = get(&app(&db, &[]), &format!("/api/tests/{test_id}/history"))
        .await
        .json();
    assert_eq!(body["test"]["repo"], "andrewthetechie/writers-app");
    assert_eq!(body["test"]["project"], "frontend");
    assert_eq!(body["test"]["tier"], "flaky");
    assert_eq!(
        body["location"],
        json!({
            "path": "frontend/src/app.test.ts",
            "line": 12,
            "url": "https://github.com/andrewthetechie/writers-app/blob/aaa111/frontend/src/app.test.ts#L12"
        })
    );
    assert_eq!(body["last_failing_sha"], "aaa111");
    assert_eq!(body["last_failing_branch"], "main");
    let statuses: Vec<&str> = body["executions"]
        .as_array()
        .expect("executions")
        .iter()
        .map(|execution| execution["status"].as_str().expect("a status"))
        .collect();
    assert_eq!(statuses, ["passed", "failed"]);
    assert_eq!(body["test"]["failure_category"], "assertion");
    assert_eq!(body["executions"][1]["failure_category"], "assertion");
    assert_eq!(body["executions"][0]["attempt"], 1);
    assert_eq!(
        body["executions"][1]["details"],
        "Traceback\n  at src/app.test.ts:14"
    );
    assert_eq!(body["executions"][1]["message"], "expected 3");
}

#[tokio::test]
async fn a_nested_repo_is_listed_filtered_searched_and_summarized() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("group/sub/app")
        .project("backend")
        .create(&db)
        .await;
    make_test_case(&project)
        .name("test_flaky")
        .classname("tests.test_nested")
        .file("tests/test_nested.py")
        .flakiness_score(0.6)
        .confirmed_flake_count(1)
        .create(&db)
        .await;
    let app = app(&db, &[]);

    let repos = get(&app, "/api/repos").await.json();
    assert_eq!(repos[0]["name"], json!("group/sub/app"));
    assert_eq!(repos[0]["projects"][0]["name"], json!("backend"));

    let listed = get(
        &app,
        "/api/tests?repo=group%2Fsub%2Fapp&project=backend&include_stable=true",
    )
    .await
    .json();
    assert_eq!(listed["total"], json!(1));
    assert_eq!(listed["items"][0]["repo"], json!("group/sub/app"));
    assert_eq!(listed["items"][0]["name"], json!("test_flaky"));

    let raw = get(
        &app,
        "/api/tests?repo=group/sub/app&project=backend&include_stable=true",
    )
    .await
    .json();
    assert_eq!(raw, listed);

    let searched = get(
        &app,
        "/api/tests?repo=group%2Fsub%2Fapp&project=backend&q=nested",
    )
    .await
    .json();
    assert_eq!(searched["total"], json!(1));

    let summary = get(&app, "/api/summary?repo=group%2Fsub%2Fapp")
        .await
        .json();
    assert_eq!(summary["total_tests"], json!(1));
    assert_eq!(summary["flaky_tests"], json!(1));
}

#[tokio::test]
async fn history_limit_and_unknown_test() {
    let db = TestDb::new().await.expect("a test database");
    let test_id = seed_detail(&db, Some("src/app.test.ts"), Some(12), "frontend").await;
    let app = app(&db, &[]);
    let body = get(&app, &format!("/api/tests/{test_id}/history?limit=1"))
        .await
        .json();
    assert_eq!(body["executions"].as_array().expect("executions").len(), 1);
    let missing = get(&app, "/api/tests/9999/history").await;
    assert_eq!(missing.status, 404);
    assert_eq!(missing.json(), json!({"detail": "Test not found"}));
    assert_eq!(
        get(&app, &format!("/api/tests/{test_id}/history?limit=501"))
            .await
            .status,
        422
    );
}

#[tokio::test]
async fn a_location_anchors_only_a_positive_line() {
    let db = TestDb::new().await.expect("a test database");
    let test_id = seed_detail(&db, Some("src/app.test.ts"), Some(0), "").await;
    let body = get(&app(&db, &[]), &format!("/api/tests/{test_id}/history"))
        .await
        .json();
    assert_eq!(
        body["location"]["url"],
        "https://github.com/andrewthetechie/writers-app/blob/aaa111/src/app.test.ts"
    );
}

async fn location_url(app: &Router, test_id: i32) -> Value {
    get(app, &format!("/api/tests/{test_id}/history"))
        .await
        .json()
        .get("location")
        .and_then(|location| location.get("url"))
        .cloned()
        .unwrap_or(Value::Null)
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test walks every source Forge format and the unknown-Forge case"
)]
async fn a_location_url_follows_the_source_forge_and_is_null_when_none_is_known() {
    let db = TestDb::new().await.expect("a test database");
    let nested = make_project()
        .repo("group/sub/app")
        .project("frontend")
        .root("frontend")
        .create(&db)
        .await;
    let nested_test = make_test_case(&nested)
        .name("nested")
        .classname("src/app.test.ts")
        .file("src/app.test.ts")
        .line(12)
        .flakiness_score(0.6)
        .confirmed_flake_count(1)
        .create(&db)
        .await;
    let nested_run = make_run(&nested).commit_sha("aaa111").create(&db).await;
    make_execution(&nested_test, &nested_run)
        .status("failed")
        .create(&db)
        .await;
    let flat = make_project()
        .repo("acme/app")
        .project("frontend")
        .root("frontend")
        .create(&db)
        .await;
    let flat_test = make_test_case(&flat)
        .name("flat")
        .classname("src/app.test.ts")
        .file("src/app.test.ts")
        .line(12)
        .flakiness_score(0.6)
        .confirmed_flake_count(1)
        .create(&db)
        .await;
    let flat_run = make_run(&flat).commit_sha("aaa111").create(&db).await;
    make_execution(&flat_test, &flat_run)
        .status("failed")
        .create(&db)
        .await;
    let app = app(&db, &[]);
    let set_forge = |repo: &str, kind: Option<&str>, address: Option<&str>| {
        let sql = match (kind, address) {
            (Some(kind), Some(address)) => format!(
                "UPDATE repos SET forge_kind = '{kind}', forge_address = '{address}' \
                 WHERE name = '{repo}'"
            ),
            _ => format!(
                "UPDATE repos SET forge_kind = NULL, forge_address = NULL \
                 WHERE name = '{repo}'"
            ),
        };
        let connection = db.connection().clone();
        async move {
            connection
                .execute_unprepared(&sql)
                .await
                .expect("the Forge writes");
        }
    };

    set_forge("group/sub/app", Some("gitlab"), Some("https://gitlab.com")).await;
    assert_eq!(
        location_url(&app, nested_test.id).await,
        json!("https://gitlab.com/group/sub/app/-/blob/aaa111/frontend/src/app.test.ts#L12")
    );
    set_forge("group/sub/app", Some("github"), Some("https://github.com")).await;
    assert_eq!(
        location_url(&app, nested_test.id).await,
        Value::Null,
        "GitHub has no nested Repos"
    );
    set_forge(
        "group/sub/app",
        Some("forgejo"),
        Some("https://codeberg.org"),
    )
    .await;
    assert_eq!(
        location_url(&app, nested_test.id).await,
        Value::Null,
        "Forgejo has no nested Repos"
    );

    set_forge("acme/app", Some("github"), Some("https://github.com")).await;
    assert_eq!(
        location_url(&app, flat_test.id).await,
        json!("https://github.com/acme/app/blob/aaa111/frontend/src/app.test.ts#L12")
    );
    set_forge("acme/app", Some("forgejo"), Some("https://codeberg.org")).await;
    assert_eq!(
        location_url(&app, flat_test.id).await,
        json!("https://codeberg.org/acme/app/src/commit/aaa111/frontend/src/app.test.ts#L12")
    );
    set_forge(
        "acme/app",
        Some("gitlab"),
        Some("https://gitlab.example/gitlab"),
    )
    .await;
    assert_eq!(
        location_url(&app, flat_test.id).await,
        json!("https://gitlab.example/gitlab/acme/app/-/blob/aaa111/frontend/src/app.test.ts#L12")
    );

    set_forge("acme/app", None, None).await;
    assert_eq!(location_url(&app, flat_test.id).await, Value::Null);
}

#[tokio::test]
async fn a_location_url_uses_the_repos_tracker_forge_and_its_web_base() {
    let db = TestDb::new().await.expect("a test database");
    let _forgejo = make_tracker()
        .name("Forgejo")
        .kind("forgejo")
        .address("https://codeberg.org/api/v1")
        .create(&db)
        .await;
    let gitlab = make_tracker()
        .name("GitLab")
        .kind("gitlab")
        .address("https://gitlab.example/api/v4")
        .is_default(false)
        .create(&db)
        .await;
    let cases = [
        (
            "acme/app",
            "flat-forgejo",
            None,
            json!("https://codeberg.org/acme/app/src/commit/aaa111/frontend/src/app.test.ts#L12"),
        ),
        (
            "group/sub/app",
            "nested-gitlab",
            Some(gitlab.id),
            json!(
                "https://gitlab.example/group/sub/app/-/blob/aaa111/frontend/src/app.test.ts#L12"
            ),
        ),
        ("group/sub/forge", "nested-forgejo", None, Value::Null),
    ];
    let app = app(&db, &[]);
    for (repo, name, tracker_id, expected) in cases {
        let project = make_project()
            .repo(repo)
            .project("frontend")
            .root("frontend")
            .create(&db)
            .await;
        if let Some(tracker_id) = tracker_id {
            trackers::assign_repo(
                db.connection(),
                repo,
                &RepoAssignmentChoice {
                    use_default_tracker: false,
                    tracker_id: Some(tracker_id),
                    destination: None,
                },
                flakeradar_test_support::FIXTURE_INSTANT,
            )
            .await
            .expect("the Repo assignment stores");
        }
        let test = make_test_case(&project)
            .name(name)
            .classname("src/app.test.ts")
            .file("src/app.test.ts")
            .line(12)
            .flakiness_score(0.6)
            .confirmed_flake_count(1)
            .create(&db)
            .await;
        let run = make_run(&project).commit_sha("aaa111").create(&db).await;
        make_execution(&test, &run)
            .status("failed")
            .create(&db)
            .await;
        assert_eq!(location_url(&app, test.id).await, expected, "{repo}");
    }
}

#[tokio::test]
async fn a_location_url_uses_the_upload_forge_until_a_manual_or_tracker_forge_wins() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/upload")
        .project("frontend")
        .root("frontend")
        .upload_forge("gitlab", "https://gitlab.example")
        .create(&db)
        .await;
    let test = make_test_case(&project)
        .name("uploaded")
        .classname("src/app.test.ts")
        .file("src/app.test.ts")
        .line(12)
        .flakiness_score(0.6)
        .confirmed_flake_count(1)
        .create(&db)
        .await;
    let run = make_run(&project).commit_sha("aaa111").create(&db).await;
    make_execution(&test, &run)
        .status("failed")
        .create(&db)
        .await;
    let app = app(&db, &[]);
    assert_eq!(
        location_url(&app, test.id).await,
        json!("https://gitlab.example/acme/upload/-/blob/aaa111/frontend/src/app.test.ts#L12")
    );

    db.connection()
        .execute_unprepared(
            "UPDATE repos SET forge_kind = 'github', forge_address = 'https://github.com' \
             WHERE name = 'acme/upload'",
        )
        .await
        .expect("the manual Forge writes");
    assert_eq!(
        location_url(&app, test.id).await,
        json!("https://github.com/acme/upload/blob/aaa111/frontend/src/app.test.ts#L12"),
        "the manual Source forge wins over the upload Forge"
    );
    db.connection()
        .execute_unprepared(
            "UPDATE repos SET forge_kind = NULL, forge_address = NULL \
             WHERE name = 'acme/upload'",
        )
        .await
        .expect("the manual Forge clears");
    assert_eq!(
        location_url(&app, test.id).await,
        json!("https://gitlab.example/acme/upload/-/blob/aaa111/frontend/src/app.test.ts#L12"),
        "the upload Forge applies again once the manual Source forge is cleared"
    );

    make_tracker()
        .name("Codeberg")
        .kind("forgejo")
        .address("https://codeberg.org")
        .is_default(true)
        .create(&db)
        .await;
    assert_eq!(
        location_url(&app, test.id).await,
        json!("https://codeberg.org/acme/upload/src/commit/aaa111/frontend/src/app.test.ts#L12"),
        "a forge Tracker wins over the upload Forge"
    );
}

#[tokio::test]
async fn no_file_means_no_location() {
    let db = TestDb::new().await.expect("a test database");
    let test_id = seed_detail(&db, None, None, "frontend").await;
    let body = get(&app(&db, &[]), &format!("/api/tests/{test_id}/history"))
        .await
        .json();
    assert_eq!(body["location"], Value::Null);
    assert_eq!(body["last_failing_sha"], "aaa111");
}

#[tokio::test]
async fn a_test_that_never_failed_has_a_path_but_no_url() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .file("tests/test_a.py")
        .line(3)
        .create(&db)
        .await;
    let run = make_run(&project).create(&db).await;
    make_execution(&test, &run).create(&db).await;
    let body = get(&app(&db, &[]), &format!("/api/tests/{}/history", test.id))
        .await
        .json();
    assert_eq!(
        body["location"],
        json!({"path": "tests/test_a.py", "line": 3, "url": null})
    );
    assert_eq!(body["last_failing_sha"], Value::Null);
}

/// Sends a POST with a JSON body, as the frontend does.
async fn post(
    app: &Router,
    uri: &str,
    headers: &[(&str, &str)],
    body: impl Into<axum::body::Body>,
) -> Reply {
    let mut all: Vec<(&str, &str)> = headers.to_vec();
    if !all
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        all.push(("content-type", "application/json"));
    }
    flakeradar_test_support::post(app, uri, &all, body).await
}

/// A raw app plus a write caller, for tests that assert the anonymous answer.
struct TokenApp {
    app: Router,
    token: String,
    cookie: String,
}

impl Deref for TokenApp {
    type Target = Router;

    fn deref(&self) -> &Router {
        &self.app
    }
}

/// The cookie and same-origin headers a User write needs.
fn human_headers(app: &TokenApp) -> [(&'static str, &str); 3] {
    [
        ("cookie", &app.cookie),
        ("origin", "http://localhost:5173"),
        ("host", "localhost:5173"),
    ]
}

/// The raw app and a write caller.
fn token_app(db: &TestDb) -> TokenApp {
    let caller = sign_in(db, AccessLevel::Write, None);
    TokenApp {
        app: raw_app(db, &[]),
        token: caller.token,
        cookie: caller.cookie,
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture proves the whole quarantine contract in the order a human drives it"
)]
async fn quarantine_toggles_and_lists_one_project() {
    let db = TestDb::new().await.expect("a test database");
    let test_id = seed_detail(&db, Some("src/app.test.ts"), Some(12), "frontend").await;
    let other = make_project()
        .repo("andrewthetechie/writers-app")
        .project("backend")
        .create(&db)
        .await;
    make_test_case(&other)
        .name("renders")
        .quarantined()
        .create(&db)
        .await;

    let app = token_app(&db);
    let on = post(
        &app,
        &format!("/api/tests/{test_id}/quarantine"),
        &human_headers(&app),
        json!({"quarantined": true}).to_string(),
    )
    .await;
    assert_eq!(on.status, 200);
    assert_eq!(on.json()["quarantined"], true);
    assert!(on.json()["quarantined_at"].is_string());
    assert_eq!(on.json()["repo"], "andrewthetechie/writers-app");

    let url = "/api/quarantine?repo=andrewthetechie/writers-app&project=frontend";
    assert_eq!(get(&app, url).await.status, 401);
    let items = request_with_headers(
        &app,
        axum::http::Method::GET,
        url,
        &[("X-API-Key", &app.token)],
    )
    .await
    .json();
    assert_eq!(
        items,
        json!([{
            "suite": "unit",
            "classname": "src/app.test.ts",
            "name": "renders",
            "fingerprint": items[0]["fingerprint"],
            "file": "src/app.test.ts",
            "line": 12,
            "quarantined_at": items[0]["quarantined_at"],
            "reason": null,
            "expires_at": null
        }])
    );

    let reason_on = post(
        &app,
        &format!("/api/tests/{test_id}/quarantine"),
        &human_headers(&app),
        json!({"quarantined": true, "reason": "flaky on windows", "expires_in_days": 7})
            .to_string(),
    )
    .await;
    assert_eq!(reason_on.status, 200);
    assert_eq!(reason_on.json()["quarantine_reason"], "flaky on windows");
    let expires: DateTime<FixedOffset> = DateTime::parse_from_rfc3339(
        reason_on.json()["quarantine_expires_at"]
            .as_str()
            .expect("an expiry"),
    )
    .expect("the expiry is RFC 3339");
    let expected = Utc::now() + Duration::days(7);
    assert!((expires.with_timezone(&Utc) - expected).abs() < Duration::minutes(5));

    let items = request_with_headers(
        &app,
        axum::http::Method::GET,
        url,
        &[("X-API-Key", &app.token)],
    )
    .await
    .json();
    assert_eq!(items[0]["reason"], "flaky on windows");
    assert_eq!(
        items[0]["expires_at"],
        reason_on.json()["quarantine_expires_at"]
    );

    for days in [0, 366] {
        let bad = post(
            &app,
            &format!("/api/tests/{test_id}/quarantine"),
            &human_headers(&app),
            json!({"quarantined": true, "expires_in_days": days}).to_string(),
        )
        .await;
        assert_eq!(bad.status, 422);
        assert_eq!(
            bad.json()["detail"][0]["loc"],
            json!(["body", "expires_in_days"])
        );
    }
    let long_reason = post(
        &app,
        &format!("/api/tests/{test_id}/quarantine"),
        &human_headers(&app),
        json!({"quarantined": true, "reason": "x".repeat(501)}).to_string(),
    )
    .await;
    assert_eq!(long_reason.status, 422);
    assert_eq!(
        long_reason.json()["detail"][0]["loc"],
        json!(["body", "reason"])
    );

    // A rejected body never touched the stored decision.
    let items = request_with_headers(
        &app,
        axum::http::Method::GET,
        url,
        &[("X-API-Key", &app.token)],
    )
    .await
    .json();
    assert_eq!(items[0]["reason"], "flaky on windows");

    let re_on = post(
        &app,
        &format!("/api/tests/{test_id}/quarantine"),
        &human_headers(&app),
        json!({"quarantined": true}).to_string(),
    )
    .await;
    assert_eq!(re_on.json()["quarantine_reason"], Value::Null);
    assert_eq!(re_on.json()["quarantine_expires_at"], Value::Null);

    let default_project = request_with_headers(
        &app,
        axum::http::Method::GET,
        "/api/quarantine?repo=andrewthetechie/writers-app",
        &[("X-API-Key", &app.token)],
    )
    .await
    .json();
    assert_eq!(default_project, json!([]));
    assert_eq!(
        request_with_headers(
            &app,
            axum::http::Method::GET,
            "/api/quarantine?project=frontend",
            &[("X-API-Key", &app.token)],
        )
        .await
        .status,
        422
    );

    let off = post(
        &app,
        &format!("/api/tests/{test_id}/quarantine"),
        &human_headers(&app),
        json!({"quarantined": false}).to_string(),
    )
    .await;
    assert_eq!(off.json()["quarantined"], false);
    assert_eq!(off.json()["quarantined_at"], Value::Null);
    assert_eq!(off.json()["quarantine_reason"], Value::Null);
    assert_eq!(off.json()["quarantine_expires_at"], Value::Null);
    assert_eq!(
        post(
            &app,
            "/api/tests/9999/quarantine",
            &human_headers(&app),
            json!({"quarantined": true}).to_string(),
        )
        .await
        .status,
        404
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture proves the whole acknowledge contract in order"
)]
async fn acknowledge_sets_and_clears_one_test() {
    let db = TestDb::new().await.expect("a test database");
    let test_id = seed_detail(&db, None, None, "frontend").await;
    let app = token_app(&db);
    let url = format!("/api/tests/{test_id}/acknowledge");

    let on = post(
        &app,
        &url,
        &human_headers(&app),
        json!({"acknowledged": true, "reason": "known, fix in #12", "days": 7}).to_string(),
    )
    .await;
    assert_eq!(on.status, 200);
    assert_eq!(on.json()["acknowledge_reason"], "known, fix in #12");
    let until: DateTime<FixedOffset> =
        DateTime::parse_from_rfc3339(on.json()["acknowledged_until"].as_str().expect("an expiry"))
            .expect("the expiry is RFC 3339");
    let expected = Utc::now() + Duration::days(7);
    assert!((until.with_timezone(&Utc) - expected).abs() < Duration::minutes(5));

    // The stored row carries the decision, as the Test's history serves it.
    let stored = request_with_headers(
        &app.app,
        axum::http::Method::GET,
        &format!("/api/tests/{test_id}/history"),
        &[("X-API-Key", &app.token)],
    )
    .await
    .json();
    assert_eq!(stored["test"]["acknowledge_reason"], "known, fix in #12");
    assert_eq!(
        stored["test"]["acknowledged_until"],
        on.json()["acknowledged_until"]
    );

    for days in [0, 31] {
        let bad = post(
            &app,
            &url,
            &human_headers(&app),
            json!({"acknowledged": true, "days": days}).to_string(),
        )
        .await;
        assert_eq!(bad.status, 422);
        assert_eq!(bad.json()["detail"][0]["loc"], json!(["body", "days"]));
    }
    let missing = post(
        &app,
        &url,
        &human_headers(&app),
        json!({"acknowledged": true}).to_string(),
    )
    .await;
    assert_eq!(missing.status, 422);
    assert_eq!(missing.json()["detail"][0]["type"], "missing");
    assert_eq!(missing.json()["detail"][0]["loc"], json!(["body", "days"]));
    let long_reason = post(
        &app,
        &url,
        &human_headers(&app),
        json!({"acknowledged": true, "reason": "x".repeat(501), "days": 7}).to_string(),
    )
    .await;
    assert_eq!(long_reason.status, 422);
    assert_eq!(
        long_reason.json()["detail"][0]["loc"],
        json!(["body", "reason"])
    );

    // A rejected body never touched the stored acknowledgement.
    let stored = request_with_headers(
        &app.app,
        axum::http::Method::GET,
        &format!("/api/tests/{test_id}/history"),
        &[("X-API-Key", &app.token)],
    )
    .await
    .json();
    assert_eq!(stored["test"]["acknowledge_reason"], "known, fix in #12");
    assert_eq!(
        stored["test"]["acknowledged_until"],
        on.json()["acknowledged_until"]
    );

    // Acknowledging again without a reason clears the old one.
    let re_on = post(
        &app,
        &url,
        &human_headers(&app),
        json!({"acknowledged": true, "days": 7}).to_string(),
    )
    .await;
    assert_eq!(re_on.status, 200);
    assert_eq!(re_on.json()["acknowledge_reason"], Value::Null);

    let off = post(
        &app,
        &url,
        &human_headers(&app),
        json!({"acknowledged": false}).to_string(),
    )
    .await;
    assert_eq!(off.json()["acknowledged_until"], Value::Null);
    assert_eq!(off.json()["acknowledge_reason"], Value::Null);
    assert_eq!(
        post(
            &app,
            "/api/tests/999999/acknowledge",
            &human_headers(&app),
            json!({"acknowledged": true, "days": 7}).to_string(),
        )
        .await
        .status,
        404
    );
}

/// The Repo both "answered as it is stored" tests drive.
///
/// The written Test has one failing Execution that ran inside the impact window, so
/// the impact columns are non-zero on both sides of the comparison, and no Score
/// history, so the listing's `trend` is null exactly as a write's answer is. The
/// second Test carries a higher score, so the leaderboard sorts that one first and
/// an answer compared against the page's head would fail. Answers the written
/// Test's id.
async fn seed_answered_repo(db: &TestDb) -> i32 {
    let project = make_project()
        .repo("andrewthetechie/writers-app")
        .project("frontend")
        .create(db)
        .await;
    let written = make_test_case(&project)
        .name("renders")
        .classname("src/app.test.ts")
        .flakiness_score(0.6)
        .confirmed_flake_count(1)
        .failure_category("assertion")
        .create(db)
        .await;
    let failing = make_run(&project)
        .commit_sha("aaa111")
        .ci_run_id("1")
        .create(db)
        .await;
    make_execution(&written, &failing)
        .status("failed")
        .message("expected 3")
        .duration(4.0)
        .created_at(
            DateTime::parse_from_rfc3339("2026-10-19T12:00:00+00:00")
                .expect("an instant inside the impact window"),
        )
        .create(db)
        .await;
    make_test_case(&project)
        .name("loads")
        .classname("src/app.test.ts")
        .flakiness_score(0.9)
        .confirmed_flake_count(1)
        .create(db)
        .await;
    written.id
}

/// The page's entry for `test_id`, looked up by id because the fixture sorts
/// another Test ahead of it.
fn listed_test(page: &Value, test_id: i32) -> Value {
    let items = page
        .get("items")
        .and_then(|value| value.as_array())
        .expect("items is a list");
    assert_eq!(items.len(), 2, "the Repo lists both seeded Tests");
    let position = items
        .iter()
        .position(|item| item.get("id") == Some(&json!(test_id)))
        .expect("the written Test keeps listing after the write");
    assert_ne!(
        position, 0,
        "another Test sorts first, so the entry is not the page's head"
    );
    items
        .get(position)
        .expect("the position the lookup named")
        .clone()
}

#[tokio::test]
async fn an_acknowledged_test_is_answered_as_it_is_stored() {
    let db = TestDb::new().await.expect("a test database");
    let test_id = seed_answered_repo(&db).await;
    let app = app_at(
        &db,
        DateTime::parse_from_rfc3339("2026-10-20T09:00:00+00:00").expect("a fixed instant"),
    );

    let answer = post(
        &app,
        &format!("/api/tests/{test_id}/acknowledge"),
        &[],
        json!({"acknowledged": true, "days": 7, "reason": "owned"}).to_string(),
    )
    .await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    assert_eq!(answer.json()["acknowledge_reason"], "owned");
    // The fixture's teeth: the impact columns are non-zero and the listing's
    // `trend` is null, because the Test has no Score history — the one shape
    // difference a write's answer and a leaderboard row could have.
    assert_eq!(answer.json()["impacted_runs"], 1);
    assert_eq!(answer.json()["time_lost_seconds"], 4.0);
    assert_eq!(answer.json()["trend"], Value::Null);

    let reply = get(
        &app,
        "/api/tests?repo=andrewthetechie/writers-app&include_stable=true",
    )
    .await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    let page = reply.json();
    assert_eq!(
        answer.json(),
        listed_test(&page, test_id),
        "the write answers the row the leaderboard then serves"
    );
}

#[tokio::test]
async fn quarantine_takes_the_lax_boolean_and_404s_a_missing_test() {
    let db = TestDb::new().await.expect("a test database");
    let app = token_app(&db);
    for spelling in [
        json!("yes"),
        json!("on"),
        json!("1"),
        json!("TRUE"),
        json!("true"),
        json!("no"),
        json!("off"),
        json!("0"),
        json!("FALSE"),
        json!(1),
        json!(0),
        json!(true),
        json!(false),
        // The floats `1.0` and `0.0` are booleans, so the route
        // validated the body and answered for the missing Test rather than 422.
        json!(1.0),
        json!(0.0),
        json!(-0.0),
    ] {
        let reply = post(
            &app,
            "/api/tests/9999/quarantine",
            &human_headers(&app),
            json!({"quarantined": spelling}).to_string(),
        )
        .await;
        assert_eq!(reply.status, 404, "{spelling}");
        assert_eq!(reply.json(), json!({"detail": "Test not found"}));
    }
    // A spelling the reader refuses is still a 422, not a silent coercion, and the
    // kind is the documented one: a value of another JSON type is `bool_type`,
    // a number or string of the right type it could not read is `bool_parsing`.
    let refused: [(&str, Value, &str); 8] = [
        ("1.5", json!(1.5), "bool_type"),
        ("null", json!(null), "bool_type"),
        ("an array", json!([]), "bool_type"),
        ("an object", json!({}), "bool_type"),
        ("maybe", json!("maybe"), "bool_parsing"),
        ("an empty string", json!(""), "bool_parsing"),
        ("2", json!(2), "bool_parsing"),
        ("2.0", json!(2.0), "bool_parsing"),
    ];
    for (label, spelling, kind) in refused {
        let reply = post(
            &app,
            "/api/tests/9999/quarantine",
            &human_headers(&app),
            json!({"quarantined": spelling}).to_string(),
        )
        .await;
        assert_eq!(reply.status, 422, "{label}");
        assert_eq!(reply.json()["detail"][0]["type"], kind, "{label}");
        assert_eq!(
            reply.json()["detail"][0]["loc"],
            json!(["body", "quarantined"]),
            "{label}"
        );
    }
    // A missing Test is not reached with no body at all.
    let empty = post(&app, "/api/tests/9999/quarantine", &human_headers(&app), "").await;
    assert_eq!(empty.status, 422);
    assert_eq!(empty.json()["detail"][0]["type"], "missing");
}

#[tokio::test]
async fn a_quarantined_test_is_answered_as_it_is_stored() {
    let db = TestDb::new().await.expect("a test database");
    let test_id = seed_answered_repo(&db).await;
    let app = app_at(
        &db,
        DateTime::parse_from_rfc3339("2026-10-20T09:00:00+00:00").expect("a fixed instant"),
    );

    let answer = post(
        &app,
        &format!("/api/tests/{test_id}/quarantine"),
        &[],
        json!({"quarantined": true, "reason": "flaky network"}).to_string(),
    )
    .await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    assert_eq!(answer.json()["quarantined"], true);
    assert_eq!(answer.json()["quarantine_reason"], "flaky network");
    // The same fixture teeth as the acknowledge test: non-zero impact columns and a
    // null `trend` on both sides of the comparison.
    assert_eq!(answer.json()["impacted_runs"], 1);
    assert_eq!(answer.json()["trend"], Value::Null);

    let reply = get(
        &app,
        "/api/tests?repo=andrewthetechie/writers-app&include_stable=true",
    )
    .await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    let page = reply.json();
    assert_eq!(
        answer.json(),
        listed_test(&page, test_id),
        "the write answers the row the leaderboard then serves"
    );
}

/// Makes every Test row an `UPDATE` touches vanish at the end of that statement:
/// the delete an admin commits between a write and the row it reads back, landed
/// at the exact instant the write answers. The cascade clears the Test's Executions.
async fn vanish_each_updated_test(db: &TestDb) {
    for statement in [
        "CREATE FUNCTION drop_updated_test() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN DELETE FROM test_cases WHERE id = NEW.id; RETURN NULL; END; $$",
        "CREATE TRIGGER drop_updated_test AFTER UPDATE ON test_cases \
         FOR EACH ROW EXECUTE FUNCTION drop_updated_test()",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the vanish trigger installs");
    }
}

/// A row that vanishes after the write is the same answer as a row that was never
/// there: 404, and no shape served for a Test the database no longer holds. The
/// write is the first `UPDATE` the app runs, so the trigger goes in after the
/// fixture and before the request.
#[tokio::test]
async fn a_test_vanished_after_the_acknowledge_write_is_a_404() {
    let db = TestDb::new().await.expect("a test database");
    let test_id = seed_answered_repo(&db).await;
    let app = app_at(
        &db,
        DateTime::parse_from_rfc3339("2026-10-20T09:00:00+00:00").expect("a fixed instant"),
    );
    vanish_each_updated_test(&db).await;

    let answer = post(
        &app,
        &format!("/api/tests/{test_id}/acknowledge"),
        &[],
        json!({"acknowledged": true, "days": 7, "reason": "owned"}).to_string(),
    )
    .await;
    assert_eq!(answer.status, 404, "{}", answer.text());
    assert_eq!(answer.json(), json!({"detail": "Test not found"}));
    // The write itself stands: the delete it raced is committed, so the Test is
    // gone from the leaderboard rather than answered from a row nobody can read.
    let page = get(
        &app,
        "/api/tests?repo=andrewthetechie/writers-app&include_stable=true",
    )
    .await
    .json();
    assert_eq!(
        item_names(&page),
        ["loads"],
        "only the Test no write touched lists"
    );
}

#[tokio::test]
async fn a_test_vanished_after_the_quarantine_write_is_a_404() {
    let db = TestDb::new().await.expect("a test database");
    let test_id = seed_answered_repo(&db).await;
    let app = app_at(
        &db,
        DateTime::parse_from_rfc3339("2026-10-20T09:00:00+00:00").expect("a fixed instant"),
    );
    vanish_each_updated_test(&db).await;

    let answer = post(
        &app,
        &format!("/api/tests/{test_id}/quarantine"),
        &[],
        json!({"quarantined": true, "reason": "flaky network"}).to_string(),
    )
    .await;
    assert_eq!(answer.status, 404, "{}", answer.text());
    assert_eq!(answer.json(), json!({"detail": "Test not found"}));
    let page = get(
        &app,
        "/api/tests?repo=andrewthetechie/writers-app&include_stable=true",
    )
    .await
    .json();
    assert_eq!(item_names(&page), ["loads"], "the quarantined Test is gone");
}

#[tokio::test]
async fn a_quarantine_body_that_fails_while_it_is_read_answers_the_500() {
    // A client that goes away mid-body is not a size problem, so the extractor's
    // body-read arm answers the same 500 every other route gives it.
    let db = TestDb::new().await.expect("a test database");
    let app = token_app(&db);
    let stream = futures_util::stream::iter(vec![
        Ok(axum::body::Bytes::from_static(b"{\"quarantined\":")),
        Err(std::io::Error::other("the client went away")),
    ]);
    let request = axum::http::Request::builder()
        .method(axum::http::Method::POST)
        .uri("/api/tests/9999/quarantine")
        .header("cookie", &app.cookie)
        .header("origin", "http://localhost:5173")
        .header("host", "localhost:5173")
        .header("content-type", "application/json")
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

#[tokio::test]
async fn the_quarantine_list_rejects_unusable_names() {
    let db = TestDb::new().await.expect("a test database");
    let app = token_app(&db);
    let bad_repo = request_with_headers(
        &app,
        axum::http::Method::GET,
        "/api/quarantine?repo=not-a-repo",
        &[("X-API-Key", &app.token)],
    )
    .await;
    assert_eq!(bad_repo.status, 422);
    assert!(
        bad_repo.json()["detail"]
            .as_str()
            .expect("a detail")
            .contains("repo must look like 'owner/name' or 'group/subgroup/name', got")
    );
    let bad_project = request_with_headers(
        &app,
        axum::http::Method::GET,
        "/api/quarantine?repo=acme/app&project=Bad%20Name!",
        &[("X-API-Key", &app.token)],
    )
    .await;
    assert_eq!(bad_project.status, 422);
    assert!(
        bad_project.json()["detail"]
            .as_str()
            .expect("a detail")
            .starts_with("project must be 1-100 chars")
    );
}

#[tokio::test]
async fn score_history_is_embedded_oldest_first() {
    let db = TestDb::new().await.expect("a test database");
    let test_id = seed_detail(&db, Some("src/app.test.ts"), Some(12), "frontend").await;
    let test = seed_model(&db, test_id).await;
    for (days, score) in [(100, 0.9), (5, 0.5), (0, 0.2)] {
        make_test_score(&test, day(days), score).create(&db).await;
    }
    let body = get(&app(&db, &[]), &format!("/api/tests/{test_id}/history"))
        .await
        .json();
    let days: Vec<&str> = body["score_history"]
        .as_array()
        .expect("score history")
        .iter()
        .map(|point| point["day"].as_str().expect("a day"))
        .collect();
    assert_eq!(
        days,
        [
            day(5).format("%Y-%m-%d").to_string(),
            day(0).format("%Y-%m-%d").to_string()
        ]
    );
    assert_eq!(body["score_history"][0]["flakiness_score"], 0.5);
}

/// The stored Test row `id`, read back for a fixture that needs its columns.
async fn seed_model(db: &TestDb, id: i32) -> flakeradar_db::entities::test_cases::Model {
    use sea_orm::{ColumnTrait as _, EntityTrait as _, QueryFilter as _};
    flakeradar_db::entities::test_cases::Entity::find()
        .filter(flakeradar_db::entities::test_cases::Column::Id.eq(id))
        .one(db.connection())
        .await
        .expect("the read succeeds")
        .expect("the Test exists")
}

/// Fabro's own view of a Test, copied from `flakeradar.rs` and `scout/flakeradar.rs`.
///
/// Every field Fabro reads is here, with timestamps in the served spelling, so
/// a missing or reshaped field fails to deserialize.
#[derive(Debug, serde::Deserialize)]
struct FabroTest {
    id: i64,
    project: String,
    fingerprint: String,
    suite: String,
    classname: String,
    name: String,
    file: Option<String>,
    line: Option<i64>,
    flakiness_score: f64,
    tier: String,
    confirmed_flake_count: i64,
    failure_category: Option<String>,
    last_seen_at: String,
    quarantined: bool,
}

/// Fabro's view of one Execution in a Test's history.
#[derive(Debug, serde::Deserialize)]
struct FabroExecution {
    status: String,
    message: String,
    details: String,
    created_at: String,
    branch: String,
    ci_run_id: String,
}

/// Fabro's view of a Test's history.
#[derive(Debug, serde::Deserialize)]
struct FabroHistory {
    executions: Vec<FabroExecution>,
    last_failing_sha: Option<String>,
    last_failing_branch: Option<String>,
}

/// Whether `text` is a timestamp Fabro's `normalise_ts` accepts: a date and a
/// time, an optional fraction, then `Z` or `+00:00`.
fn fabro_accepts(text: &str) -> bool {
    let rest = match text.strip_suffix('Z') {
        Some(rest) => rest,
        None => match text.strip_suffix("+00:00") {
            Some(rest) => rest,
            None => return false,
        },
    };
    let (whole, fraction) = match rest.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (rest, None),
    };
    NaiveDateTime::parse_from_str(whole, "%Y-%m-%dT%H:%M:%S").is_ok()
        && fraction.is_none_or(|digits| {
            !digits.is_empty() && digits.chars().all(|digit| digit.is_ascii_digit())
        })
}

#[tokio::test]
async fn fabro_reads_every_field_of_the_test_reads() {
    let db = TestDb::new().await.expect("a test database");
    let test_id = seed_detail(&db, Some("src/app.test.ts"), Some(12), "frontend").await;
    let app = app(&db, &[]);
    let page = get(&app, "/api/tests").await.json();
    let items: Vec<FabroTest> =
        serde_json::from_value(page["items"].clone()).expect("Fabro's struct reads the page");
    assert!(!items.is_empty());
    for item in &items {
        assert_ne!(item.id, 0);
        assert_ne!(item.project, "");
        assert_ne!(item.fingerprint, "");
        assert_ne!(item.suite, "");
        assert_ne!(item.classname, "");
        assert_ne!(item.name, "");
        assert!(item.confirmed_flake_count >= 0);
        assert!(fabro_accepts(&item.last_seen_at), "{}", item.last_seen_at);
        let _ = (
            &item.file,
            item.line,
            item.flakiness_score,
            &item.failure_category,
            item.quarantined,
            &item.tier,
        );
    }

    let history: FabroHistory = serde_json::from_value(
        get(&app, &format!("/api/tests/{test_id}/history"))
            .await
            .json(),
    )
    .expect("Fabro's struct reads the history");
    assert!(!history.executions.is_empty());
    for execution in &history.executions {
        assert!(fabro_accepts(&execution.created_at));
        assert_ne!(execution.status, "");
        assert_ne!(execution.branch, "");
        let _ = (&execution.message, &execution.details, &execution.ci_run_id);
    }
    assert_eq!(history.last_failing_sha.as_deref(), Some("aaa111"));
    assert_eq!(history.last_failing_branch.as_deref(), Some("main"));
}

#[test]
fn fabro_rejects_a_timestamp_without_a_zone() {
    assert!(fabro_accepts("2026-01-02T03:04:05Z"));
    assert!(fabro_accepts("2026-01-02T03:04:05.000000Z"));
    assert!(fabro_accepts("2026-01-02T03:04:05+00:00"));
    assert!(!fabro_accepts("2026-01-02T03:04:05"));
    assert!(!fabro_accepts("2026-01-02T03:04:05."));
    assert!(!fabro_accepts("2026-01-02 03:04:05Z"));
    assert!(!fabro_accepts("2026-01-02T03:04:05+01:00"));
}

/// A LibreOffice-free sanity check that `request_with_headers` reaches a route
/// behind the token; the assertion is the 200 the list answers.
#[tokio::test]
async fn the_quarantine_route_needs_the_token_and_nothing_else() {
    let db = TestDb::new().await.expect("a test database");
    let app = token_app(&db);
    assert_eq!(get(&app, "/api/quarantine?repo=acme/app").await.status, 401);
    let reply = request_with_headers(
        &app,
        axum::http::Method::GET,
        "/api/quarantine?repo=acme/app",
        &[("X-API-Key", &app.token)],
    )
    .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json(), json!([]));
}

#[tokio::test]
async fn a_scope_that_fails_its_length_rule_is_a_422() {
    let db = TestDb::new().await.expect("a test database");
    let app = token_app(&db);
    let long_repo = "a".repeat(256);
    for path in [
        format!("/api/summary?repo={long_repo}"),
        format!("/api/tests?repo={long_repo}"),
        format!("/api/quarantine?repo={long_repo}"),
    ] {
        let reply = request_with_headers(
            &app,
            axum::http::Method::GET,
            &path,
            &[("X-API-Key", &app.token)],
        )
        .await;
        assert_eq!(reply.status, 422, "{path}");
        assert_eq!(reply.json()["detail"][0]["loc"], json!(["query", "repo"]));
    }
    let long_project = "b".repeat(101);
    let reply = request_with_headers(
        &app.app,
        axum::http::Method::GET,
        &format!("/api/summary?repo=acme/app&project={long_project}"),
        &[("X-API-Key", &app.token)],
    )
    .await;
    assert_eq!(reply.status, 422);
    assert_eq!(
        reply.json()["detail"][0]["loc"],
        json!(["query", "project"])
    );
    let long_file = "c".repeat(1025);
    let reply = request_with_headers(
        &app.app,
        axum::http::Method::GET,
        &format!("/api/tests?file={long_file}"),
        &[("X-API-Key", &app.token)],
    )
    .await;
    assert_eq!(reply.status, 422);
    assert_eq!(reply.json()["detail"][0]["loc"], json!(["query", "file"]));
}

/// One authenticated `GET /api/quarantine`, as the runner sends it.
async fn quarantine_get(app: &TokenApp, uri: &str) -> Reply {
    request_with_headers(
        &app.app,
        axum::http::Method::GET,
        uri,
        &[("X-API-Key", &app.token)],
    )
    .await
}

/// The names a quarantine listing answers, in the order it lists them.
fn quarantined_names(reply: &Reply) -> Vec<String> {
    reply
        .json()
        .as_array()
        .expect("the skip list is a list")
        .iter()
        .map(|item| item["name"].as_str().expect("a name").to_owned())
        .collect()
}

/// The quarantine door spells its own `default` Project, so an omitted, an empty
/// and a whitespace-only `?project=` all name that one Project — never the whole
/// Repo a scope with no Project would name, and never a 422.
#[tokio::test]
async fn the_quarantine_list_falls_back_to_the_default_project() {
    let db = TestDb::new().await.expect("a test database");
    let default = make_project().repo("acme/app").create(&db).await;
    let frontend = make_project()
        .repo("acme/app")
        .project("frontend")
        .create(&db)
        .await;
    make_test_case(&default)
        .name("renders")
        .quarantined()
        .create(&db)
        .await;
    make_test_case(&frontend)
        .name("uploads")
        .quarantined()
        .create(&db)
        .await;

    let app = token_app(&db);
    let omitted = quarantine_get(&app, "/api/quarantine?repo=acme/app").await;
    assert_eq!(omitted.status, 200);
    assert_eq!(
        quarantined_names(&omitted),
        ["renders"],
        "an omitted `?project=` means the `default` Project alone"
    );
    for suffix in ["project=", "project=%20%20"] {
        let path = format!("/api/quarantine?repo=acme/app&{suffix}");
        let reply = quarantine_get(&app, &path).await;
        assert_eq!(reply.status, 200, "a blank Project is not a 422: {path}");
        assert_eq!(
            reply.json(),
            omitted.json(),
            "a blank Project answers the omitted one's rows: {path}"
        );
    }
    assert_eq!(
        quarantined_names(
            &quarantine_get(&app, "/api/quarantine?repo=acme/app&project=frontend").await
        ),
        ["uploads"],
        "naming the other Project narrows the list, so the fallback really is one Project"
    );
}

#[tokio::test]
async fn a_failed_read_query_answers_the_plain_text_500() {
    let db = TestDb::new().await.expect("a test database");
    db.connection()
        .execute_unprepared("DROP TABLE test_cases CASCADE")
        .await
        .expect("the table is dropped");
    let reply = get(&app(&db, &[]), "/api/tests").await;
    assert_eq!(reply.status, 500);
    assert_eq!(reply.text(), "Internal Server Error");
    assert_eq!(
        reply.header("content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
    let missing = get(&app(&db, &[]), "/api/tests/1/history").await;
    assert_eq!(missing.status, 500);
}
