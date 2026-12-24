//! What the real consumers send and read, on the payloads they send.
//!
//! `frontend/` is covered by its own suite and the MCP tools by the `mcp`
//! scenario. What is left is the two CI integrations nobody's tests own: the
//! writers-app pipeline (a raw `curl` upload from `actions/report/report.sh`
//! and the JSON body of `samples/flakeradar-jobs.yml`) and Fabro, which reads
//! the leaderboard, a Test's history and one CI run's failures to decide
//! whether a flaky Test blocks a merge. Both payloads are copied from the
//! committed files rather than invented, so a renamed query parameter or
//! response field fails here. `samples/quarantine/`'s fixtures are held to the
//! shape `GET /api/quarantine` answers, so an example response a consumer
//! documents cannot drift from the endpoint.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a consumer test that cannot send its payload or read the answer has failed"
)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request};
use chrono::NaiveDateTime;
use flakeradar_core::auth::AccessLevel;
use flakeradar_core::dto::QuarantineItem;
use flakeradar_db::processing::ProcessingSettings;
use flakeradar_test_support::{
    Reply, TestDb, app, make_project, make_test_case, request_with_headers, sign_in,
};

use serde::Deserialize;
use serde_json::{Value, json};

/// The settings a consumer test runs with.
fn settings_pairs() -> Vec<(&'static str, &'static str)> {
    vec![("FLAKERADAR_WEBHOOK_URLS", "")]
}

/// A GET as an all-Repos read caller.
async fn get_as(app: &Router, token: &str, uri: &str) -> Reply {
    request_with_headers(app, Method::GET, uri, &[("x-api-key", token)]).await
}

/// A pytest JUnit report, shaped as writers-app's `backend` suite writes it.
///
/// `junit_family=xunit1` puts the file and the line on each `<testcase>`, and
/// the paths are relative to the Project root, which the upload names as
/// `backend`. Each case is its name and whether it failed.
fn writers_app_junit(cases: &[(&str, bool)]) -> String {
    use std::fmt::Write as _;
    let mut testcases = String::new();
    for (name, failing) in cases {
        if *failing {
            let _ = writeln!(
                testcases,
                r#"    <testcase classname="tests.test_writers" name="{name}" file="tests/test_writers.py" line="40" time="1.381">
      <failure message="AssertionError: expected 3, got 4">AssertionError</failure>
    </testcase>"#
            );
        } else {
            let _ = writeln!(
                testcases,
                r#"    <testcase classname="tests.test_writers" name="{name}" file="tests/test_writers.py" line="12" time="0.031"/>"#
            );
        }
    }
    let failures = cases.iter().filter(|(_, failing)| *failing).count();
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<testsuites>
  <testsuite name="pytest" errors="0" failures="{failures}" skipped="0" tests="{}" time="1.412">
{testcases}  </testsuite>
</testsuites>
"#,
        cases.len()
    )
}

/// Sends one request and returns its status and JSON body.
async fn send(app: &Router, request: Request<Body>) -> (u16, Value) {
    let reply = flakeradar_test_support::send(app, request).await;
    (reply.status.as_u16(), reply.json())
}

/// Uploads one JUnit report the way `actions/report/report.sh` does.
///
/// The script builds the query string with `jq` and posts the file's bytes with
/// `Content-Type: application/xml`; the query parameters here are its list, in
/// its order, with the values a writers-app run computes.
async fn upload_as_the_report_action(
    app: &Router,
    token: &str,
    repo: &str,
    commit_sha: &str,
    ci_run_id: &str,
    junit: &str,
) -> u64 {
    let query = format!(
        "repo={repo}&commit_sha={commit_sha}&branch=main&project=backend&ci_run_id={ci_run_id}&\
         ci_run_attempt=1&ci_job_id=8812&pipeline=.github%2Fworkflows%2Fci.yml&\
         default_branch=main&root=backend&line_base=0&forge_kind=github&\
         forge_address=https%3A%2F%2Fgithub.com"
    );
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/ingest?{query}"))
        .header("x-api-key", token)
        .header("content-type", "application/xml")
        .body(Body::from(junit.to_owned()))
        .expect("the upload request builds");
    let (status, body) = send(app, request).await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(body.get("status"), Some(&json!("pending")), "{body}");
    assert_eq!(body.get("duplicate"), Some(&json!(false)), "{body}");
    body.get("report_id")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("the answer carries a report_id: {body}"))
}

/// Drains the queue the way the worker does.
async fn process_all(db: &TestDb) {
    let settings = ProcessingSettings::default();
    while flakeradar_db::processing::process_next(db.connection(), &settings)
        .await
        .expect("processing a queued Report succeeds")
        .is_some()
    {}
}

#[tokio::test]
async fn the_writers_app_curl_upload_reaches_a_processed_run() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &settings_pairs());
    let token = sign_in(&db, AccessLevel::Write, None).token;
    let report_id = upload_as_the_report_action(
        &app,
        &token,
        "andrewthetechie/writers-app",
        "4f2c1d9",
        "42001",
        &writers_app_junit(&[
            ("test_a_writer_keeps_its_name", false),
            ("test_a_writer_rejects_a_duplicate_slug", true),
        ]),
    )
    .await;
    process_all(&db).await;

    let report = get_as(&app, &token, &format!("/api/reports/{report_id}")).await;
    assert_eq!(report.status, 200);
    let report = report.json();
    assert_eq!(report["status"], "processed");
    assert_eq!(report["repo"], "andrewthetechie/writers-app");
    assert_eq!(report["project"], "backend");
    // The script sends pytest's 0-based lines, and the upload says so.
    assert_eq!(report["commit_sha"], "4f2c1d9");
    assert_eq!(report["branch"], "main");
    assert_eq!(report["ci_run_id"], "42001");
    assert!(report["run_id"].as_i64().is_some());
    assert_eq!(report["counts"]["passed"], 1);
    assert_eq!(report["counts"]["failed"], 1);

    // The dashboard, the summary action and Fabro read the Tests this Run
    // produced, so the upload's Project root, Pipeline and metadata must be
    // visible there.
    let page = get_as(
        &app,
        &token,
        "/api/tests?repo=andrewthetechie%2Fwriters-app&include_stable=true",
    )
    .await;
    assert_eq!(page.status, 200);
    let page = page.json();
    let items = page["items"]
        .as_array()
        .unwrap_or_else(|| panic!("the leaderboard has items: {page}"));
    assert_eq!(items.len(), 2, "{page}");
    let failing = items
        .iter()
        .find(|item| item["name"] == "test_a_writer_rejects_a_duplicate_slug")
        .unwrap_or_else(|| panic!("the failing Test is listed: {page}"));
    assert_eq!(failing["project"], "backend");
    assert_eq!(failing["suite"], "pytest");
    assert_eq!(failing["classname"], "tests.test_writers");
    // The location is relative to the Project root the upload named.
    assert_eq!(failing["file"], "tests/test_writers.py");
    // pytest's xunit1 lines are 0-based, and the upload says `line_base=0`, so
    // the runner's line 40 is the file's line 41.
    assert_eq!(failing["line"], 41);
    assert_eq!(failing["tier"], "stable");
    assert_eq!(failing["failure_category"], "assertion");
    let failing_id = failing["id"].as_i64().expect("a Test id");
    let history = get_as(&app, &token, &format!("/api/tests/{failing_id}/history"))
        .await
        .json();
    assert_eq!(
        history["location"]["url"],
        json!(
            "https://github.com/andrewthetechie/writers-app/blob/4f2c1d9/backend/tests/test_writers.py#L41"
        ),
        "the upload Forge from the report action gives a source link"
    );
}

/// The body `samples/flakeradar-jobs.yml` posts, for one attempt of one CI run.
fn jobs_payload(commit_sha: &str, ci_run_id: &str) -> Value {
    json!({
        "repo": "andrewthetechie/writers-app",
        "provider": "github",
        "pipeline": ".github/workflows/ci.yml",
        "commit_sha": commit_sha,
        "branch": "main",
        "default_branch": "main",
        "ci_run_id": ci_run_id,
        "ci_run_attempt": 1,
        "jobs": [
            {
                "ci_job_id": "8812",
                "name": "test (ubuntu, 3.12)",
                "status": "failed",
                "url": "https://github.com/andrewthetechie/writers-app/actions/runs/42002/job/8812",
                "runner_name": "GitHub Actions 2",
                "runner_labels": ["ubuntu-latest"],
                "started_at": "2026-01-02T03:04:05Z",
                "completed_at": "2026-01-02T03:09:05Z",
                "summary": false
            },
            {
                "ci_job_id": "8813",
                "name": "alls-green",
                "status": "failed",
                "url": "",
                "runner_name": "",
                "runner_labels": [],
                "started_at": null,
                "completed_at": null,
                "summary": true
            }
        ]
    })
}

#[tokio::test]
async fn the_writers_app_jobs_upload_lands_as_job_executions() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &settings_pairs());
    let token = sign_in(&db, AccessLevel::Write, None).token;
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/ingest/pipeline")
        .header("x-api-key", &token)
        .header("content-type", "application/json")
        .body(Body::from(jobs_payload("4f2c1d9", "42002").to_string()))
        .expect("the jobs upload builds");
    let (status, body) = send(&app, request).await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(body.get("status"), Some(&json!("pending")), "{body}");
    process_all(&db).await;

    let page = get_as(
        &app,
        &token,
        "/api/jobs?repo=andrewthetechie%2Fwriters-app&include_stable=true",
    )
    .await;
    assert_eq!(page.status, 200);
    let page = page.json();
    let items = page["items"]
        .as_array()
        .unwrap_or_else(|| panic!("the Job leaderboard has items: {page}"));
    assert_eq!(items.len(), 2, "{page}");
    let job = items
        .iter()
        .find(|item| item["name"] == "test (ubuntu, 3.12)")
        .unwrap_or_else(|| panic!("the failing Job is listed: {page}"));
    assert_eq!(job["pipeline"], ".github/workflows/ci.yml");
    assert_eq!(job["last_status"], "failed");
    // No Report named this Job's Tests, so the failure is unexplained and is
    // the one that counts against its Flakiness score.
    let history = get_as(&app, &token, &format!("/api/jobs/{}/history", job["id"])).await;
    assert_eq!(history.status, 200);
    let history = history.json();
    assert_eq!(history["unexplained_failures"], 1, "{history}");
    assert_eq!(history["explained_failures"], 0, "{history}");
    assert_eq!(history["executions"][0]["outcome"], "failed", "{history}");
    let summary = items
        .iter()
        .find(|item| item["name"] == "alls-green")
        .unwrap_or_else(|| panic!("the Summary Job is listed: {page}"));
    assert_eq!(summary["summary"], true);
    // A failed Summary Job is explained by the failed non-summary Job in the
    // same CI run attempt, so it does not count against its own score.
    let history = get_as(
        &app,
        &token,
        &format!("/api/jobs/{}/history", summary["id"]),
    )
    .await;
    let history = history.json();
    assert_eq!(history["unexplained_failures"], 0, "{history}");
    assert_eq!(history["explained_failures"], 1, "{history}");
    assert_eq!(
        history["executions"][0]["outcome"], "explained",
        "{history}"
    );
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

/// Fabro's own view of a Test, copied from `flakeradar.rs` and `scout/flakeradar.rs`.
#[derive(Debug, Deserialize)]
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
#[derive(Debug, Deserialize)]
struct FabroExecution {
    status: String,
    message: String,
    details: String,
    created_at: String,
    branch: String,
    ci_run_id: String,
}

/// Fabro's view of a Test's history.
#[derive(Debug, Deserialize)]
struct FabroHistory {
    executions: Vec<FabroExecution>,
    last_failing_sha: Option<String>,
    last_failing_branch: Option<String>,
}

/// Fabro's view of one CI run's failures, as `scout/flakeradar.rs` reads it.
#[derive(Debug, Deserialize)]
struct FabroFailures {
    reports: FabroReportCounts,
    truncated: bool,
    failures: Vec<FabroFailure>,
    failed_jobs: Vec<FabroFailedJob>,
}

/// The Report counts Fabro polls for.
#[derive(Debug, Deserialize)]
struct FabroReportCounts {
    pending: i64,
    failed: i64,
}

/// One failed Test in a CI run.
#[derive(Debug, Deserialize)]
struct FabroFailure {
    name: String,
    project: String,
    ci_job_id: String,
    status: String,
    tier: String,
    flakiness_score: f64,
    confirmed_flake_count: i64,
    failure_category: Option<String>,
    message: String,
    issue: Option<Value>,
}

/// One failed Job in a CI run.
#[derive(Debug, Deserialize)]
struct FabroFailedJob {
    ci_job_id: String,
    outcome: String,
    job_id: i64,
}

#[tokio::test]
async fn fabro_reads_every_field_of_the_test_reads_through_the_writers_app_payloads() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &settings_pairs());
    let token = sign_in(&db, AccessLevel::Write, None).token;
    // The same commit twice: the Test passes in the first Report and fails in
    // the second, which is a Proven flake and puts it in the flaky tier.
    upload_as_the_report_action(
        &app,
        &token,
        "andrewthetechie/writers-app",
        "4f2c1d9",
        "42001",
        &writers_app_junit(&[
            ("test_a_writer_keeps_its_name", false),
            ("test_a_writer_rejects_a_duplicate_slug", false),
        ]),
    )
    .await;
    let failing_id = upload_as_the_report_action(
        &app,
        &token,
        "andrewthetechie/writers-app",
        "4f2c1d9",
        "42002",
        &writers_app_junit(&[
            ("test_a_writer_keeps_its_name", true),
            ("test_a_writer_rejects_a_duplicate_slug", false),
        ]),
    )
    .await;
    process_all(&db).await;
    assert_eq!(
        get_as(&app, &token, &format!("/api/reports/{failing_id}"))
            .await
            .json()["status"],
        "processed"
    );

    let page = get_as(&app, &token, "/api/tests?include_stable=true")
        .await
        .json();
    let items: Vec<FabroTest> =
        serde_json::from_value(page["items"].clone()).expect("Fabro's struct reads the page");
    assert_eq!(items.len(), 2, "{page}");
    for item in &items {
        assert!(item.id > 0);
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
    let flaked = items
        .iter()
        .find(|item| item.name == "test_a_writer_keeps_its_name")
        .unwrap_or_else(|| panic!("the Test that flipped is listed"));
    assert_eq!(flaked.confirmed_flake_count, 1);
    assert_eq!(flaked.tier, "flaky");
    assert!(flaked.flakiness_score > 0.0);

    let history: FabroHistory = serde_json::from_value(
        get_as(&app, &token, &format!("/api/tests/{}/history", flaked.id))
            .await
            .json(),
    )
    .expect("Fabro's struct reads the history");
    assert_eq!(history.executions.len(), 2, "{history:?}");
    for execution in &history.executions {
        assert!(
            fabro_accepts(&execution.created_at),
            "{}",
            execution.created_at
        );
        assert_ne!(execution.status, "");
        assert_ne!(execution.branch, "");
        let _ = (&execution.message, &execution.details, &execution.ci_run_id);
    }
    assert_eq!(history.last_failing_sha.as_deref(), Some("4f2c1d9"));
    assert_eq!(history.last_failing_branch.as_deref(), Some("main"));
}

#[tokio::test]
async fn fabro_reads_a_ci_runs_failures_through_the_writers_app_payloads() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &settings_pairs());
    let token = sign_in(&db, AccessLevel::Write, None).token;
    // The same commit passes first and then fails, so the CI run's failure is a
    // Test FlakeRadar already knows as flaky: the case that decides a merge.
    upload_as_the_report_action(
        &app,
        &token,
        "andrewthetechie/writers-app",
        "4f2c1d9",
        "42001",
        &writers_app_junit(&[("test_a_writer_keeps_its_name", false)]),
    )
    .await;
    let failing_id = upload_as_the_report_action(
        &app,
        &token,
        "andrewthetechie/writers-app",
        "4f2c1d9",
        "42002",
        &writers_app_junit(&[("test_a_writer_keeps_its_name", true)]),
    )
    .await;
    process_all(&db).await;
    assert_eq!(
        get_as(&app, &token, &format!("/api/reports/{failing_id}"))
            .await
            .json()["status"],
        "processed"
    );

    let failures: FabroFailures = serde_json::from_value(
        get_as(
            &app,
            &token,
            "/api/ci-runs/42002/failures?repo=andrewthetechie%2Fwriters-app",
        )
        .await
        .json(),
    )
    .expect("Fabro's struct reads the failures");
    assert_eq!(failures.reports.pending, 0);
    assert_eq!(failures.reports.failed, 0);
    assert!(!failures.truncated);
    assert_eq!(failures.failures.len(), 1, "{failures:?}");
    let failure = &failures.failures[0];
    assert_eq!(failure.name, "test_a_writer_keeps_its_name");
    assert_eq!(failure.project, "backend");
    assert_eq!(failure.ci_job_id, "8812");
    assert_eq!(failure.status, "failed");
    assert_eq!(failure.tier, "flaky");
    assert_eq!(failure.confirmed_flake_count, 1);
    assert_eq!(failure.failure_category.as_deref(), Some("assertion"));
    assert!(failure.message.starts_with("AssertionError"));
    assert_eq!(failure.issue, None);
    assert!(failure.flakiness_score >= 0.0);
    for job in &failures.failed_jobs {
        assert_ne!(job.ci_job_id, "");
        assert_ne!(job.outcome, "");
        assert!(job.job_id > 0);
    }
    assert!(failures.failed_jobs.is_empty(), "{failures:?}");
}

#[test]
fn fabro_rejects_a_timestamp_without_a_zone() {
    assert!(fabro_accepts("2026-01-02T03:04:05Z"));
    assert!(fabro_accepts("2026-01-02T03:04:05.000000Z"));
    assert!(fabro_accepts("2026-01-02T03:04:05+00:00"));
    assert!(!fabro_accepts("2026-01-02T03:04:05"));
    assert!(!fabro_accepts("2026-01-02T03:04:05."));
}

/// The workspace root: the nearest ancestor of this crate's manifest that holds
/// `Cargo.toml` and `crates/`.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|directory| {
            directory.join("Cargo.toml").is_file() && directory.join("crates").is_dir()
        })
        .expect("the workspace root holds Cargo.toml and crates/")
        .to_path_buf()
}

/// Every `quarantine.json` under `samples/quarantine/`, with its path from the root.
///
/// The walk skips `node_modules` and `target`, which a sample's own build may
/// leave behind, and takes only files named exactly `quarantine.json`.
fn quarantine_fixtures() -> Vec<(String, String)> {
    let root = workspace_root();
    let mut found = Vec::new();
    let mut pending = vec![root.join("samples").join("quarantine")];
    while let Some(directory) = pending.pop() {
        if !directory.is_dir() {
            continue;
        }
        for entry in std::fs::read_dir(&directory)
            .unwrap_or_else(|error| panic!("reading {}: {error}", directory.display()))
        {
            let path = entry.expect("a directory entry").path();
            let name = path.file_name().and_then(|name| name.to_str());
            if path.is_dir() {
                if name != Some("node_modules") && name != Some("target") {
                    pending.push(path);
                }
            } else if name == Some("quarantine.json") {
                let text = std::fs::read_to_string(&path)
                    .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()));
                let name = path
                    .strip_prefix(&root)
                    .expect("the file sits under the workspace root")
                    .to_string_lossy()
                    .into_owned();
                found.push((name, text));
            }
        }
    }
    found.sort();
    found
}

#[tokio::test]
async fn every_quarantine_sample_fixture_has_the_keys_the_endpoint_answers() {
    let db = TestDb::new().await.expect("a test database");
    let app = app(&db, &settings_pairs());
    let token = sign_in(&db, AccessLevel::Read, None).token;
    let project = make_project()
        .repo("acme/app")
        .project("default")
        .create(&db)
        .await;
    make_test_case(&project)
        .name("renders")
        .quarantined()
        .create(&db)
        .await;

    let reply = request_with_headers(
        &app,
        Method::GET,
        "/api/quarantine?repo=acme/app",
        &[("X-API-Key", &token)],
    )
    .await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    let items = reply.json();
    let items = items
        .as_array()
        .unwrap_or_else(|| panic!("the answer is an array: {items}"));
    assert_eq!(items.len(), 1, "{items:?}");
    let keys: BTreeSet<String> = items[0]
        .as_object()
        .unwrap_or_else(|| panic!("the item is an object: {}", items[0]))
        .keys()
        .cloned()
        .collect();

    let fixtures = quarantine_fixtures();
    assert!(
        !fixtures.is_empty(),
        "samples/quarantine/ holds at least one quarantine.json"
    );
    for (file, text) in &fixtures {
        let fixture: Value =
            serde_json::from_str(text).unwrap_or_else(|error| panic!("parsing {file}: {error}"));
        let items = fixture
            .as_array()
            .unwrap_or_else(|| panic!("{file} is a JSON array"));
        assert!(!items.is_empty(), "{file} is a non-empty array");
        for (index, item) in items.iter().enumerate() {
            assert_fixture_item(file, index, item, &keys);
        }
    }
}

/// Checks one fixture item against every rule `samples/quarantine/README.md` sets.
///
/// The item is read as the endpoint's own [`QuarantineItem`], so a `fingerprint`,
/// `line` or timestamp the server would refuse fails here rather than in a
/// consumer's build. The two rules the type cannot state are checked on top: the
/// name is not empty, and the fingerprint ends in the item's 1-based index.
fn assert_fixture_item(file: &str, index: usize, item: &Value, keys: &BTreeSet<String>) {
    let object = item
        .as_object()
        .unwrap_or_else(|| panic!("{file} item {index} is an object"));
    let found: BTreeSet<String> = object.keys().cloned().collect();
    assert_eq!(
        found, *keys,
        "{file} item {index} has the keys the endpoint answers"
    );

    let parsed: QuarantineItem = serde_json::from_value(item.clone())
        .unwrap_or_else(|error| panic!("{file} item {index} is the server's item: {error}"));
    assert!(
        !parsed.name.is_empty(),
        "{file} item {index} has a non-empty name"
    );
    let ordinal = index + 1;
    assert!(
        parsed.fingerprint.as_str().ends_with(&ordinal.to_string()),
        "{file} item {index} has a fingerprint ending in {ordinal}: {}",
        parsed.fingerprint
    );

    // Round-tripping the item the way the endpoint writes it proves the timestamps
    // are in the one form the server produces, not merely parseable.
    let written = serde_json::to_value(&parsed).expect("a quarantine item serializes");
    for field in ["quarantined_at", "expires_at"] {
        let fixture_value = object
            .get(field)
            .unwrap_or_else(|| panic!("{file} item {index} has {field}"));
        assert_eq!(
            written.get(field),
            Some(fixture_value),
            "{file} item {index} writes {field} the way the server does"
        );
    }
}
