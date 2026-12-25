//! Denied by-id reads and writes move the Repo lookup and Audit entry to a
//! bounded background path, and known Caller refusals share the same limit.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or an answer is not what it should be"
)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderValue, Method, Request, StatusCode};
use chrono::{DateTime, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_db::auth::{self as db_auth, NewToken};
use flakeradar_test_support::{
    FixedClock, MCP_PROTOCOL, MCP_PUBLIC_URL, Reply, TestDb, make_job, make_pipeline, make_project,
    make_report, make_test_case, mcp_meta, mcp_sign_in, request_with_headers, send, settings,
    sign_in, wait_until,
};
use sea_orm::{ConnectionTrait as _, TransactionTrait as _};
use serde_json::{Value, json};
use tokio::task::JoinSet;

fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant")
}

fn app_with(db: &TestDb, pairs: &[(&str, &str)]) -> Router {
    let state = AppState::new(db.connection().clone(), Arc::new(settings(pairs)))
        .expect("the app state builds")
        .with_clock(Arc::new(FixedClock::new(instant())));
    build_app(state)
}

async fn count(db: &TestDb, from: &str) -> i64 {
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!("SELECT count(*) AS total FROM {from}"),
        ))
        .await
        .expect("the count runs")
        .expect("one row");
    row.try_get("", "total").expect("a total")
}

async fn wait_for_locked_query(db: &TestDb, what: &str) {
    let db_ref = db;
    wait_until(what, || async move {
        let row = db_ref
            .connection()
            .query_one_raw(sea_orm::Statement::from_string(
                sea_orm::DbBackend::Postgres,
                "SELECT count(*) AS total FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'"
                    .to_owned(),
            ))
            .await
            .expect("the wait query runs")
            .expect("one row");
        let waiting: i64 = row.try_get("", "total").expect("a total");
        waiting > 0
    })
    .await;
}

async fn refuse_audit_inserts_for(db: &TestDb, ip: &str) {
    db.connection()
        .execute_unprepared(&format!(
            "CREATE SEQUENCE refused_inserts; \
             CREATE FUNCTION refuse_audit() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN PERFORM nextval('refused_inserts'); \
             RAISE EXCEPTION 'no audit' USING ERRCODE = 'P0001'; END; $$; \
             CREATE TRIGGER refuse_audit BEFORE INSERT ON audit_events \
             FOR EACH ROW WHEN (NEW.ip = '{ip}') EXECUTE FUNCTION refuse_audit();"
        ))
        .await
        .expect("the trigger installs");
}

async fn refused_inserts(db: &TestDb) -> i64 {
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT last_value::bigint AS total FROM refused_inserts".to_owned(),
        ))
        .await
        .expect("the sequence reads")
        .expect("one row");
    row.try_get("", "total").expect("a total")
}

async fn flush_live_audit(app: &Router, db: &TestDb) {
    let admin = sign_in(db, AccessLevel::Admin, None);
    let reply = request_with_headers(
        app,
        Method::GET,
        "/api/admin/audit",
        &[("cookie", &admin.cookie)],
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "the Audit list answers");
}

fn request_from(
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
    peer: &str,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = match body {
        Some(text) => {
            builder = builder.header("content-type", "application/json");
            Body::from(text)
        }
        None => Body::empty(),
    };
    let mut request = builder.body(body).expect("the request builds");
    let peer: SocketAddr = peer.parse().expect("an address");
    let _ = request.extensions_mut().insert(ConnectInfo(peer));
    request
}

async fn send_from(
    app: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
    peer: &str,
) -> Reply {
    send(app, request_from(method, uri, headers, body, peer)).await
}

async fn get_from(app: &Router, uri: &str, headers: &[(&str, &str)], peer: &str) -> Reply {
    send_from(app, Method::GET, uri, headers, None, peer).await
}

async fn mcp_from_peer(
    app: &Router,
    token: &str,
    name: &str,
    arguments: Value,
    peer: &str,
) -> Reply {
    let params = json!({"name": name, "arguments": arguments, "_meta": mcp_meta()});
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
    let authorization = format!("Bearer {token}");
    let mut request = Request::builder()
        .method(Method::POST)
        .uri("/mcp/")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", MCP_PROTOCOL)
        .header("authorization", authorization)
        .header("mcp-method", "tools/call")
        .header("mcp-name", name)
        .body(Body::from(body.to_string()))
        .expect("the request builds");
    let peer: SocketAddr = peer.parse().expect("an address");
    let _ = request.extensions_mut().insert(ConnectInfo(peer));
    send(app, request).await
}

struct Outside {
    db: TestDb,
    app: Router,
    test_id: i64,
    job_id: i64,
    report_id: i64,
}

async fn outside() -> Outside {
    let db = TestDb::new().await.expect("a test database");
    let one = make_project()
        .repo("acme/one")
        .project("default")
        .create(&db)
        .await;
    let two = make_project()
        .repo("acme/two")
        .project("default")
        .create(&db)
        .await;
    let _ = make_test_case(&one).name("one").create(&db).await;
    let test = make_test_case(&two).name("outside").create(&db).await;
    let pipeline = make_pipeline()
        .repo("acme/two")
        .name("ci")
        .create(&db)
        .await;
    let job = make_job(&pipeline).name("outside_job").create(&db).await;
    let report = make_report(&two, two.repo_id)
        .commit_sha("outside")
        .status("failed")
        .create(&db)
        .await;
    let app = app_with(
        &db,
        &[
            ("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL),
            ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1"),
        ],
    );
    Outside {
        db,
        app,
        test_id: i64::from(test.id),
        job_id: i64::from(job.id),
        report_id: i64::from(report.id),
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture drives every by-id read route, the MCP tools and the limit"
)]
async fn out_of_scope_reads_by_id_leave_one_denial_and_missing_leave_none() {
    let site = outside().await;
    let db = &site.db;
    let app = &site.app;
    let admin = sign_in(db, AccessLevel::Admin, None);

    // One entry for twenty probes by one Caller and address, with the rest counted.
    let reader = sign_in(db, AccessLevel::Read, Some(&["acme/one"]));
    let peer = "192.0.2.10:4000";
    for _ in 0..20 {
        let reply = get_from(
            app,
            &format!("/api/tests/{}/history", site.test_id),
            &[("x-api-key", &reader.token)],
            peer,
        )
        .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }
    let entry = format!(
        "audit_events WHERE action = 'read.tests' AND outcome = 'denied' \
         AND repo = 'acme/two' AND target = 'test:{}' AND ip = '192.0.2.10' \
         AND caller_kind = 'api_token' AND caller_name <> ''",
        site.test_id
    );
    let db_ref = &site.db;
    let entry_ref = entry.clone();
    wait_until("the outside-Scope Test read is audited", || {
        let entry = entry_ref.clone();
        async move { count(db_ref, &entry).await == 1 }
    })
    .await;
    let _ = request_with_headers(
        app,
        Method::GET,
        "/api/admin/audit",
        &[("cookie", &admin.cookie)],
    )
    .await;
    let suppressed = format!("{entry} AND detail->>'suppressed' = '19'");
    let db_ref = &site.db;
    wait_until("the limit counts the other nineteen Test reads", || {
        let suppressed = suppressed.clone();
        async move { count(db_ref, &suppressed).await == 1 }
    })
    .await;

    // A missing id leaves no entry and does not stop a later real miss.
    let missing_reader = sign_in(db, AccessLevel::Read, Some(&["acme/one"]));
    let missing_headers = [("x-api-key", missing_reader.token.as_str())];
    let missing_peer = "192.0.2.11:4000";
    let lock = db.connection().begin().await.expect("a transaction");
    let _ = lock
        .execute_unprepared("LOCK TABLE audit_events IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the lock");
    let blocker = "192.0.2.16:4000";
    let reply = get_from(
        app,
        &format!("/api/tests/{}/history", site.test_id),
        &missing_headers,
        blocker,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    wait_for_locked_query(db, "the worker waits on the Audit log").await;
    let reply = get_from(
        app,
        "/api/tests/999999/history",
        &missing_headers,
        missing_peer,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    for _ in 0..2 {
        let reply = get_from(
            app,
            &format!("/api/tests/{}/history", site.test_id),
            &missing_headers,
            missing_peer,
        )
        .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }
    lock.rollback().await.expect("unlocked");
    let existing = format!(
        "audit_events WHERE action = 'read.tests' AND outcome = 'denied' \
         AND target = 'test:{}' AND ip = '192.0.2.11'",
        site.test_id
    );
    let db_ref = &site.db;
    wait_until("the later real miss is audited", || {
        let existing = existing.clone();
        async move { count(db_ref, &existing).await == 1 }
    })
    .await;
    flush_live_audit(app, db).await;
    let db_ref = &site.db;
    wait_until(
        "the later miss's entry carries its suppressed count",
        || {
            let suppressed = format!("{existing} AND detail->>'suppressed' = '1'");
            async move { count(db_ref, &suppressed).await == 1 }
        },
    )
    .await;
    assert_eq!(
        count(
            db,
            "audit_events WHERE target = 'test:999999' AND outcome = 'denied'"
        )
        .await,
        0
    );

    // Job and Report reads by id leave their entries too.
    let job_reader = sign_in(db, AccessLevel::Read, Some(&["acme/one"]));
    let reply = get_from(
        app,
        &format!("/api/jobs/{}/history", site.job_id),
        &[("x-api-key", &job_reader.token)],
        "192.0.2.12:4000",
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let job_entry = format!(
        "audit_events WHERE action = 'read.jobs' AND outcome = 'denied' \
         AND repo = 'acme/two' AND target = 'job:{}' AND ip = '192.0.2.12'",
        site.job_id
    );
    let db_ref = &site.db;
    wait_until("the outside-Scope Job read is audited", || {
        let job_entry = job_entry.clone();
        async move { count(db_ref, &job_entry).await == 1 }
    })
    .await;

    let report_reader = sign_in(db, AccessLevel::Read, Some(&["acme/one"]));
    let reply = get_from(
        app,
        &format!("/api/reports/{}", site.report_id),
        &[("x-api-key", &report_reader.token)],
        "192.0.2.13:4000",
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let report_entry = format!(
        "audit_events WHERE action = 'read.reports' AND outcome = 'denied' \
         AND repo = 'acme/two' AND target = '{}' AND ip = '192.0.2.13'",
        site.report_id
    );
    let db_ref = &site.db;
    wait_until("the outside-Scope Report read is audited", || {
        let report_entry = report_entry.clone();
        async move { count(db_ref, &report_entry).await == 1 }
    })
    .await;

    // The MCP detail tools by id leave entries with the User and client too.
    let mcp_test = mcp_sign_in(app, db, "agent-test", AccessLevel::Read, &["acme/one"]).await;
    let reply = mcp_from_peer(
        app,
        &mcp_test.access_token,
        "get_test",
        json!({"test_id": site.test_id}),
        "192.0.2.14:4000",
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.text().contains("\"isError\":true"));
    let mcp_entry = format!(
        "audit_events WHERE action = 'read.mcp' AND outcome = 'denied' \
         AND repo = 'acme/two' AND target = 'test:{}' AND ip = '192.0.2.14' \
         AND caller_kind = 'user' AND client_name = 'Test client'",
        site.test_id
    );
    let db_ref = &site.db;
    wait_until("the outside-Scope MCP Test read is audited", || {
        let mcp_entry = mcp_entry.clone();
        async move { count(db_ref, &mcp_entry).await == 1 }
    })
    .await;

    let mcp_job = mcp_sign_in(app, db, "agent-job", AccessLevel::Read, &["acme/one"]).await;
    let reply = mcp_from_peer(
        app,
        &mcp_job.access_token,
        "get_job",
        json!({"job_id": site.job_id}),
        "192.0.2.15:4000",
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.text().contains("\"isError\":true"));
    let mcp_entry = format!(
        "audit_events WHERE action = 'read.mcp' AND outcome = 'denied' \
         AND repo = 'acme/two' AND target = 'job:{}' AND ip = '192.0.2.15'",
        site.job_id
    );
    let db_ref = &site.db;
    wait_until("the outside-Scope MCP Job read is audited", || {
        let mcp_entry = mcp_entry.clone();
        async move { count(db_ref, &mcp_entry).await == 1 }
    })
    .await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one lock proves every by-id read and write answers before its Audit entry"
)]
async fn outside_scope_by_id_answers_do_not_wait_for_the_audit_insert() {
    let site = outside().await;
    let db = &site.db;
    let app = &site.app;
    let reader = sign_in(db, AccessLevel::Read, Some(&["acme/one"]));
    let writer = sign_in(db, AccessLevel::Write, Some(&["acme/one"]));
    let lock = db.connection().begin().await.expect("a transaction");
    let _ = lock
        .execute_unprepared("LOCK TABLE audit_events IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the lock");
    let bound = Duration::from_secs(5);

    let request = request_from(
        Method::GET,
        &format!("/api/tests/{}/history", site.test_id),
        &[("x-api-key", &reader.token)],
        None,
        "192.0.2.20:4000",
    );
    let reply = tokio::time::timeout(bound, send(app, request))
        .await
        .expect("the read answers while the Audit log is locked");
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    let request = request_from(
        Method::GET,
        "/api/tests/999999/history",
        &[("x-api-key", &reader.token)],
        None,
        "192.0.2.20:4000",
    );
    let reply = tokio::time::timeout(bound, send(app, request))
        .await
        .expect("a missing read answers while the Audit log is locked");
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    let request = request_from(
        Method::PUT,
        &format!("/api/tests/{}/issue", site.test_id),
        &[("x-api-key", &writer.token)],
        Some(json!({"number": 9}).to_string()),
        "192.0.2.21:4000",
    );
    let reply = tokio::time::timeout(bound, send(app, request))
        .await
        .expect("the link refusal answers while the Audit log is locked");
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    let request = request_from(
        Method::POST,
        &format!("/api/tests/{}/quarantine", site.test_id),
        &[
            ("cookie", &writer.cookie),
            ("origin", MCP_PUBLIC_URL),
            ("host", "localhost:8000"),
        ],
        Some(json!({"quarantined": true}).to_string()),
        "192.0.2.22:4000",
    );
    let reply = tokio::time::timeout(bound, send(app, request))
        .await
        .expect("the quarantine refusal answers while the Audit log is locked");
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    let request = request_from(
        Method::POST,
        &format!("/api/reports/{}/retry", site.report_id),
        &[("x-api-key", &writer.token)],
        None,
        "192.0.2.23:4000",
    );
    let reply = tokio::time::timeout(bound, send(app, request))
        .await
        .expect("the retry refusal answers while the Audit log is locked");
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    let request = request_from(
        Method::DELETE,
        "/api/reports/999999",
        &[("x-api-key", &writer.token)],
        None,
        "192.0.2.24:4000",
    );
    let reply = tokio::time::timeout(bound, send(app, request))
        .await
        .expect("a missing delete refusal answers while the Audit log is locked");
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    lock.rollback().await.expect("unlocked");

    for (action, target) in [
        ("read.tests", format!("test:{}", site.test_id)),
        ("issue.link", format!("test:{}", site.test_id)),
        ("test.quarantine", format!("test:{}", site.test_id)),
        ("report.retry", site.report_id.to_string()),
    ] {
        let entry = format!(
            "audit_events WHERE action = '{action}' AND outcome = 'denied' \
             AND repo = 'acme/two' AND target = '{target}'"
        );
        let db_ref = &site.db;
        wait_until("the refused by-id write is audited", || {
            let entry = entry.clone();
            async move { count(db_ref, &entry).await == 1 }
        })
        .await;
    }
    assert_eq!(
        count(
            db,
            "audit_events WHERE target = 'test:999999' AND outcome = 'denied'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn background_denial_work_is_bounded_and_counts_drops_as_suppressed() {
    let site = outside().await;
    let db = &site.db;
    let app = &site.app;
    let admin = sign_in(db, AccessLevel::Admin, None);
    let reader = sign_in(db, AccessLevel::Read, Some(&["acme/one"]));

    let lock = db.connection().begin().await.expect("a transaction");
    let _ = lock
        .execute_unprepared("LOCK TABLE audit_events IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the lock");

    let probe = async |n: usize| {
        let address = format!("198.51.100.{n}");
        let request = Request::builder()
            .method(Method::GET)
            .uri(format!("/api/tests/{}/history", site.test_id))
            .header("x-api-key", reader.token.as_str())
            .header("x-forwarded-for", address)
            .body(Body::empty())
            .expect("the request builds");
        let mut request = request;
        let peer: SocketAddr = "127.0.0.1:4000".parse().expect("an address");
        let _ = request.extensions_mut().insert(ConnectInfo(peer));
        tokio::time::timeout(Duration::from_secs(5), send(app, request))
            .await
            .expect("the read answers while the Audit log is locked")
            .status
    };

    assert_eq!(probe(1).await, StatusCode::NOT_FOUND);
    let db_ref = &site.db;
    wait_until(
        "the background worker waits on the Audit log",
        || async move {
            let row = db_ref
                .connection()
                .query_one_raw(sea_orm::Statement::from_string(
                    sea_orm::DbBackend::Postgres,
                    "SELECT count(*) AS total FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'"
                        .to_owned(),
                ))
                .await
                .expect("the wait query runs")
                .expect("one row");
            let waiting: i64 = row.try_get("", "total").expect("a total");
            waiting > 0
        },
    )
    .await;

    // The worker holds one job; the queue takes thirty-two and drops the rest.
    for n in 2..=33 {
        assert_eq!(probe(n).await, StatusCode::NOT_FOUND);
    }
    assert_eq!(probe(34).await, StatusCode::NOT_FOUND);
    lock.rollback().await.expect("unlocked");

    let entry = format!(
        "audit_events WHERE action = 'read.tests' AND outcome = 'denied' \
         AND repo = 'acme/two' AND target = 'test:{}' AND ip LIKE '198.51.100.%'",
        site.test_id
    );
    let db_ref = &site.db;
    wait_until("the accepted background work writes entries", || {
        let entry = entry.clone();
        async move { count(db_ref, &entry).await == 33 }
    })
    .await;
    assert_eq!(
        count(db, "audit_events WHERE ip = '198.51.100.34'").await,
        0,
        "the dropped request has no entry yet"
    );

    assert_eq!(probe(34).await, StatusCode::NOT_FOUND);
    let db_ref = &site.db;
    wait_until("the retried dropped request writes an entry", || {
        let entry = entry.clone();
        async move { count(db_ref, &entry).await == 34 }
    })
    .await;
    let _ = request_with_headers(
        app,
        Method::GET,
        "/api/admin/audit",
        &[("cookie", &admin.cookie)],
    )
    .await;
    let dropped = "audit_events WHERE ip = '198.51.100.34' AND outcome = 'denied' \
                   AND detail->>'suppressed' = '1'";
    let db_ref = &site.db;
    wait_until("the dropped work is counted as suppressed", || async move {
        count(db_ref, dropped).await == 1
    })
    .await;
}

#[tokio::test]
async fn refusals_of_a_known_caller_are_limited() {
    let db = TestDb::new().await.expect("a test database");
    let app = app_with(&db, &[]);
    let reader = sign_in(&db, AccessLevel::Read, Some(&[]));
    let admin = sign_in(&db, AccessLevel::Admin, None);

    let mut tasks = JoinSet::new();
    for _ in 0..15 {
        let app = app.clone();
        let token = reader.token.clone();
        let _ = tasks.spawn(async move {
            for _ in 0..100 {
                let request = Request::builder()
                    .method(Method::POST)
                    .uri("/api/ingest?repo=acme/app&commit_sha=abc&project=default")
                    .header("x-api-key", token.as_str())
                    .body(Body::empty())
                    .expect("the request builds");
                let mut request = request;
                let peer: SocketAddr = "192.0.2.30:4000".parse().expect("an address");
                let _ = request.extensions_mut().insert(ConnectInfo(peer));
                assert_eq!(send(&app, request).await.status, StatusCode::FORBIDDEN);
            }
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.expect("the request task runs");
    }

    let _ = request_with_headers(
        &app,
        Method::GET,
        "/api/admin/audit",
        &[("cookie", &admin.cookie)],
    )
    .await;
    let entry = "audit_events WHERE action = 'report.upload' AND outcome = 'denied' \
                 AND repo = 'acme/app' AND caller_kind = 'api_token'";
    assert_eq!(count(&db, entry).await, 1);
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action = 'report.upload' AND outcome = 'denied' \
             AND detail->>'suppressed' = '1499'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn flushing_many_pending_counts_is_one_statement() {
    let db = TestDb::new().await.expect("a test database");
    let app = app_with(&db, &[("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1")]);
    let admin = sign_in(&db, AccessLevel::Admin, None);
    db.connection()
        .execute_unprepared(
            "CREATE TABLE update_statements (n bigint NOT NULL); \
             INSERT INTO update_statements VALUES (0); \
             CREATE OR REPLACE FUNCTION bump_update() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN UPDATE update_statements SET n = n + 1; RETURN NULL; END $$; \
             CREATE TRIGGER count_updates AFTER UPDATE ON audit_events \
             FOR EACH STATEMENT EXECUTE FUNCTION bump_update();",
        )
        .await
        .expect("the statement counter");

    let mut tasks = JoinSet::new();
    for worker in 0..25 {
        let app = app.clone();
        let _ = tasks.spawn(async move {
            for offset in 0..40 {
                let n = worker * 40 + offset;
                let address = format!("10.0.{}.{}", n / 256, n % 256);
                for _ in 0..2 {
                    let request = Request::builder()
                        .method(Method::GET)
                        .uri("/api/repos")
                        .header("x-api-key", "flkr_unknown")
                        .header("x-forwarded-for", address.as_str())
                        .body(Body::empty())
                        .expect("the request builds");
                    let mut request = request;
                    let peer: SocketAddr = "127.0.0.1:4000".parse().expect("an address");
                    let _ = request.extensions_mut().insert(ConnectInfo(peer));
                    assert_eq!(send(&app, request).await.status, StatusCode::UNAUTHORIZED);
                }
            }
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.expect("the request task runs");
    }

    let _ = request_with_headers(
        &app,
        Method::GET,
        "/api/admin/audit",
        &[("cookie", &admin.cookie)],
    )
    .await;
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT n FROM update_statements".to_owned(),
        ))
        .await
        .expect("the statement count reads")
        .expect("one row");
    let statements: i64 = row.try_get("", "n").expect("a count");
    assert_eq!(statements, 1, "one statement writes all pending counts");
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action = 'auth.refused' AND outcome = 'denied' \
             AND detail->>'suppressed' = '1'"
        )
        .await,
        1000
    );
}

#[tokio::test]
async fn a_missing_id_before_existing_ids_does_not_hide_them() {
    let site = outside().await;
    let db = &site.db;
    let app = &site.app;
    let reader = sign_in(db, AccessLevel::Read, Some(&["acme/one"]));
    let lock = db.connection().begin().await.expect("a transaction");
    let _ = lock
        .execute_unprepared("LOCK TABLE audit_events IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the lock");
    let headers = [("x-api-key", reader.token.as_str())];

    let blocker = "192.0.2.39:4000";
    let reply = get_from(
        app,
        &format!("/api/tests/{}/history", site.test_id),
        &headers,
        blocker,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    wait_for_locked_query(db, "the worker waits on the Audit log").await;

    let peer = "192.0.2.40:4000";
    let reply = get_from(app, "/api/tests/999999/history", &headers, peer).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    for _ in 0..20 {
        let reply = get_from(
            app,
            &format!("/api/tests/{}/history", site.test_id),
            &headers,
            peer,
        )
        .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }
    lock.rollback().await.expect("unlocked");

    let drain_peer = "192.0.2.41:4000";
    let reply = get_from(
        app,
        &format!("/api/tests/{}/history", site.test_id),
        &headers,
        drain_peer,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let drain_entry = format!(
        "audit_events WHERE action = 'read.tests' AND outcome = 'denied' \
         AND repo = 'acme/two' AND target = 'test:{}' AND ip = '192.0.2.41'",
        site.test_id
    );
    let db_ref = db;
    wait_until("the drain probe is audited", || {
        let drain_entry = drain_entry.clone();
        async move { count(db_ref, &drain_entry).await == 1 }
    })
    .await;

    let hidden = format!(
        "audit_events WHERE action = 'read.tests' AND outcome = 'denied' \
         AND repo = 'acme/two' AND target = 'test:{}' AND ip = '192.0.2.40'",
        site.test_id
    );
    assert_eq!(
        count(db, &hidden).await,
        1,
        "an existing id behind a missing id gets its entry"
    );
    assert_eq!(
        count(
            db,
            "audit_events WHERE target = 'test:999999' AND outcome = 'denied'"
        )
        .await,
        0
    );
    flush_live_audit(app, db).await;
    let db_ref = db;
    wait_until("the entry carries the other nineteen probes", || {
        let suppressed = format!("{hidden} AND detail->>'suppressed' = '19'");
        async move { count(db_ref, &suppressed).await == 1 }
    })
    .await;
}

#[tokio::test]
async fn mixed_missing_and_existing_ids_end_in_an_entry() {
    let site = outside().await;
    let db = &site.db;
    let app = &site.app;
    let reader = sign_in(db, AccessLevel::Read, Some(&["acme/one"]));
    let lock = db.connection().begin().await.expect("a transaction");
    let _ = lock
        .execute_unprepared("LOCK TABLE audit_events IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the lock");
    let headers = [("x-api-key", reader.token.as_str())];
    let blocker = "192.0.2.43:4000";
    let reply = get_from(
        app,
        &format!("/api/tests/{}/history", site.test_id),
        &headers,
        blocker,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    wait_for_locked_query(db, "the worker waits on the Audit log").await;

    let peer = "192.0.2.42:4000";
    for uri in [
        "/api/tests/999999/history".to_owned(),
        format!("/api/tests/{}/history", site.test_id),
        "/api/tests/999998/history".to_owned(),
        format!("/api/tests/{}/history", site.test_id),
    ] {
        let reply = get_from(app, &uri, &headers, peer).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }
    lock.rollback().await.expect("unlocked");
    let drain_peer = "192.0.2.44:4000";
    let reply = get_from(
        app,
        &format!("/api/tests/{}/history", site.test_id),
        &headers,
        drain_peer,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let drain = "audit_events WHERE outcome = 'denied' AND ip = '192.0.2.44'";
    let db_ref = db;
    wait_until("the drain probe is audited", || async move {
        count(db_ref, drain).await == 1
    })
    .await;

    let entry = format!(
        "audit_events WHERE action = 'read.tests' AND outcome = 'denied' \
         AND repo = 'acme/two' AND target = 'test:{}' AND ip = '192.0.2.42'",
        site.test_id
    );
    assert_eq!(
        count(db, &entry).await,
        1,
        "the existing id in the mix is audited"
    );
    flush_live_audit(app, db).await;
    let db_ref = db;
    wait_until("the entry counts the remaining three probes", || {
        let entry = format!("{entry} AND detail->>'suppressed' = '2'");
        async move { count(db_ref, &entry).await == 1 }
    })
    .await;
    assert_eq!(
        count(
            db,
            "audit_events WHERE target IN ('test:999999', 'test:999998') AND outcome = 'denied'"
        )
        .await,
        0
    );
}

/// A Caller that spends a window's lookups on missing ids keeps its existing-id
/// probes from being looked up, so one entry without a Repo or a target names
/// the Caller and the number of refusals it counted.
#[tokio::test]
async fn a_window_that_spends_its_lookups_on_missing_ids_names_the_caller() {
    let site = outside().await;
    let db = &site.db;
    let app = &site.app;
    let reader = sign_in(db, AccessLevel::Read, Some(&["acme/one"]));
    let lock = db.connection().begin().await.expect("a transaction");
    let _ = lock
        .execute_unprepared("LOCK TABLE audit_events IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the lock");
    let headers = [("x-api-key", reader.token.as_str())];

    let blocker = "192.0.2.42:4000";
    let reply = get_from(
        app,
        &format!("/api/tests/{}/history", site.test_id),
        &headers,
        blocker,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    wait_for_locked_query(db, "the worker waits on the Audit log").await;

    // Thirty-three distinct missing ids spend the window's lookups, and the
    // five existing ids behind them are only counted.
    let peer = "192.0.2.43:4000";
    let address = "192.0.2.43";
    for n in 0..33 {
        let reply = get_from(
            app,
            &format!("/api/tests/{}/history", 900_000 + n),
            &headers,
            peer,
        )
        .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }
    for _ in 0..5 {
        let reply = get_from(
            app,
            &format!("/api/tests/{}/history", site.test_id),
            &headers,
            peer,
        )
        .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }
    lock.rollback().await.expect("unlocked");

    let reply = get_from(
        app,
        &format!("/api/tests/{}/history", site.test_id),
        &headers,
        "192.0.2.44:4000",
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let drain_entry = format!(
        "audit_events WHERE action = 'read.tests' AND outcome = 'denied' \
         AND repo = 'acme/two' AND target = 'test:{}' AND ip = '192.0.2.44'",
        site.test_id
    );
    let db_ref = db;
    wait_until("the drain probe is audited", || {
        let drain_entry = drain_entry.clone();
        async move { count(db_ref, &drain_entry).await == 1 }
    })
    .await;

    let entry = format!(
        "audit_events WHERE action = 'read.tests' AND outcome = 'denied' \
         AND detail->>'reason' = 'outside_scope' AND repo IS NULL AND target IS NULL \
         AND caller_kind = 'api_token' AND ip = '{address}'"
    );
    assert_eq!(
        count(db, &entry).await,
        1,
        "the spent window leaves one entry that names its Caller"
    );
    assert_eq!(
        count(
            db,
            "audit_events WHERE outcome = 'denied' AND target LIKE 'test:9000%'"
        )
        .await,
        0,
        "a missing id still leaves no entry of its own"
    );
    flush_live_audit(app, db).await;
    let db_ref = db;
    wait_until("the entry carries every counted refusal", || {
        let counted = format!("{entry} AND detail->>'suppressed' = '37'");
        async move { count(db_ref, &counted).await == 1 }
    })
    .await;
}

#[tokio::test]
async fn a_failed_background_write_admits_the_next_refusal_and_keeps_its_count() {
    let site = outside().await;
    let db = &site.db;
    let app = &site.app;
    let reader = sign_in(db, AccessLevel::Read, Some(&["acme/one"]));
    refuse_audit_inserts_for(db, "192.0.2.70").await;
    let peer = "192.0.2.70:4000";
    let headers = [("x-api-key", reader.token.as_str())];

    let reply = get_from(
        app,
        &format!("/api/tests/{}/history", site.test_id),
        &headers,
        peer,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let drain_peer = "192.0.2.71:4000";
    let reply = get_from(
        app,
        &format!("/api/tests/{}/history", site.test_id),
        &headers,
        drain_peer,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let db_ref = db;
    wait_until("the first failed write is done", || async move {
        count(
            db_ref,
            "audit_events WHERE outcome = 'denied' AND ip = '192.0.2.71'",
        )
        .await
            == 1
    })
    .await;
    assert_eq!(refused_inserts(db).await, 1, "one insert tried");

    let reply = get_from(
        app,
        &format!("/api/tests/{}/history", site.test_id),
        &headers,
        peer,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let drain_peer = "192.0.2.72:4000";
    let reply = get_from(
        app,
        &format!("/api/tests/{}/history", site.test_id),
        &headers,
        drain_peer,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let drain = "audit_events WHERE outcome = 'denied' AND ip = '192.0.2.72'";
    let db_ref = db;
    wait_until("the second failed write is done", || async move {
        count(db_ref, drain).await == 1
    })
    .await;
    assert_eq!(
        refused_inserts(db).await,
        2,
        "the next refusal of the key is admitted once"
    );

    db.connection()
        .execute_unprepared("DROP TRIGGER refuse_audit ON audit_events")
        .await
        .expect("the trigger is dropped");
    let reply = get_from(
        app,
        &format!("/api/tests/{}/history", site.test_id),
        &headers,
        peer,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let entry = format!(
        "audit_events WHERE action = 'read.tests' AND outcome = 'denied' \
         AND repo = 'acme/two' AND target = 'test:{}' AND ip = '192.0.2.70'",
        site.test_id
    );
    let db_ref = db;
    wait_until("the recovered refusal is audited", || {
        let entry = entry.clone();
        async move { count(db_ref, &entry).await == 1 }
    })
    .await;
    flush_live_audit(app, db).await;
    let db_ref = db;
    wait_until("the entry carries both failed refusals", || {
        let entry = format!("{entry} AND detail->>'suppressed' = '2'");
        async move { count(db_ref, &entry).await == 1 }
    })
    .await;
}

#[tokio::test]
async fn a_failed_synchronous_write_admits_the_next_refusal_and_keeps_its_count() {
    let site = outside().await;
    let db = &site.db;
    let app = &site.app;
    refuse_audit_inserts_for(db, "192.0.2.80").await;
    let reply = get_from(
        app,
        "/api/repos",
        &[
            ("x-api-key", "flkr_unknown"),
            ("x-forwarded-for", "192.0.2.80"),
        ],
        "127.0.0.1:4000",
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(refused_inserts(db).await, 1, "one insert tried");

    let reply = get_from(
        app,
        "/api/repos",
        &[
            ("x-api-key", "flkr_unknown"),
            ("x-forwarded-for", "192.0.2.80"),
        ],
        "127.0.0.1:4000",
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        refused_inserts(db).await,
        2,
        "the next refusal of the key is admitted once"
    );

    db.connection()
        .execute_unprepared("DROP TRIGGER refuse_audit ON audit_events")
        .await
        .expect("the trigger is dropped");
    let reply = get_from(
        app,
        "/api/repos",
        &[
            ("x-api-key", "flkr_unknown"),
            ("x-forwarded-for", "192.0.2.80"),
        ],
        "127.0.0.1:4000",
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let entry = "audit_events WHERE action = 'auth.refused' AND outcome = 'denied' \
                 AND detail->>'reason' = 'invalid_token' AND ip = '192.0.2.80'";
    assert_eq!(count(db, entry).await, 1);
    flush_live_audit(app, db).await;
    let db_ref = db;
    wait_until("the entry carries both failed refusals", || async move {
        let entry = format!("{entry} AND detail->>'suppressed' = '2'");
        count(db_ref, &entry).await == 1
    })
    .await;
}

async fn count_and_total(db: &TestDb, filter: &str) -> (i64, i64) {
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT count(*) AS entries, \
                 coalesce(sum(1 + (detail->>'suppressed')::bigint), 0)::bigint AS total \
                 FROM audit_events WHERE {filter}"
            ),
        ))
        .await
        .expect("the count runs")
        .expect("one row");
    (
        row.try_get("", "entries").expect("an entry count"),
        row.try_get("", "total").expect("a total"),
    )
}

async fn flood_uploads(app: &Router, token: &str) {
    let mut tasks = JoinSet::new();
    for worker in 0..15 {
        let app = app.clone();
        let token = token.to_owned();
        let _ = tasks.spawn(async move {
            for offset in 0..100 {
                let n = worker * 100 + offset;
                let reply = send_from(
                    &app,
                    Method::POST,
                    &format!("/api/ingest?repo=acme/flood-{n}&commit_sha=abc&project=default"),
                    &[("x-api-key", &token), ("x-forwarded-for", "192.0.2.30")],
                    None,
                    "127.0.0.1:4000",
                )
                .await;
                assert_eq!(reply.status, StatusCode::FORBIDDEN, "the upload is refused");
            }
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.expect("the request task runs");
    }
}

#[tokio::test]
async fn a_flood_of_repo_names_writes_at_most_nine_entries() {
    let db = TestDb::new().await.expect("a test database");
    let app = app_with(&db, &[("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1")]);
    let reader = sign_in(&db, AccessLevel::Read, Some(&[]));
    flood_uploads(&app, &reader.token).await;
    flush_live_audit(&app, &db).await;
    let filter = "action = 'report.upload' AND outcome = 'denied' AND caller_kind = 'api_token'";
    let (entries, total) = count_and_total(&db, filter).await;
    assert!(entries <= 9, "{entries} entries for 1500 Repo names");
    assert_eq!(total, 1500, "every refusal is counted once");
}

#[tokio::test]
async fn a_flood_of_repo_names_writes_at_most_nine_entries_when_memory_is_full() {
    let db = TestDb::new().await.expect("a test database");
    let app = app_with(&db, &[("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1")]);
    let mut tasks = JoinSet::new();
    for worker in 0..20 {
        let app = app.clone();
        let _ = tasks.spawn(async move {
            for offset in 0..52 {
                let n = worker * 52 + offset;
                let reply = send_from(
                    &app,
                    Method::GET,
                    "/api/repos",
                    &[
                        ("x-api-key", "flkr_unknown"),
                        ("x-forwarded-for", &format!("10.1.{}.{}", n / 256, n % 256)),
                    ],
                    None,
                    "127.0.0.1:4000",
                )
                .await;
                assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
            }
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.expect("the request task runs");
    }

    let reader = sign_in(&db, AccessLevel::Read, Some(&[]));
    flood_uploads(&app, &reader.token).await;
    flush_live_audit(&app, &db).await;
    let filter = "action = 'report.upload' AND outcome = 'denied' AND caller_kind = 'api_token'";
    let (entries, total) = count_and_total(&db, filter).await;
    assert!(entries <= 9, "{entries} entries with the memory full");
    assert_eq!(total, 1500, "every refusal is counted once");
}

#[tokio::test]
async fn a_denied_mcp_write_skips_the_repo_lookup_and_names_the_target() {
    let site = outside().await;
    let db = &site.db;
    let app = &site.app;
    let client = mcp_sign_in(app, db, "readonly", AccessLevel::Read, &["acme/one"]).await;
    for (id, peer) in [
        (site.job_id, "192.0.2.17:4000"),
        (999_999, "192.0.2.18:4000"),
    ] {
        let reply = mcp_from_peer(
            app,
            &client.access_token,
            "link_issue",
            json!({"job_id": id, "number": 1}),
            peer,
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(reply.text().contains("\"isError\":true"));
    }
    for id in [site.job_id, 999_999] {
        let entry = format!(
            "audit_events WHERE action = 'issue.link' AND outcome = 'denied' \
             AND repo IS NULL AND target = 'job:{id}'"
        );
        assert_eq!(count(db, &entry).await, 1, "{entry}");
    }
}

#[tokio::test]
async fn a_denied_job_link_names_the_job_target() {
    let site = outside().await;
    let db = &site.db;
    let app = &site.app;
    let writer = sign_in(db, AccessLevel::Write, Some(&["acme/one"]));
    let reply = send_from(
        app,
        Method::PUT,
        &format!("/api/jobs/{}/issue", site.job_id),
        &[("x-api-key", writer.token.as_str())],
        Some(json!({"number": 9}).to_string()),
        "192.0.2.19:4000",
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let entry = format!(
        "audit_events WHERE action = 'issue.link' AND outcome = 'denied' \
         AND repo = 'acme/two' AND target = 'job:{}' AND ip = '192.0.2.19'",
        site.job_id
    );
    let db_ref = db;
    wait_until("the denied Job link is audited", || {
        let entry = entry.clone();
        async move { count(db_ref, &entry).await == 1 }
    })
    .await;

    let reader = sign_in(db, AccessLevel::Read, Some(&["acme/one"]));
    let reply = send_from(
        app,
        Method::PUT,
        &format!("/api/jobs/{}/issue", site.job_id),
        &[("x-api-key", reader.token.as_str())],
        Some(json!({"number": 9}).to_string()),
        "192.0.2.20:4000",
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let entry = format!(
        "audit_events WHERE action = 'issue.link' AND outcome = 'denied' \
         AND repo IS NULL AND target = 'job:{}' AND ip = '192.0.2.20'",
        site.job_id
    );
    assert_eq!(
        count(db, &entry).await,
        1,
        "the refused level names the Job"
    );
}

#[tokio::test]
async fn a_dropped_request_still_leaves_its_refusal_entry() {
    let db = TestDb::new().await.expect("a test database");
    let app = app_with(&db, &[("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1")]);
    let lock = db.connection().begin().await.expect("a transaction");
    let _ = lock
        .execute_unprepared("LOCK TABLE audit_events IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the lock");
    let request = request_from(
        Method::GET,
        "/api/repos",
        &[
            ("x-api-key", "flkr_unknown"),
            ("x-forwarded-for", "192.0.2.85"),
        ],
        None,
        "127.0.0.1:4000",
    );
    let sender = app.clone();
    let task = tokio::spawn(async move {
        let _ = send(&sender, request).await;
    });
    wait_for_locked_query(&db, "the refusal write waits on the Audit log").await;
    task.abort();
    let _ = task.await;
    lock.rollback().await.expect("unlocked");

    let entry = "audit_events WHERE action = 'auth.refused' AND outcome = 'denied' \
                 AND detail->>'reason' = 'invalid_token' AND ip = '192.0.2.85'";
    let db_ref = &db;
    wait_until(
        "the dropped request still leaves one entry",
        || async move { count(db_ref, entry).await == 1 },
    )
    .await;
}

#[tokio::test]
async fn an_unreadable_forwarded_header_leaves_the_peer_as_the_client_ip() {
    let db = TestDb::new().await.expect("a test database");
    let app = app_with(&db, &[("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1")]);
    let mut request = Request::builder()
        .method(Method::GET)
        .uri("/api/repos")
        .body(Body::empty())
        .expect("the request builds");
    request
        .headers_mut()
        .insert("x-api-key", HeaderValue::from_static("flkr_unknown"));
    request.headers_mut().insert(
        "x-forwarded-for",
        HeaderValue::from_bytes(b"192.0.2.85, \xff").expect("an opaque header value"),
    );
    let _ = request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 4000))));
    let reply = send(&app, request).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let db_ref = &db;
    wait_until("the refusal names the peer ip", || async move {
        count(
            db_ref,
            "audit_events WHERE action = 'auth.refused' AND outcome = 'denied' \
             AND detail->>'reason' = 'invalid_token' AND ip = '127.0.0.1'",
        )
        .await
            == 1
    })
    .await;
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action = 'auth.refused' AND ip <> '127.0.0.1'"
        )
        .await,
        0,
        "nothing left of the unreadable header is used as the client ip"
    );
}

async fn revoked_token(db: &TestDb, name: &str) -> (i64, String) {
    let created = db_auth::create_token(
        db.connection(),
        &NewToken {
            name: name.to_owned(),
            access_level: AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
            expires_at: None,
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("the token is created");
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE api_tokens SET revoked_at = now() WHERE id = {}",
            created.token.id
        ))
        .await
        .expect("the token is revoked");
    (created.token.id, created.secret)
}

#[tokio::test]
async fn a_revoked_token_is_named_when_its_subnet_falls_back() {
    let db = TestDb::new().await.expect("a test database");
    let app = app_with(&db, &[("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1")]);
    let (token_id, secret) = revoked_token(&db, "revoked").await;

    for n in 0..8 {
        let address = format!("2001:db8:1:{n}::1");
        let request = Request::builder()
            .method(Method::GET)
            .uri("/api/repos")
            .header("x-api-key", "flkr_unknown")
            .header("x-forwarded-for", address.as_str())
            .body(Body::empty())
            .expect("the request builds");
        let mut request = request;
        let peer: SocketAddr = "127.0.0.1:4000".parse().expect("an address");
        let _ = request.extensions_mut().insert(ConnectInfo(peer));
        assert_eq!(send(&app, request).await.status, StatusCode::UNAUTHORIZED);
    }

    let address = "2001:db8:1:100::1";
    let request = Request::builder()
        .method(Method::GET)
        .uri("/api/repos")
        .header("x-api-key", secret.as_str())
        .header("x-forwarded-for", address)
        .body(Body::empty())
        .expect("the request builds");
    let mut request = request;
    let peer: SocketAddr = "127.0.0.1:4000".parse().expect("an address");
    let _ = request.extensions_mut().insert(ConnectInfo(peer));
    assert_eq!(send(&app, request).await.status, StatusCode::UNAUTHORIZED);

    let entry = format!(
        "audit_events WHERE action = 'auth.refused' AND outcome = 'denied' \
         AND caller_kind = 'api_token' AND caller_id = {token_id} \
         AND caller_name = 'revoked' AND ip = '{address}'"
    );
    assert_eq!(count(&db, &entry).await, 1);
}

#[tokio::test]
async fn a_revoked_token_is_named_when_the_refusal_memory_is_full() {
    let db = TestDb::new().await.expect("a test database");
    let app = app_with(&db, &[("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1")]);
    let (token_id, secret) = revoked_token(&db, "revoked").await;

    let mut tasks = JoinSet::new();
    for worker in 0..20 {
        let app = app.clone();
        let _ = tasks.spawn(async move {
            for offset in 0..52 {
                let n = worker * 52 + offset;
                let address = format!("10.1.{}.{}", n / 256, n % 256);
                let request = Request::builder()
                    .method(Method::GET)
                    .uri("/api/repos")
                    .header("x-api-key", "flkr_unknown")
                    .header("x-forwarded-for", address.as_str())
                    .body(Body::empty())
                    .expect("the request builds");
                let mut request = request;
                let peer: SocketAddr = "127.0.0.1:4000".parse().expect("an address");
                let _ = request.extensions_mut().insert(ConnectInfo(peer));
                assert_eq!(send(&app, request).await.status, StatusCode::UNAUTHORIZED);
            }
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.expect("the request task runs");
    }

    let address = "10.9.9.9";
    let request = Request::builder()
        .method(Method::GET)
        .uri("/api/repos")
        .header("x-api-key", secret.as_str())
        .header("x-forwarded-for", address)
        .body(Body::empty())
        .expect("the request builds");
    let mut request = request;
    let peer: SocketAddr = "127.0.0.1:4000".parse().expect("an address");
    let _ = request.extensions_mut().insert(ConnectInfo(peer));
    assert_eq!(send(&app, request).await.status, StatusCode::UNAUTHORIZED);

    let entry = format!(
        "audit_events WHERE action = 'auth.refused' AND outcome = 'denied' \
         AND caller_kind = 'api_token' AND caller_id = {token_id} \
         AND caller_name = 'revoked' AND ip = '{address}'"
    );
    assert_eq!(count(&db, &entry).await, 1);
}
