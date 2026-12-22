//! [`block_on_db`], which runs a closure against the database from synchronous
//! code.
//!
//! Its caller is a stub's `Respond::respond`, which runs on the stub's own
//! current-thread runtime and drives nothing while it blocks. What is pinned
//! here is that the call returns from there, on a runtime nobody is driving and
//! with the test's pool connection checked out, and that its write is visible
//! once it does.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its database or the helper does not behave"
)]

use flakeradar_test_support::{TestDb, TestError, block_on_db};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait as _};

/// A URL whose port is not a number, so the pool refuses it before any connection.
const UNUSABLE_URL: &str = "postgresql://nobody@127.0.0.1:not-a-port/nobody";

/// The backend process id of the connection `db` answers on.
async fn backend_pid(db: &impl ConnectionTrait) -> Result<i32, TestError> {
    let row = db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT pg_backend_pid() AS pid",
        ))
        .await?
        .ok_or_else(|| TestError::Fixture("a pid query answers one row".to_owned()))?;
    Ok(row.try_get("", "pid")?)
}

#[tokio::test]
async fn a_call_from_an_undriven_runtime_returns_while_the_pool_is_held() {
    let db = TestDb::new().await.expect("a test database");
    // The pool's connection stays checked out for the rest of the test, so the
    // helper has nothing of the test's to run on.
    let held = db
        .connection()
        .begin()
        .await
        .expect("a transaction holds the connection");

    // This thread is the test's current-thread runtime, and while it runs this
    // synchronous call that runtime drives nothing.
    let helper_backend = block_on_db(db.url(), |own| async move {
        own.execute_unprepared("INSERT INTO repos (name, created_at) VALUES ('staged', now())")
            .await?;
        backend_pid(&own).await
    })
    .expect("the helper returns");

    // The write landed: the pool reads it back on a connection of its own.
    let names = db
        .connection()
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT name FROM repos WHERE name = 'staged'",
        ))
        .await
        .expect("the read answers");
    assert_eq!(
        names.len(),
        1,
        "the helper's write is visible once it returns"
    );
    assert_ne!(
        helper_backend,
        backend_pid(&held).await.expect("the held connection's pid"),
        "the helper never runs on the test's connection"
    );
}

#[test]
fn an_unusable_url_is_a_database_error() {
    // sqlx retries a refused connection until its acquire timeout, so a closed
    // port would cost this test half a minute; a URL it cannot parse fails at once.
    let outcome = block_on_db(UNUSABLE_URL, |_own| async move { Ok(()) });
    assert!(
        matches!(outcome, Err(TestError::Database(_))),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn a_failing_closure_is_its_error() {
    let db = TestDb::new().await.expect("a test database");
    let outcome = block_on_db(db.url(), |_own| async move {
        Err::<(), _>(TestError::Fixture("the closure failed".to_owned()))
    });
    let error = outcome.expect_err("the closure's error is the helper's");
    assert!(
        matches!(&error, TestError::Fixture(message) if message == "the closure failed"),
        "{error:?}"
    );
}

#[tokio::test]
#[should_panic(expected = "the closure panicked")]
#[expect(clippy::panic, reason = "a panic is the behavior under test")]
async fn a_panicking_closure_panics_the_caller() {
    let db = TestDb::new().await.expect("a test database");
    let _ = block_on_db::<(), _, _>(
        db.url(),
        |_own| async move { panic!("the closure panicked") },
    );
}
