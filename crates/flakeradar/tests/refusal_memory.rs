//! The refusal limiter keeps only what an entry needs, whatever the Caller's Scope.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or an answer is not what it should be"
)]

#[global_allocator]
static ALLOCATOR: Counting = Counting;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_db::auth::{self as db_auth, NewToken};
use flakeradar_test_support::{
    Counting, FixedClock, TestDb, live_bytes, make_project, make_test_case, send, settings,
    sign_in, wait_until,
};
use sea_orm::{ConnectionTrait as _, DatabaseTransaction, TransactionTrait as _};

/// Retained bytes the measured flood may add.
///
/// Sixteen windows of thirty-two pending denials are a few hundred kilobytes
/// when each holds only the facts an entry names, and about a hundred megabytes
/// when each holds a copy of the wide Scope. Four megabytes separates the two
/// with room for the runtime's own churn.
const RETAINED_LIMIT: i64 = 4 * 1024 * 1024;

/// Repos in the wide token's Scope: about 190 KiB per copy of that Caller.
const WIDE_REPOS: i32 = 2_000;

/// Windows the measured flood fills, one address each.
const WINDOWS: i32 = 16;

/// The lookups one window spends: one running and thirty-two pending.
const LOOKUPS: i32 = 33;

fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant")
}

async fn get(app: &Router, uri: &str, token: &str, peer: &str) -> StatusCode {
    let mut request = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .header("x-api-key", token)
        .body(Body::empty())
        .expect("the request builds");
    let address: SocketAddr = peer.parse().expect("an address");
    let _ = request.extensions_mut().insert(ConnectInfo(address));
    send(app, request).await.status
}

async fn waiting_on_lock(db: &TestDb) -> i64 {
    let row = db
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
    row.try_get("", "total").expect("a total")
}

/// Holds the Audit log and queues one lookup, so the worker is busy and every
/// later by-id miss of a new key waits in its window. The transaction keeps the
/// lock; roll it back to let the worker run.
async fn block_worker(
    db: &TestDb,
    app: &Router,
    token: &str,
    test_id: i64,
    peer: &str,
) -> DatabaseTransaction {
    let lock = db.connection().begin().await.expect("a transaction");
    lock.execute_unprepared("LOCK TABLE audit_events IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the lock");
    assert_eq!(
        get(app, &format!("/api/tests/{test_id}/history"), token, peer).await,
        StatusCode::NOT_FOUND,
        "the blocker is refused"
    );
    let db_ref = db;
    wait_until("the worker waits on the Audit log", || async move {
        waiting_on_lock(db_ref).await > 0
    })
    .await;
    lock
}

/// Waits until the single worker wrote the entry of a probe from `ip`, which
/// proves it finished every job queued ahead of that probe.
async fn drained(db: &TestDb, ip: &str) {
    let db_ref = db;
    wait_until("the drain probe is audited", || async move {
        db_ref
            .connection()
            .query_one_raw(sea_orm::Statement::from_string(
                sea_orm::DbBackend::Postgres,
                format!(
                    "SELECT count(*) AS total FROM audit_events \
                     WHERE outcome = 'denied' AND ip = '{ip}'"
                ),
            ))
            .await
            .expect("the count runs")
            .expect("one row")
            .try_get::<i64>("", "total")
            .expect("a total")
            == 1
    })
    .await;
}

#[tokio::test]
async fn retained_refusals_do_not_grow_with_the_callers_scope() {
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
    let test_id = i64::from(test.id);
    let state = AppState::new(db.connection().clone(), Arc::new(settings(&[])))
        .expect("the app state builds")
        .with_clock(Arc::new(FixedClock::new(instant())));
    let app = build_app(state);
    let wide = db_auth::create_token(
        db.connection(),
        &NewToken {
            name: "wide".to_owned(),
            access_level: AccessLevel::Read,
            all_repos: false,
            repos: (0..WIDE_REPOS).map(|n| format!("acme/s{n}")).collect(),
            expires_at: None,
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("the wide token");
    let narrow = sign_in(&db, AccessLevel::Read, Some(&["acme/one"]));

    // A first pass with four windows warms every cache the requests touch, so
    // the measured pass counts only what the second flood retains.
    let lock = block_worker(&db, &app, &narrow.token, test_id, "192.0.2.10:4000").await;
    for w in 0..4 {
        let peer = format!("198.18.1.{w}:4000");
        for n in 0..LOOKUPS {
            let _ = get(
                &app,
                &format!("/api/tests/{}/history", 800_000 + w * 100 + n),
                &wide.secret,
                &peer,
            )
            .await;
        }
    }
    lock.rollback().await.expect("unlocked");
    assert_eq!(
        get(
            &app,
            &format!("/api/tests/{test_id}/history"),
            &narrow.token,
            "192.0.2.11:4000"
        )
        .await,
        StatusCode::NOT_FOUND
    );
    drained(&db, "192.0.2.11").await;

    let lock = block_worker(&db, &app, &narrow.token, test_id, "192.0.2.12:4000").await;
    let before = live_bytes();
    for w in 0..WINDOWS {
        let peer = format!("198.18.2.{w}:4000");
        for n in 0..LOOKUPS {
            assert_eq!(
                get(
                    &app,
                    &format!("/api/tests/{}/history", 700_000 + w * 100 + n),
                    &wide.secret,
                    &peer
                )
                .await,
                StatusCode::NOT_FOUND
            );
        }
    }
    let retained = live_bytes() - before;
    lock.rollback().await.expect("unlocked");
    assert!(
        retained < RETAINED_LIMIT,
        "sixteen windows of pending denials retained {retained} bytes"
    );
}
